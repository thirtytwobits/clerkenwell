//! A storage port that keeps envelopes in memory, for Clerkenwell's own tests.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use sha2::{Digest, Sha256};

use crate::{
    CollaborationAuditQuery, CollaborationAuditRecord, CollaborationDocumentId,
    CollaborationStoragePort, EnvelopeWrite, JournalPosition, LoggedChange, PortableStorage,
    StoreError, StoreResult, StoredEnvelope, WorkingStorage,
};

#[derive(Debug, Default)]
struct MemoryState {
    next_version: u64,
    blocks: BTreeMap<[u8; 32], Vec<u8>>,
    envelopes: BTreeMap<String, StoredEnvelope>,
    /// Each piece of evidence with the place it was preserved at, oldest
    /// first.
    evidence: Vec<(String, Vec<u8>)>,
    audit: Vec<CollaborationAuditRecord>,
    /// The change log, whose entry at index `i` has the sequence `i + 1`.
    changes: Vec<(CollaborationDocumentId, Option<JournalPosition>)>,
    reads: usize,
    #[cfg(test)]
    block_reads: usize,
    writes: usize,
    withhold_stamps: bool,
    lose_swaps: bool,
    fail_swaps: bool,
    /// The identity the port gives as a working storage, once it has given
    /// one.
    identity: Option<String>,
    /// The record the port keeps as a working storage.
    record: Option<Vec<u8>>,
    /// The seal and the mark the port keeps as a portable storage.
    seal: Option<Vec<u8>>,
    mark: Option<Vec<u8>>,
    /// The storage a replacement of this port's contents is built in.
    replacement: Option<MemoryStorage>,
}

/// Keeps `bytes` in `kept` when `kept` holds `expected`, and returns whether
/// it kept them.
fn swap(kept: &mut Option<Vec<u8>>, expected: Option<&[u8]>, bytes: &[u8]) -> bool {
    let stands = kept.as_deref() == expected;
    if stands {
        *kept = Some(bytes.to_vec());
    }
    stands
}

/// Envelopes kept in memory under counter versions, whose stamp is the
/// version. Clones share what they keep.
#[derive(Debug, Clone, Default)]
pub struct MemoryStorage(Arc<Mutex<MemoryState>>);

impl MemoryStorage {
    /// A port that vouches for no stamp, so every reader reads the bytes.
    pub fn without_stamps() -> Self {
        let storage = Self::default();
        storage.state().withhold_stamps = true;
        storage
    }

    fn state(&self) -> MutexGuard<'_, MemoryState> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// How many reads of an envelope's bytes the port has answered.
    pub fn reads(&self) -> usize {
        self.state().reads
    }

    #[cfg(test)]
    pub(crate) fn block_reads(&self) -> usize {
        self.state().block_reads
    }

    /// How many times the port has been asked to change what it keeps:
    /// every swap, removal, preservation and audit record, kept or not.
    pub fn writes(&self) -> usize {
        self.state().writes
    }

    /// While `lose` holds, every write that keeps an envelope reports that
    /// another writer won.
    pub fn lose_swaps(&self, lose: bool) {
        self.state().lose_swaps = lose;
    }

    /// While `fail` holds, every write that keeps an envelope fails and keeps
    /// nothing.
    pub fn fail_swaps(&self, fail: bool) {
        self.state().fail_swaps = fail;
    }

    /// Every envelope the port keeps, by source.
    pub fn envelopes(&self) -> BTreeMap<String, StoredEnvelope> {
        self.state().envelopes.clone()
    }

    /// The immutable history blocks held by a fixture, keyed by their digest.
    pub fn history_blocks(&self) -> BTreeMap<[u8; 32], Vec<u8>> {
        self.state().blocks.clone()
    }

    /// The bytes of every envelope preserved as evidence, oldest first.
    pub fn evidence(&self) -> Vec<Vec<u8>> {
        self.state()
            .evidence
            .iter()
            .map(|(_, bytes)| bytes.clone())
            .collect()
    }
}

impl CollaborationStoragePort for MemoryStorage {
    fn source(&self, document: &CollaborationDocumentId) -> String {
        format!("{}/{}", document.entity, document.resource_id)
    }

    fn sources(&self, entity: &str) -> StoreResult<Vec<String>> {
        let prefix = format!("{entity}/");
        Ok(self
            .state()
            .envelopes
            .keys()
            .filter(|source| source.starts_with(&prefix))
            .cloned()
            .collect())
    }

    fn entities(&self) -> StoreResult<Vec<String>> {
        let mut entities: Vec<String> = self
            .state()
            .envelopes
            .keys()
            .filter_map(|source| source.split_once('/'))
            .map(|(entity, _)| entity.to_owned())
            .collect();
        entities.dedup();
        Ok(entities)
    }

    fn read(&self, source: &str) -> StoreResult<Option<StoredEnvelope>> {
        let mut state = self.state();
        state.reads += 1;
        Ok(state.envelopes.get(source).cloned())
    }

    fn stamp(&self, source: &str) -> StoreResult<Option<String>> {
        let state = self.state();
        if state.withhold_stamps {
            return Ok(None);
        }
        Ok(state
            .envelopes
            .get(source)
            .map(|stored| stored.version.clone()))
    }

    fn compare_and_write(
        &self,
        writes: &[EnvelopeWrite<'_>],
    ) -> StoreResult<Option<Vec<Option<String>>>> {
        let mut state = self.state();
        state.writes += 1;
        let keeps = writes.iter().any(|write| write.bytes().is_some());
        if keeps && state.fail_swaps {
            return Err(StoreError::internal(
                "Could not keep the envelopes of the write.",
            ));
        }
        let stands = |state: &MemoryState, write: &EnvelopeWrite<'_>| {
            state
                .envelopes
                .get(&self.source(write.document()))
                .map(|stored| stored.version.as_str())
                == write.expected()
        };
        if (keeps && state.lose_swaps) || !writes.iter().all(|write| stands(&state, write)) {
            return Ok(None);
        }
        EnvelopeWrite::validate_history(writes)?;
        for write in writes {
            state.blocks.extend(write.history().iter().cloned());
        }
        let mut versions = Vec::with_capacity(writes.len());
        for write in writes {
            let source = self.source(write.document());
            match write.bytes() {
                Some(bytes) => {
                    state.next_version += 1;
                    let version = state.next_version.to_string();
                    state.envelopes.insert(
                        source,
                        StoredEnvelope {
                            version: version.clone(),
                            bytes: bytes.to_vec(),
                        },
                    );
                    versions.push(Some(version));
                }
                None => {
                    state.envelopes.remove(&source);
                    versions.push(None);
                }
            }
            let document = write.document();
            state.changes.extend(
                write
                    .logged()
                    .into_iter()
                    .map(|position| (document.clone(), position)),
            );
        }
        Ok(Some(versions))
    }

    fn change_log(&self, after: u64, limit: usize) -> StoreResult<Vec<LoggedChange>> {
        let state = self.state();
        Ok(state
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
        self.state().blocks.insert(digest, bytes.to_vec());
        Ok(())
    }

    fn history_block(
        &self,
        _: &CollaborationDocumentId,
        digest: [u8; 32],
    ) -> StoreResult<Option<Vec<u8>>> {
        #[cfg(test)]
        {
            self.state().block_reads += 1;
        }
        Ok(self.state().blocks.get(&digest).cloned())
    }

    fn preserve(
        &self,
        document: &CollaborationDocumentId,
        label: &str,
        bytes: &[u8],
    ) -> StoreResult<String> {
        let mut state = self.state();
        state.writes += 1;
        let place = format!(
            "evidence/{}/{}/{}-{label}",
            document.entity,
            document.resource_id,
            state.evidence.len() + 1
        );
        state.evidence.push((place.clone(), bytes.to_vec()));
        Ok(place)
    }

    fn append_audit(&self, record: &CollaborationAuditRecord) -> StoreResult<()> {
        let mut state = self.state();
        state.writes += 1;
        state.audit.push(record.clone());
        Ok(())
    }

    fn audit(&self, query: &CollaborationAuditQuery) -> StoreResult<Vec<CollaborationAuditRecord>> {
        Ok(self
            .state()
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
        let mut state = self.state();
        state.writes += 1;
        let kept = state.audit.len();
        state
            .audit
            .retain(|record| record.timestamp_unix_ms >= unix_ms);
        Ok(kept - state.audit.len())
    }
}

impl WorkingStorage for MemoryStorage {
    fn identity(&self) -> StoreResult<String> {
        Ok(self
            .state()
            .identity
            .get_or_insert_with(|| uuid::Uuid::new_v4().to_string())
            .clone())
    }

    fn record(&self) -> StoreResult<Option<Vec<u8>>> {
        Ok(self.state().record.clone())
    }

    fn compare_and_record(&self, expected: Option<&[u8]>, bytes: &[u8]) -> StoreResult<bool> {
        Ok(swap(&mut self.state().record, expected, bytes))
    }

    fn replacement(&self) -> StoreResult<Box<dyn WorkingStorage>> {
        let replacement = MemoryStorage::default();
        self.state().replacement = Some(replacement.clone());
        Ok(Box::new(replacement))
    }

    fn adopt(&self, expected: Option<&[u8]>, log_end: u64, record: &[u8]) -> StoreResult<bool> {
        let mut state = self.state();
        if state.record.as_deref() != expected || state.changes.len() as u64 != log_end {
            return Ok(false);
        }
        let replacement = state.replacement.take().ok_or_else(|| {
            StoreError::internal("The working storage was given no replacement to adopt.")
        })?;
        let mut built = replacement.state();
        state.envelopes = std::mem::take(&mut built.envelopes);
        // A version this storage gave before the adoption names no adopted
        // envelope.
        let state = &mut *state;
        for envelope in state.envelopes.values_mut() {
            state.next_version += 1;
            envelope.version = state.next_version.to_string();
        }
        state.blocks = std::mem::take(&mut built.blocks);
        state.changes = std::mem::take(&mut built.changes);
        state.record = Some(record.to_vec());
        Ok(true)
    }
}

impl PortableStorage for MemoryStorage {
    fn seal(&self) -> StoreResult<Option<Vec<u8>>> {
        Ok(self.state().seal.clone())
    }

    fn compare_and_seal(&self, expected: Option<&[u8]>, bytes: &[u8]) -> StoreResult<bool> {
        Ok(swap(&mut self.state().seal, expected, bytes))
    }

    fn mark(&self) -> StoreResult<Option<Vec<u8>>> {
        Ok(self.state().mark.clone())
    }

    fn compare_and_mark(&self, expected: Option<&[u8]>, bytes: &[u8]) -> StoreResult<bool> {
        Ok(swap(&mut self.state().mark, expected, bytes))
    }

    fn clear_mark(&self, expected: &[u8]) -> StoreResult<bool> {
        let mut state = self.state();
        let stands = state.mark.as_deref() == Some(expected);
        if stands {
            state.mark = None;
        }
        Ok(stands)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::conformance::Harness;

    /// Builds memory ports, and reads evidence from the one it built last.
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
            let state = storage.state();
            state
                .evidence
                .iter()
                .find(|(kept, _)| kept == place)
                .map(|(_, bytes)| bytes.clone())
        }
    }

    impl crate::conformance::portable::WorkingHarness for MemoryHarness {
        fn working(&self) -> Box<dyn WorkingStorage> {
            Box::new(MemoryStorage::default())
        }
    }

    impl crate::conformance::portable::PortableHarness for MemoryHarness {
        fn portable(&self) -> Box<dyn PortableStorage> {
            Box::new(MemoryStorage::default())
        }
    }

    crate::working_storage_conformance!(harness = MemoryHarness::default());
    crate::portable_storage_conformance!(harness = MemoryHarness::default());
    crate::collaboration_storage_conformance!(harness = MemoryHarness::default());
    crate::collaboration_merge_conformance!(harness = MemoryHarness::default());
    crate::collaboration_soundness_conformance!(harness = MemoryHarness::default());
}
