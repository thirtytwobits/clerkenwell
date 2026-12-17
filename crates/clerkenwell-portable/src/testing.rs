//! Copyright (c) Scott A Dixon
//!
//! A seal storage, a working side and portable files kept in memory, for Clerkenwell's own
//! tests.

use crate::{PortableFiles, Replacement, SealStorage, Working};
use clerkenwell_fs_kernel::clock::Moment;
use clerkenwell_fs_kernel::leases::{Lease, Leases, MemoryLeases};
use clerkenwell_fs_kernel::{DocumentId, KernelResult, WallClock};
use clerkenwell_fs_logs::{
    BlobKinds, BlobStore, Listed, LogCommit, LogImage, LogStore, MemoryBlobStore, MemoryLogStore,
    Position, Revision, StoredHead, StoredRecord, WriteId,
};
use clerkenwell_store::{CollaborationStoragePort, StoreResult, WorkingStorage};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

/// Leases that never lapse: their clock stands still.
fn leases() -> Arc<dyn Leases> {
    Arc::new(MemoryLeases::new(Duration::from_secs(1), || Moment::ORIGIN))
}

/// A clock that stands at the Unix epoch.
fn clock() -> WallClock {
    WallClock::new(|| std::time::UNIX_EPOCH)
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Portable files kept in memory over `documents` and `seals`: log documents and blobs of
/// `kinds`, under leases of their own that never lapse.
pub fn memory_files(
    documents: impl CollaborationStoragePort + 'static,
    seals: impl SealStorage + 'static,
    kinds: BlobKinds,
) -> PortableFiles {
    let leases = leases();
    PortableFiles::new(
        documents,
        seals,
        Arc::new(MemoryLogStore::new(leases.clone(), clock())),
        Arc::new(MemoryBlobStore::new(leases.clone(), kinds)),
        leases,
    )
}

/// The log documents of a [`MemoryWorking`]: a log store in memory that an adoption replaces
/// with the one its replacement was built in.
#[derive(Debug)]
struct MemoryLogs {
    current: Mutex<Arc<MemoryLogStore>>,
}

impl MemoryLogs {
    fn current(&self) -> Arc<MemoryLogStore> {
        locked(&self.current).clone()
    }
}

impl LogStore for MemoryLogs {
    fn create(&self, lease: &Lease, image: &LogImage) -> KernelResult<Revision> {
        self.current().create(lease, image)
    }

    fn commit(&self, lease: &Lease, base: &Revision, commit: &LogCommit) -> KernelResult<Revision> {
        self.current().commit(lease, base, commit)
    }

    fn rewind(
        &self,
        lease: &Lease,
        base: &Revision,
        from: Position,
        commit: &LogCommit,
    ) -> KernelResult<Revision> {
        self.current().rewind(lease, base, from, commit)
    }

    fn replace(&self, lease: &Lease, base: &Revision, image: &LogImage) -> KernelResult<Revision> {
        self.current().replace(lease, base, image)
    }

    fn remove(&self, lease: &Lease, base: &Revision, id: &WriteId) -> KernelResult<()> {
        self.current().remove(lease, base, id)
    }

    fn head(&self, document: &DocumentId) -> KernelResult<Option<StoredHead>> {
        self.current().head(document)
    }

    fn records(
        &self,
        document: &DocumentId,
        revision: &Revision,
        from: Position,
        limit: usize,
    ) -> KernelResult<Vec<StoredRecord>> {
        self.current().records(document, revision, from, limit)
    }

    fn list(&self, entity: &str, after: Option<&str>, limit: usize) -> KernelResult<Vec<Listed>> {
        self.current().list(entity, after, limit)
    }

    fn entities(&self) -> KernelResult<Vec<String>> {
        self.current().entities()
    }

    fn settle(&self, document: &DocumentId) -> KernelResult<()> {
        self.current().settle(document)
    }
}

/// What a workspace is edited in, kept in memory: a working storage a test gives, and log
/// documents and blobs under leases that never lapse. Clones share all of it.
#[derive(Debug, Clone)]
pub struct MemoryWorking {
    documents: Arc<dyn WorkingStorage>,
    logs: Arc<MemoryLogs>,
    blobs: Arc<dyn BlobStore>,
    leases: Arc<dyn Leases>,
    /// The log store of the replacement last given.
    staged: Arc<Mutex<Option<Arc<MemoryLogStore>>>>,
}

impl MemoryWorking {
    /// A working side over `documents` that holds no log document and no blob, whose blobs
    /// are of `kinds`.
    pub fn new(documents: impl WorkingStorage + 'static, kinds: BlobKinds) -> Self {
        let leases = leases();
        Self {
            documents: Arc::new(documents),
            logs: Arc::new(MemoryLogs {
                current: Mutex::new(Arc::new(MemoryLogStore::new(leases.clone(), clock()))),
            }),
            blobs: Arc::new(MemoryBlobStore::new(leases.clone(), kinds)),
            leases,
            staged: Arc::default(),
        }
    }
}

impl Working for MemoryWorking {
    fn documents(&self) -> Arc<dyn WorkingStorage> {
        self.documents.clone()
    }

    fn logs(&self) -> Arc<dyn LogStore> {
        self.logs.clone()
    }

    fn blobs(&self) -> Arc<dyn BlobStore> {
        self.blobs.clone()
    }

    fn leases(&self) -> Arc<dyn Leases> {
        self.leases.clone()
    }

    fn replacement(&self) -> StoreResult<Replacement> {
        let logs = Arc::new(MemoryLogStore::new(self.leases.clone(), clock()));
        *locked(&self.staged) = Some(logs.clone());
        Ok(Replacement {
            documents: Arc::from(self.documents.replacement()?),
            logs,
        })
    }

    fn adopt(&self, expected: Option<&[u8]>, log_end: u64, record: &[u8]) -> StoreResult<bool> {
        // Held from the adoption of the documents until the log store is replaced.
        let mut current = locked(&self.logs.current);
        let adopted = self.documents.adopt(expected, log_end, record)?;
        if adopted {
            if let Some(staged) = locked(&self.staged).take() {
                *current = staged;
            }
        }
        Ok(adopted)
    }
}

/// The seal and the mark a [`MemorySeals`] keeps.
#[derive(Debug, Default)]
struct Kept {
    seal: Option<Vec<u8>>,
    mark: Option<Vec<u8>>,
}

/// A seal and a mark kept in memory. Clones share them.
#[derive(Debug, Clone, Default)]
pub struct MemorySeals {
    kept: Arc<Mutex<Kept>>,
}

impl MemorySeals {
    fn kept(&self) -> MutexGuard<'_, Kept> {
        locked(&self.kept)
    }
}

/// Keeps `bytes` in `kept` when `kept` holds `expected`, and returns whether it kept them.
fn swap(kept: &mut Option<Vec<u8>>, expected: Option<&[u8]>, bytes: &[u8]) -> bool {
    let stands = kept.as_deref() == expected;
    if stands {
        *kept = Some(bytes.to_vec());
    }
    stands
}

impl SealStorage for MemorySeals {
    fn seal(&self) -> StoreResult<Option<Vec<u8>>> {
        Ok(self.kept().seal.clone())
    }

    fn compare_and_seal(&self, expected: Option<&[u8]>, bytes: &[u8]) -> StoreResult<bool> {
        Ok(swap(&mut self.kept().seal, expected, bytes))
    }

    fn mark(&self) -> StoreResult<Option<Vec<u8>>> {
        Ok(self.kept().mark.clone())
    }

    fn compare_and_mark(&self, expected: Option<&[u8]>, bytes: &[u8]) -> StoreResult<bool> {
        Ok(swap(&mut self.kept().mark, expected, bytes))
    }

    fn clear_mark(&self, expected: &[u8]) -> StoreResult<bool> {
        let mut kept = self.kept();
        let stands = kept.mark.as_deref() == Some(expected);
        if stands {
            kept.mark = None;
        }
        Ok(stands)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::conformance::SealHarness;

    struct MemoryHarness;

    impl SealHarness for MemoryHarness {
        fn seals(&self) -> Box<dyn SealStorage> {
            Box::new(MemorySeals::default())
        }
    }

    crate::seal_storage_conformance!(harness = MemoryHarness);
}
