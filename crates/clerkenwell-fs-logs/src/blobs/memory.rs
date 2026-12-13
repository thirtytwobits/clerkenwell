//! Copyright (c) Scott A Dixon
//!
//! Blobs kept in memory, for an engine with no disk and for tests.

use super::{copy_named, name, require_limit, BlobKinds, BlobReader, BlobStore};
use crate::fault::BlobFault;
use crate::types::BlobRef;
use clerkenwell_fs_kernel::hashing::sha256_hex;
use clerkenwell_fs_kernel::leases::{Lease, Leases};
use clerkenwell_fs_kernel::{DocumentId, KernelResult};
use std::collections::BTreeMap;
use std::fmt;
use std::io::{Cursor, Read};
use std::ops::Bound;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

/// The bytes of each blob a document holds.
type Held = BTreeMap<BlobRef, Arc<[u8]>>;

/// Blobs kept in memory, written under the leases the store is given.
pub struct MemoryBlobStore {
    leases: Arc<dyn Leases>,
    kinds: BlobKinds,
    blobs: Mutex<BTreeMap<DocumentId, Held>>,
}

impl fmt::Debug for MemoryBlobStore {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("MemoryBlobStore")
            .field("leases", &self.leases)
            .field("kinds", &self.kinds)
            .finish_non_exhaustive()
    }
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl MemoryBlobStore {
    /// An empty store of `kinds`, whose writes `leases` fence.
    pub fn new(leases: Arc<dyn Leases>, kinds: BlobKinds) -> Self {
        Self {
            leases,
            kinds,
            blobs: Mutex::new(BTreeMap::new()),
        }
    }
}

impl BlobStore for MemoryBlobStore {
    fn put_from(
        &self,
        lease: &Lease,
        kind: &str,
        size: u64,
        source: &mut dyn Read,
    ) -> KernelResult<BlobRef> {
        let kind = self.kinds.get(kind)?;
        let mut bytes = Vec::new();
        let sha256 = copy_named(source, size, |chunk| {
            bytes.extend_from_slice(chunk);
            Ok(())
        })?;
        let blob = name(kind, sha256);
        self.leases.as_ref().fenced(lease, || {
            locked(&self.blobs)
                .entry(lease.document().clone())
                .or_default()
                .entry(blob.clone())
                .or_insert_with(|| bytes.into());
            Ok::<_, clerkenwell_fs_kernel::KernelError>(())
        })?;
        Ok(blob)
    }

    fn open(&self, document: &DocumentId, blob: &BlobRef) -> KernelResult<Option<BlobReader>> {
        self.kinds.get(blob.kind())?;
        let Some(bytes) = locked(&self.blobs)
            .get(document)
            .and_then(|blobs| blobs.get(blob))
            .cloned()
        else {
            return Ok(None);
        };
        if sha256_hex(&bytes) != blob.sha256() {
            return Err(BlobFault::Corrupt(blob.clone()).error(document));
        }
        Ok(Some(BlobReader::new(
            document.clone(),
            blob.clone(),
            Box::new(Cursor::new(bytes)),
        )))
    }

    fn size(&self, document: &DocumentId, blob: &BlobRef) -> KernelResult<Option<u64>> {
        self.kinds.get(blob.kind())?;
        Ok(locked(&self.blobs)
            .get(document)
            .and_then(|blobs| blobs.get(blob))
            .map(|bytes| bytes.len() as u64))
    }

    fn list(
        &self,
        document: &DocumentId,
        after: Option<&BlobRef>,
        limit: usize,
    ) -> KernelResult<Vec<BlobRef>> {
        require_limit(limit, "blobs")?;
        let start = after.map_or(Bound::Unbounded, |after| Bound::Excluded(after.clone()));
        Ok(locked(&self.blobs)
            .get(document)
            .map(|blobs| {
                blobs
                    .range((start, Bound::Unbounded))
                    .take(limit)
                    .map(|(blob, _)| blob.clone())
                    .collect()
            })
            .unwrap_or_default())
    }

    fn documents(&self, after: Option<&DocumentId>, limit: usize) -> KernelResult<Vec<DocumentId>> {
        require_limit(limit, "documents")?;
        let start = after.map_or(Bound::Unbounded, |after| Bound::Excluded(after.clone()));
        Ok(locked(&self.blobs)
            .range((start, Bound::Unbounded))
            .filter(|(_, blobs)| !blobs.is_empty())
            .take(limit)
            .map(|(document, _)| document.clone())
            .collect())
    }

    fn remove(&self, lease: &Lease, blobs: &[BlobRef]) -> KernelResult<()> {
        for blob in blobs {
            self.kinds.get(blob.kind())?;
        }
        self.leases.as_ref().fenced(lease, || {
            let mut held = locked(&self.blobs);
            if let Some(document) = held.get_mut(lease.document()) {
                for blob in blobs {
                    document.remove(blob);
                }
                if document.is_empty() {
                    held.remove(lease.document());
                }
            }
            Ok::<_, clerkenwell_fs_kernel::KernelError>(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::conformance::blobs::BlobHarness;

    /// A store whose blobs the suite keeps under documents of `entity`.
    struct MemoryHarness {
        entity: &'static str,
    }

    impl BlobHarness for MemoryHarness {
        fn store(&self, leases: Arc<dyn Leases>, kinds: BlobKinds) -> Box<dyn BlobStore> {
            Box::new(MemoryBlobStore::new(leases, kinds))
        }

        fn entity(&self) -> &str {
            self.entity
        }
    }

    /// The suite over log documents.
    mod log {
        use super::*;

        crate::blob_store_conformance!(harness = MemoryHarness { entity: "Log" });
    }

    /// The suite over collaborative documents.
    mod collaborative {
        use super::*;

        crate::blob_store_conformance!(harness = MemoryHarness { entity: "Note" });
    }
}
