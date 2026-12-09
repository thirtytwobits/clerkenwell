//! A storage port that keeps envelopes in memory, for Clerkenwell's own tests.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use sha2::{Digest, Sha256};

use crate::{
    CollaborationAuditQuery, CollaborationAuditRecord, CollaborationDocumentId,
    CollaborationStoragePort, JournalPosition, LoggedChange, StoreError, StoreResult,
    StoredEnvelope,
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

    /// While `lose` holds, every swap reports that another writer won.
    pub fn lose_swaps(&self, lose: bool) {
        self.state().lose_swaps = lose;
    }

    /// While `fail` holds, every swap fails and keeps nothing.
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

    fn compare_and_swap(
        &self,
        document: &CollaborationDocumentId,
        expected: Option<&str>,
        bytes: &[u8],
        changes: &[JournalPosition],
    ) -> StoreResult<Option<String>> {
        let source = self.source(document);
        let mut state = self.state();
        state.writes += 1;
        if state.fail_swaps {
            return Err(StoreError::internal(format!(
                "Could not keep the envelope at {source}."
            )));
        }
        let current = state
            .envelopes
            .get(&source)
            .map(|stored| stored.version.as_str());
        if state.lose_swaps || current != expected {
            return Ok(None);
        }
        state.next_version += 1;
        let version = state.next_version.to_string();
        state.envelopes.insert(
            source,
            StoredEnvelope {
                version: version.clone(),
                bytes: bytes.to_vec(),
            },
        );
        state.changes.extend(
            changes
                .iter()
                .map(|position| (document.clone(), Some(position.clone()))),
        );
        Ok(Some(version))
    }

    fn compare_and_remove(
        &self,
        document: &CollaborationDocumentId,
        expected: &str,
    ) -> StoreResult<bool> {
        let source = self.source(document);
        let mut state = self.state();
        state.writes += 1;
        if state
            .envelopes
            .get(&source)
            .map(|stored| stored.version.as_str())
            != Some(expected)
        {
            return Ok(false);
        }
        state.envelopes.remove(&source);
        state.changes.push((document.clone(), None));
        Ok(true)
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

    fn history_block(&self, _: &CollaborationDocumentId, digest: [u8; 32]) -> StoreResult<Vec<u8>> {
        #[cfg(test)]
        {
            self.state().block_reads += 1;
        }
        self.state()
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

    crate::collaboration_storage_conformance!(harness = MemoryHarness::default());
}
