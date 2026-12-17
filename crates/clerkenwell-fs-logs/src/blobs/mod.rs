//! Copyright (c) Scott A Dixon
//!
//! Blobs: bytes a record, a head or a collaborative document names, kept once per document under
//! a kind the product registers and named by their SHA-256. [`BlobStore`] is the port. A put and
//! a removal run under the document's lease; a read checks the bytes against the digest that names
//! them and reports an absent or corrupt blob by a [`BlobFault`], never replacing it. The store
//! does not know what names a blob: a caller collects the blobs that `list` returns and that
//! nothing names.
//!
//! A blob is written from a reader and read through a [`BlobReader`], so a store need hold no
//! more of it than one chunk. A put that stops leaves no blob, and the caller puts the bytes
//! again.
//!
//! [`MemoryBlobStore`] keeps blobs in memory. [`FileBlobStore`] keeps each as a file people can
//! open, at `<document directory>/<kind>/<sha256>.<extension>`.

mod copy;
mod file;
mod memory;

pub use copy::BrokenBlob;

pub use file::FileBlobStore;
pub use memory::MemoryBlobStore;

use crate::fault::BlobFault;
use crate::types::{BlobKind, BlobRef};
use clerkenwell_fs_kernel::hashing::Sha256Stream;
use clerkenwell_fs_kernel::leases::Lease;
use clerkenwell_fs_kernel::{DocumentId, KernelError, KernelResult};
use std::collections::BTreeMap;
use std::fmt;
use std::io::{self, Read};

/// The most bytes of a blob a store reads or writes at once.
pub const CHUNK: usize = 64 * 1024;

/// Blobs, each kept under a document and written under its lease.
pub trait BlobStore: Send + Sync + fmt::Debug {
    /// Stores in the lease's document, as a blob of the registered kind named `kind`, the `size`
    /// bytes `source` gives, and returns what names them. The store takes the bytes as `source`
    /// gives them and names the blob once `source` ends; nothing is kept under the name before
    /// then. A source that fails, or that gives other than `size` bytes, leaves no blob and is
    /// refused as an invalid request. Putting bytes the store already holds changes nothing.
    /// Refused as an invalid request when `kind` is not registered.
    fn put_from(
        &self,
        lease: &Lease,
        kind: &str,
        size: u64,
        source: &mut dyn Read,
    ) -> KernelResult<BlobRef>;

    /// [`put_from`](Self::put_from) for bytes the caller holds.
    fn put(&self, lease: &Lease, kind: &str, bytes: &[u8]) -> KernelResult<BlobRef> {
        let size = u64::try_from(bytes.len()).expect("a length fits in 64 bits");
        self.put_from(lease, kind, size, &mut &*bytes)
    }

    /// A reader over the bytes `blob` names, or `None` when the blob is absent. The store checks
    /// the bytes against the digest before it returns the reader, and refuses bytes that do not
    /// match with `blob_corrupt`. The reader checks the bytes again as it gives them.
    fn open(&self, document: &DocumentId, blob: &BlobRef) -> KernelResult<Option<BlobReader>>;

    /// The size in bytes of the blob `blob` names, or `None` when the blob is absent. The store
    /// reads the size without reading the bytes, and does not check the bytes against the digest:
    /// a blob whose bytes changed at the same size gives that size, and `open` and `check` find
    /// the change. Refused as an invalid request when the blob's kind is not registered.
    fn size(&self, document: &DocumentId, blob: &BlobRef) -> KernelResult<Option<u64>>;

    /// The bytes `blob` names, checked against its digest, or `None` when the blob is absent.
    /// Bytes that do not match are refused with `blob_corrupt` and never returned.
    fn get(&self, document: &DocumentId, blob: &BlobRef) -> KernelResult<Option<Vec<u8>>> {
        let Some(mut reader) = self.open(document, blob)? else {
            return Ok(None);
        };
        let mut bytes = Vec::new();
        reader
            .read_to_end(&mut bytes)
            .map_err(|error| read_error(document, blob, error))?;
        Ok(Some(bytes))
    }

    /// Up to `limit` of the document's blobs, by kind then digest, after `after`. A page of none
    /// is refused as an invalid request.
    fn list(
        &self,
        document: &DocumentId,
        after: Option<&BlobRef>,
        limit: usize,
    ) -> KernelResult<Vec<BlobRef>>;

    /// Which of `blobs` are absent or do not match their digest, in the order given.
    fn check(&self, document: &DocumentId, blobs: &[BlobRef]) -> KernelResult<Vec<BlobFault>> {
        let mut faults = Vec::new();
        for blob in blobs {
            match self.open(document, blob) {
                Ok(Some(_)) => {}
                Ok(None) => faults.push(BlobFault::Missing(blob.clone())),
                Err(error) => match BlobFault::of(&error) {
                    Some(fault @ BlobFault::Corrupt(_)) => faults.push(fault),
                    _ => return Err(error),
                },
            }
        }
        Ok(faults)
    }

    /// Up to `limit` of the documents the store holds at least one blob for, in document order,
    /// after `after`. A page of none is refused as an invalid request.
    fn documents(&self, after: Option<&DocumentId>, limit: usize) -> KernelResult<Vec<DocumentId>>;

    /// Removes `blobs` from the lease's document. A blob already absent is left so.
    fn remove(&self, lease: &Lease, blobs: &[BlobRef]) -> KernelResult<()>;

    /// Makes durable what the store holds for `blob` of `document`, and changes nothing the
    /// store holds. A store whose failed put leaves nothing has nothing to settle. Refused as
    /// an invalid request when the blob's kind is not registered.
    fn settle(&self, document: &DocumentId, blob: &BlobRef) -> KernelResult<()>;
}

/// The bytes of a blob, given as a store reads them and checked against the digest that names
/// them. A reader whose bytes end without matching the digest fails with an error of the kind
/// [`io::ErrorKind::InvalidData`] that holds the store's `blob_corrupt` [`KernelError`], and
/// fails so at every read after.
pub struct BlobReader {
    document: DocumentId,
    blob: BlobRef,
    bytes: Box<dyn Read + Send>,
    digest: Option<Sha256Stream>,
    corrupt: bool,
}

impl fmt::Debug for BlobReader {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("BlobReader")
            .field("document", &self.document)
            .field("blob", &self.blob)
            .finish_non_exhaustive()
    }
}

impl BlobReader {
    /// A reader over `bytes`, which a store reads as the blob `blob` of `document`.
    pub fn new(document: DocumentId, blob: BlobRef, bytes: Box<dyn Read + Send>) -> Self {
        Self {
            document,
            blob,
            bytes,
            digest: Some(Sha256Stream::new()),
            corrupt: false,
        }
    }

    /// The error a reader fails with once its bytes do not match their digest.
    fn corrupt(&self) -> io::Error {
        io::Error::new(
            io::ErrorKind::InvalidData,
            BlobFault::Corrupt(self.blob.clone()).error(&self.document),
        )
    }
}

impl Read for BlobReader {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if self.corrupt {
            return Err(self.corrupt());
        }
        let Some(digest) = self.digest.as_mut() else {
            return Ok(0);
        };
        let read = self.bytes.read(buffer)?;
        if read > 0 || buffer.is_empty() {
            digest.update(&buffer[..read]);
            return Ok(read);
        }
        let digest = self.digest.take().expect("the digest is still open");
        if digest.finish() != self.blob.sha256() {
            self.corrupt = true;
            return Err(self.corrupt());
        }
        Ok(0)
    }
}

/// The store's error a read of `blob` failed with: the [`KernelError`] a [`BlobReader`] holds,
/// or an internal error for any other failure.
pub fn read_error(document: &DocumentId, blob: &BlobRef, error: io::Error) -> KernelError {
    match error
        .get_ref()
        .and_then(|inner| inner.downcast_ref::<KernelError>())
    {
        Some(error) => error.clone(),
        None => KernelError::internal(format!(
            "Reading the blob {blob} of the document {document} failed: {error}"
        )),
    }
}

/// Copies `source` into `sink` a chunk at a time, and returns the digest of the bytes it copied.
/// A source that fails, or that gives other than `size` bytes, is refused as an invalid request;
/// a sink's error is returned as the sink gave it.
fn copy_named(
    source: &mut dyn Read,
    size: u64,
    mut sink: impl FnMut(&[u8]) -> KernelResult<()>,
) -> KernelResult<String> {
    let mut digest = Sha256Stream::new();
    let mut buffer = vec![0; CHUNK];
    let mut copied: u64 = 0;
    loop {
        let read = match source.read(&mut buffer) {
            Ok(read) => read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => {
                return Err(KernelError::invalid_request(format!(
                    "The source of a blob failed after {copied} bytes: {error}"
                )))
            }
        };
        if read == 0 {
            break;
        }
        copied += u64::try_from(read).expect("a length fits in 64 bits");
        if copied > size {
            break;
        }
        digest.update(&buffer[..read]);
        sink(&buffer[..read])?;
    }
    if copied != size {
        return Err(KernelError::invalid_request(format!(
            "The source of a blob of {size} bytes gave {}{copied}.",
            if copied > size { "more than " } else { "" }
        )));
    }
    Ok(digest.finish())
}

/// The kinds of blob a store keeps, registered once when the store is built.
#[derive(Debug, Clone, Default)]
pub struct BlobKinds {
    kinds: BTreeMap<String, BlobKind>,
}

impl BlobKinds {
    /// `kinds`, each registered once. A name registered twice is refused as an invalid request.
    pub fn new(kinds: impl IntoIterator<Item = BlobKind>) -> KernelResult<Self> {
        let mut registered = BTreeMap::new();
        for kind in kinds {
            if registered.contains_key(kind.name()) {
                return Err(KernelError::invalid_request(format!(
                    "The blob kind {:?} is registered twice.",
                    kind.name()
                )));
            }
            registered.insert(kind.name().to_owned(), kind);
        }
        Ok(Self { kinds: registered })
    }

    /// The registered kind named `name`, or an invalid request when none is.
    pub fn get(&self, name: &str) -> KernelResult<&BlobKind> {
        self.kinds.get(name).ok_or_else(|| {
            KernelError::invalid_request(format!("The blob kind {name:?} is not registered."))
        })
    }

    /// Every registered kind, by name.
    pub fn iter(&self) -> impl Iterator<Item = &BlobKind> {
        self.kinds.values()
    }
}

/// Refuses a page of none.
fn require_limit(limit: usize, what: &str) -> KernelResult<()> {
    if limit == 0 {
        return Err(KernelError::invalid_request(format!(
            "A page of {what} holds at least one."
        )));
    }
    Ok(())
}

/// The reference the blob of `kind` whose bytes have the digest `sha256` is named by.
fn name(kind: &BlobKind, sha256: String) -> BlobRef {
    BlobRef::new(kind.name(), sha256).expect("a registered kind and a digest name a blob")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reason_codes::BLOB_CORRUPT;
    use clerkenwell_fs_kernel::hashing::sha256_hex;
    use std::io::Cursor;

    fn document() -> DocumentId {
        DocumentId::new("Note", "a")
    }

    fn reader(named: &[u8], bytes: &'static [u8]) -> BlobReader {
        let blob = BlobRef::new("text", sha256_hex(named)).unwrap();
        BlobReader::new(document(), blob, Box::new(Cursor::new(bytes)))
    }

    // A reader whose bytes match their digest gives them and then ends.
    #[test]
    fn a_reader_gives_bytes_that_match_their_digest() {
        let mut bytes = Vec::new();
        reader(b"one", b"one").read_to_end(&mut bytes).unwrap();
        assert_eq!(bytes, b"one");
    }

    // A reader whose bytes end without matching their digest fails with `blob_corrupt`, which
    // `read_error` gives back as the store's error, and fails so at every read after.
    #[test]
    fn a_reader_whose_bytes_do_not_match_fails_at_their_end_and_after() {
        let mut reader = reader(b"one", b"two");
        let mut bytes = Vec::new();
        let failed = reader.read_to_end(&mut bytes).unwrap_err();
        let blob = BlobRef::new("text", sha256_hex(b"one")).unwrap();
        assert_eq!(failed.kind(), io::ErrorKind::InvalidData);
        let error = read_error(&document(), &blob, failed);
        assert_eq!(error.reason_code(), Some(BLOB_CORRUPT));
        assert_eq!(BlobFault::of(&error), Some(BlobFault::Corrupt(blob)));
        let again = reader.read(&mut [0; 8]).unwrap_err();
        assert_eq!(again.kind(), io::ErrorKind::InvalidData);
    }

    // A failure of the bytes a reader reads is an internal error of the store, naming the blob.
    #[test]
    fn a_failure_reading_a_blob_is_an_internal_error() {
        let blob = BlobRef::new("text", sha256_hex(b"one")).unwrap();
        let error = read_error(&document(), &blob, io::Error::other("the disk failed"));
        assert_eq!(error.code, KernelError::internal("").code);
        assert!(error.message.contains(&blob.to_string()), "{error:?}");
    }
}
