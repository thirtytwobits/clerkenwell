//! The storage port the example's stores keep their notes through.
//!
//! An application implements `CollaborationStoragePort` over its own storage.
//! The example keeps every envelope in memory, so a store lasts as long as
//! the process that holds it. Its tests run the conformance suite every
//! adapter of the port passes.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use clerkenwell_store::{
    CollaborationAuditQuery, CollaborationAuditRecord, CollaborationDocumentId,
    CollaborationStoragePort, EnvelopeWrite, JournalPosition, LoggedChange, StoreError,
    StoreResult, StoredEnvelope,
};
use sha2::{Digest, Sha256};

#[derive(Debug, Default)]
struct Kept {
    next_version: u64,
    blocks: BTreeMap<[u8; 32], Vec<u8>>,
    envelopes: BTreeMap<String, StoredEnvelope>,
    /// Each piece of evidence by the place it was preserved at.
    evidence: BTreeMap<String, Vec<u8>>,
    audit: Vec<CollaborationAuditRecord>,
    /// The change log, oldest entry first: the entry at index `i` has the
    /// sequence `i + 1`.
    changes: Vec<(CollaborationDocumentId, Option<JournalPosition>)>,
}

/// Envelopes kept in memory, each under a version that counts the writes
/// before it. Clones share what they keep.
#[derive(Debug, Clone, Default)]
pub struct MemoryStorage(Arc<Mutex<Kept>>);

impl MemoryStorage {
    fn kept(&self) -> MutexGuard<'_, Kept> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn version(kept: &Kept, source: &str) -> Option<String> {
        kept.envelopes
            .get(source)
            .map(|stored| stored.version.clone())
    }
}

impl CollaborationStoragePort for MemoryStorage {
    fn source(&self, document: &CollaborationDocumentId) -> String {
        format!("{}/{}", document.entity, document.resource_id)
    }

    fn sources(&self, entity: &str) -> StoreResult<Vec<String>> {
        let prefix = format!("{entity}/");
        Ok(self
            .kept()
            .envelopes
            .keys()
            .filter(|source| source.starts_with(&prefix))
            .cloned()
            .collect())
    }

    fn entities(&self) -> StoreResult<Vec<String>> {
        let mut entities: Vec<String> = self
            .kept()
            .envelopes
            .keys()
            .filter_map(|source| source.split_once('/'))
            .map(|(entity, _)| entity.to_owned())
            .collect();
        entities.dedup();
        Ok(entities)
    }

    fn read(&self, source: &str) -> StoreResult<Option<StoredEnvelope>> {
        Ok(self.kept().envelopes.get(source).cloned())
    }

    fn stamp(&self, source: &str) -> StoreResult<Option<String>> {
        Ok(Self::version(&self.kept(), source))
    }

    fn compare_and_write(
        &self,
        writes: &[EnvelopeWrite<'_>],
    ) -> StoreResult<Option<Vec<Option<String>>>> {
        let mut kept = self.kept();
        let stands = writes.iter().all(|write| {
            Self::version(&kept, &self.source(write.document())).as_deref() == write.expected()
        });
        if !stands {
            return Ok(None);
        }
        // One lock holds the envelopes and the log, so the entries are kept
        // with the bytes or not at all.
        EnvelopeWrite::validate_history(writes)?;
        for write in writes {
            kept.blocks.extend(write.history().iter().cloned());
        }
        let mut versions = Vec::with_capacity(writes.len());
        for write in writes {
            let document = write.document();
            let source = self.source(document);
            kept.changes.extend(
                write
                    .logged()
                    .into_iter()
                    .map(|position| (document.clone(), position)),
            );
            match write.bytes() {
                Some(bytes) => {
                    kept.next_version += 1;
                    let version = kept.next_version.to_string();
                    kept.envelopes.insert(
                        source,
                        StoredEnvelope {
                            version: version.clone(),
                            bytes: bytes.to_vec(),
                        },
                    );
                    versions.push(Some(version));
                }
                None => {
                    kept.envelopes.remove(&source);
                    versions.push(None);
                }
            }
        }
        Ok(Some(versions))
    }

    fn change_log(&self, after: u64, limit: usize) -> StoreResult<Vec<LoggedChange>> {
        Ok(self
            .kept()
            .changes
            .iter()
            .enumerate()
            .skip(usize::try_from(after).unwrap_or(usize::MAX))
            .take(limit)
            .map(|(before, (document, position))| LoggedChange {
                sequence: before as u64 + 1,
                document: document.clone(),
                position: position.clone(),
            })
            .collect())
    }

    fn stage_history(
        &self,
        _: &CollaborationDocumentId,
        digest: [u8; 32],
        bytes: &[u8],
    ) -> StoreResult<()> {
        if Sha256::digest(bytes)[..] != digest {
            return Err(StoreError::internal("Invalid history block digest."));
        }
        self.kept().blocks.insert(digest, bytes.to_vec());
        Ok(())
    }

    fn history_block(&self, _: &CollaborationDocumentId, digest: [u8; 32]) -> StoreResult<Vec<u8>> {
        self.kept()
            .blocks
            .get(&digest)
            .cloned()
            .ok_or_else(|| StoreError::internal("Missing history block."))
    }

    fn preserve(
        &self,
        document: &CollaborationDocumentId,
        label: &str,
        bytes: &[u8],
    ) -> StoreResult<String> {
        let mut kept = self.kept();
        let place = format!(
            "evidence/{}/{}/{}-{label}",
            document.entity,
            document.resource_id,
            kept.evidence.len() + 1
        );
        kept.evidence.insert(place.clone(), bytes.to_vec());
        Ok(place)
    }

    fn append_audit(&self, record: &CollaborationAuditRecord) -> StoreResult<()> {
        self.kept().audit.push(record.clone());
        Ok(())
    }

    fn audit(&self, query: &CollaborationAuditQuery) -> StoreResult<Vec<CollaborationAuditRecord>> {
        Ok(self
            .kept()
            .audit
            .iter()
            .filter(|record| query.selects(record))
            .cloned()
            .collect())
    }

    fn settle(&self, _: &CollaborationDocumentId) -> StoreResult<()> {
        Ok(())
    }

    fn discard_audit_before(&self, unix_ms: u128) -> StoreResult<usize> {
        let mut kept = self.kept();
        let held = kept.audit.len();
        kept.audit
            .retain(|record| record.timestamp_unix_ms >= unix_ms);
        Ok(held - kept.audit.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clerkenwell_store::conformance::Harness;

    /// Builds the example's ports, and reads evidence from the one it built
    /// last.
    #[derive(Default)]
    struct MemoryHarness(Mutex<MemoryStorage>);

    impl Harness for MemoryHarness {
        fn storage(&self) -> Box<dyn CollaborationStoragePort> {
            let storage = MemoryStorage::default();
            *self.0.lock().unwrap_or_else(PoisonError::into_inner) = storage.clone();
            Box::new(storage)
        }

        fn evidence(&self, place: &str) -> Option<Vec<u8>> {
            let storage = self.0.lock().unwrap_or_else(PoisonError::into_inner);
            let kept = storage.kept();
            kept.evidence.get(place).cloned()
        }
    }

    clerkenwell_store::collaboration_storage_conformance!(harness = MemoryHarness::default());
}
