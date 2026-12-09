//! A reference model of the storage port's contract, for the property test.
//! It holds what the contract says a port holds and answers each operation as
//! the contract says. A port chooses its versions and the places it keeps
//! evidence, so the property test tells the model the version each kept swap
//! was given and the place each preservation was kept.

use crate::{
    CollaborationAuditQuery, CollaborationAuditRecord, CollaborationDocumentId, JournalPosition,
    LoggedChange, StoredEnvelope,
};
use std::collections::HashMap;

#[derive(Debug, Default)]
pub(super) struct Model {
    envelopes: HashMap<CollaborationDocumentId, StoredEnvelope>,
    blocks: HashMap<(CollaborationDocumentId, [u8; 32]), Vec<u8>>,
    evidence: Vec<(String, Vec<u8>)>,
    audit: Vec<CollaborationAuditRecord>,
    /// The change log, oldest entry first.
    log: Vec<(CollaborationDocumentId, Option<JournalPosition>)>,
}

impl Model {
    /// The envelope kept for `document`.
    pub(super) fn envelope(&self, document: &CollaborationDocumentId) -> Option<&StoredEnvelope> {
        self.envelopes.get(document)
    }

    /// Whether a swap or removal that expects `expected` finds it stored for
    /// `document`.
    pub(super) fn stands(
        &self,
        document: &CollaborationDocumentId,
        expected: Option<&str>,
    ) -> bool {
        self.envelope(document).map(|kept| kept.version.as_str()) == expected
    }

    /// Keeps `bytes` as `document`'s envelope under `version`.
    pub(super) fn keep(
        &mut self,
        document: &CollaborationDocumentId,
        version: String,
        bytes: Vec<u8>,
    ) {
        self.envelopes
            .insert(document.clone(), StoredEnvelope { version, bytes });
    }

    /// Removes `document`'s envelope, which logs the removal.
    pub(super) fn remove(&mut self, document: &CollaborationDocumentId) {
        self.envelopes.remove(document);
        self.log.push((document.clone(), None));
    }

    /// Logs `changes` of `document`, as a kept swap does: an entry for each,
    /// or one that names no position when there are none.
    pub(super) fn log(&mut self, document: &CollaborationDocumentId, changes: &[JournalPosition]) {
        if changes.is_empty() {
            self.log.push((document.clone(), None));
        }
        self.log.extend(
            changes
                .iter()
                .map(|position| (document.clone(), Some(position.clone()))),
        );
    }

    /// How many entries the change log holds.
    pub(super) fn logged(&self) -> u64 {
        self.log.len() as u64
    }

    /// The entries of the change log after `after`, at most `limit` of them.
    pub(super) fn change_log(&self, after: u64, limit: usize) -> Vec<LoggedChange> {
        (1..)
            .zip(&self.log)
            .filter(|(sequence, _)| *sequence > after)
            .take(limit)
            .map(|(sequence, (document, position))| LoggedChange {
                sequence,
                document: document.clone(),
                position: position.clone(),
            })
            .collect()
    }

    /// The documents of `entity` that have an envelope.
    pub(super) fn documents<'a>(
        &'a self,
        entity: &'a str,
    ) -> impl Iterator<Item = &'a CollaborationDocumentId> {
        self.envelopes
            .keys()
            .filter(move |document| document.entity == entity)
    }

    pub(super) fn stage(
        &mut self,
        document: &CollaborationDocumentId,
        digest: [u8; 32],
        bytes: Vec<u8>,
    ) {
        self.blocks.insert((document.clone(), digest), bytes);
    }

    /// The block staged for `document` under `digest`.
    pub(super) fn block(
        &self,
        document: &CollaborationDocumentId,
        digest: [u8; 32],
    ) -> Option<&[u8]> {
        self.blocks
            .get(&(document.clone(), digest))
            .map(Vec::as_slice)
    }

    /// Whether any document staged a block under `digest`.
    pub(super) fn staged(&self, digest: [u8; 32]) -> bool {
        self.blocks.keys().any(|(_, staged)| *staged == digest)
    }

    /// Every staged block, with the document it was staged for and its
    /// digest.
    pub(super) fn blocks(
        &self,
    ) -> impl Iterator<Item = (&CollaborationDocumentId, [u8; 32], &[u8])> {
        self.blocks
            .iter()
            .map(|((document, digest), bytes)| (document, *digest, bytes.as_slice()))
    }

    /// Keeps `bytes` as the evidence at `place`. False when `place` already
    /// names evidence.
    pub(super) fn preserve(&mut self, place: String, bytes: Vec<u8>) -> bool {
        if self.evidence.iter().any(|(kept, _)| *kept == place) {
            return false;
        }
        self.evidence.push((place, bytes));
        true
    }

    /// Every piece of evidence, with its place.
    pub(super) fn evidence(&self) -> &[(String, Vec<u8>)] {
        &self.evidence
    }

    pub(super) fn append(&mut self, record: CollaborationAuditRecord) {
        self.audit.push(record);
    }

    /// The records `query` selects, in the order they were appended.
    pub(super) fn audit(&self, query: &CollaborationAuditQuery) -> Vec<CollaborationAuditRecord> {
        self.audit
            .iter()
            .filter(|record| query.selects(record))
            .cloned()
            .collect()
    }

    /// Drops the records from before `unix_ms`, and returns how many it
    /// dropped.
    pub(super) fn discard_before(&mut self, unix_ms: u128) -> usize {
        let kept = self.audit.len();
        self.audit
            .retain(|record| record.timestamp_unix_ms >= unix_ms);
        kept - self.audit.len()
    }
}
