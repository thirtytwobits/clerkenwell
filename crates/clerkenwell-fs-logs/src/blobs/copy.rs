//! Copyright (c) Scott A Dixon
//!
//! What a blob store holds as one value, which of its blobs are not the bytes their names
//! promise, and a copy of its blobs in another blob store.

use super::BlobStore;
use crate::fault::BlobFault;
use crate::reason_codes;
use crate::types::BlobRef;
use clerkenwell_fs_kernel::hashing::Sha256Stream;
use clerkenwell_fs_kernel::leases::{Lease, LeaseHolder, Leases};
use clerkenwell_fs_kernel::{DocumentId, KernelError, KernelResult};
use std::collections::BTreeSet;

/// A blob a store holds whose bytes are not the bytes its name promises, with why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrokenBlob {
    pub document: DocumentId,
    pub fault: BlobFault,
}

/// Adds `bytes` to `hash` after their length in bytes as a little-endian `u64`.
fn part(hash: &mut Sha256Stream, bytes: &[u8]) {
    hash.update(&(bytes.len() as u64).to_le_bytes());
    hash.update(bytes);
}

/// Every document `store` holds a blob for, in document order.
fn documents(store: &dyn BlobStore) -> KernelResult<Vec<DocumentId>> {
    store.documents(None, usize::MAX)
}

/// Every blob `store` holds for `document`, by kind then digest.
fn blobs(store: &dyn BlobStore, document: &DocumentId) -> KernelResult<BTreeSet<BlobRef>> {
    Ok(store
        .list(document, None, usize::MAX)?
        .into_iter()
        .collect())
}

/// Runs `write` under a lease on `document` that `leases` grants `holder`, and gives the lease
/// back. Refused with `blob_held` while another holder holds the document.
fn leased(
    leases: &dyn Leases,
    holder: &LeaseHolder,
    document: &DocumentId,
    write: impl FnOnce(&Lease) -> KernelResult<()>,
) -> KernelResult<()> {
    let lease = leases.acquire(document, holder)?.ok_or_else(|| {
        KernelError::conflict(format!(
            "Another holder holds the document {document}, so its blobs are not copied."
        ))
        .with_reason(reason_codes::BLOB_HELD)
    })?;
    let written = write(&lease);
    let released = leases.release(&lease);
    written.and(released)
}

impl dyn BlobStore + '_ {
    /// The digest of the blobs the store holds.
    ///
    /// The digest is the SHA-256, in lowercase hex, of a list of the documents the store holds
    /// a blob for, in document order. A document's part of the list is its entity, its
    /// resource, the number of its blobs as a little-endian `u64`, and each blob's name, as
    /// `<kind>/<sha256>`, by kind then digest. The entity, the resource and each name follow
    /// their length in bytes as a little-endian `u64`. A blob's name is the digest of its
    /// bytes, so two stores report the same digest exactly when they hold the same blobs for
    /// the same documents, and `broken` reports no blob of either.
    pub fn digest(&self) -> KernelResult<String> {
        let mut hash = Sha256Stream::new();
        for document in documents(self)? {
            let held = blobs(self, &document)?;
            part(&mut hash, document.entity().as_bytes());
            part(&mut hash, document.resource().as_bytes());
            hash.update(&(held.len() as u64).to_le_bytes());
            for blob in held {
                part(&mut hash, blob.to_string().as_bytes());
            }
        }
        Ok(hash.finish())
    }

    /// Each blob the store holds whose bytes are not the bytes its name promises, in document
    /// order and then by kind and digest. Every blob is read whole.
    pub fn broken(&self) -> KernelResult<Vec<BrokenBlob>> {
        let mut broken = Vec::new();
        for document in documents(self)? {
            let held: Vec<BlobRef> = blobs(self, &document)?.into_iter().collect();
            for fault in self.check(&document, &held)? {
                broken.push(BrokenBlob {
                    document: document.clone(),
                    fault,
                });
            }
        }
        Ok(broken)
    }

    /// Gives `target` each blob this store holds and `target` lacks, and removes nothing. A
    /// blob both hold is settled in `target`, so what a failed put left there is durable when
    /// the copy returns. Each copy lists every blob of both stores, and reads the bytes only of
    /// a blob that `target` lacks.
    ///
    /// A copy that carries documents runs this before it writes them and
    /// `prune` after, so `target` at no point holds a document that names a
    /// blob it lacks. The copy puts each document's blobs under a lease `leases` grants
    /// `holder`, and gives the lease back. `leases` are the leases that fence `target`'s
    /// writes. A document another holder holds is refused with `blob_held`. A blob of this
    /// store that is absent or does not match its name is refused with its fault.
    pub fn copy_to(
        &self,
        target: &dyn BlobStore,
        leases: &dyn Leases,
        holder: &LeaseHolder,
    ) -> KernelResult<()> {
        for document in documents(self)? {
            let kept = blobs(target, &document)?;
            let (held, lacked): (Vec<_>, Vec<_>) = blobs(self, &document)?
                .into_iter()
                .partition(|blob| kept.contains(blob));
            for blob in &held {
                target.settle(&document, blob)?;
            }
            if lacked.is_empty() {
                continue;
            }
            leased(leases, holder, &document, |lease| {
                for blob in &lacked {
                    let missing = || BlobFault::Missing(blob.clone()).error(&document);
                    let size = self.size(&document, blob)?.ok_or_else(missing)?;
                    let mut bytes = self.open(&document, blob)?.ok_or_else(missing)?;
                    let put = target.put_from(lease, blob.kind(), size, &mut bytes)?;
                    if &put != blob {
                        return Err(BlobFault::Corrupt(blob.clone()).error(&document));
                    }
                }
                Ok(())
            })?;
        }
        Ok(())
    }

    /// Removes from `target` each blob this store does not hold, under a lease `leases` grants
    /// `holder` for each document. A document another holder holds is refused with
    /// `blob_held`.
    pub fn prune(
        &self,
        target: &dyn BlobStore,
        leases: &dyn Leases,
        holder: &LeaseHolder,
    ) -> KernelResult<()> {
        for document in documents(target)? {
            let held = blobs(self, &document)?;
            let extra: Vec<BlobRef> = blobs(target, &document)?
                .into_iter()
                .filter(|blob| !held.contains(blob))
                .collect();
            if extra.is_empty() {
                continue;
            }
            leased(leases, holder, &document, |lease| {
                target.remove(lease, &extra)
            })?;
        }
        Ok(())
    }
}
