//! Durable single-authority storage for collaborative documents.
//!
//! One envelope per document holds a checksummed checkpoint and a window of
//! retained operations. A commit imports an update into the accepted replica,
//! judges it against the plan's field policies, gives the application's
//! validator the materialised document and the document it would replace,
//! and replaces the envelope only if it is still the one the commit read.
//! Corruption is reported, never read as an empty document, and recovery
//! preserves evidence. The audit records every recovery request and every
//! refused import, each with the principal that made it.
//!
//! Every change names its principal. A writer writes a document's operations
//! under peers in a block the store set allocated to it, and the envelope
//! binds each peer to the principal whose commit first held its operations,
//! so every operation the document holds is attributable.
//!
//! The service builds and judges every envelope. A storage port keeps each
//! document's envelope as bytes and replaces or removes them only from the
//! version a writer read. The application implements the port over its own
//! storage. A store set can hold stores over any mix of ports.
//!
//! A service holds each document it reads, with the replica and materialised
//! document built from it, and writes every change through to the port. It
//! serves what it holds while the port's stamp vouches that the stored bytes
//! are unchanged, and otherwise reads them again. Recovery reads the stored
//! bytes.
//!
//! `conformance`, behind the `conformance` feature, is the test suite every
//! adapter of the storage port runs.

mod change_log;
pub mod clock;
pub use clock::{Pause, WallClock};
mod copy;
mod digest;
pub use digest::StoreDigest;
#[cfg(any(test, feature = "conformance"))]
pub mod conformance;
pub use change_log::{StoreChange, StoreWatch};
mod admission;
mod envelope;
mod history;
pub use history::{ChangePage, DocumentWatch};
mod blobs;
pub use blobs::{BlobNaming, NamedBlob};
mod merge;
pub use merge::{
    DifferingDocument, DocumentDifference, HeldDocument, MergeReport, MergedDocument, NewerChanges,
    Unmerged, UnmergedDocument,
};
mod error;
mod peers;
mod working;
pub use working::WorkingStorage;
mod proposals;
pub use proposals::{
    DocumentPresence, Proposal, ProposalDraft, ProposalPolicy, ProposalStatus, ProposalWatch,
};
mod residency;
mod revert;
mod several;
mod soundness;
pub use revert::CollaborationRevert;
pub use soundness::{DocumentFault, JournalBlock, UnsoundDocument};
mod version;

use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use clerkenwell_doc::{CollaborationReplica, CollaborationReplicaError};
pub use clerkenwell_doc::{TextAffinity, TextPlace};
use clerkenwell_events::{
    ActorKind, ChangeCursor, ChangeData, ChangeEvent, ChangeFeed, ChangeKind, Principal,
};
use clerkenwell_schema::{
    AuthoringPeerBlock, AuthoringState, CollaborationExchangeMode,
    CollaborationImportAcknowledgement, CollaborationImportUpdate,
    GeneratedCollaborationEntitySpec,
};
pub use error::{StoreError, StoreErrorKind, StoreResult};
pub use peers::{PeerBlock, PeerKey, PEER_INDEX_BITS, PEER_KEY_MIN_BYTES};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::num::NonZeroU32;
use std::sync::atomic::{AtomicU64, Ordering};
#[cfg(test)]
use std::sync::Mutex;
use std::sync::{Arc, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use uuid::Uuid;
pub use version::{CollaborationHeld, CollaborationVersion};

use envelope::{CollaborationOperation, DurableCollaborationEnvelope};
use residency::{Residency, Resident};
use version::new_incarnation;

/// The envelope format this store reads and writes. An envelope in any other
/// format is corrupt.
pub const ENVELOPE_VERSION: u32 = 5;

#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CollaborationFaultPoint {
    CandidateImported,
    Materialised,
    Validated,
    AfterDurableCommit,
}

/// One pending injected fault, so a test can interrupt a commit at any of the
/// service's boundaries.
#[cfg(test)]
#[derive(Debug, Clone, Default)]
pub(crate) struct CollaborationFaults(Arc<Mutex<Option<CollaborationFaultPoint>>>);

#[cfg(test)]
impl CollaborationFaults {
    fn inject(&self, point: CollaborationFaultPoint) {
        *self.0.lock().expect("collaboration fault lock") = Some(point);
    }

    fn fail_if(&self, point: CollaborationFaultPoint) -> StoreResult<()> {
        let mut pending = self.0.lock().expect("collaboration fault lock");
        if pending.as_ref() == Some(&point) {
            pending.take();
            return Err(StoreError::internal(format!(
                "Injected collaboration fault at {point:?}."
            ))
            .with_data(serde_json::json!({
                "code": "collaboration_fault_injected",
                "boundary": format!("{point:?}"),
            })));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, schemars::JsonSchema)]
pub struct CollaborationDocumentId {
    pub entity: String,
    pub resource_id: String,
}

impl CollaborationDocumentId {
    pub fn new(entity: impl Into<String>, resource_id: impl Into<String>) -> Self {
        Self {
            entity: entity.into(),
            resource_id: resource_id.into(),
        }
    }
}

/// A stored document described without its accepted state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CollaborationDocumentSummary {
    pub document: CollaborationDocumentId,
    pub schema_version: u32,
    pub version: CollaborationVersion,
    pub generation: u64,
    pub etag: String,
    pub checkpoint_sha256: String,
    pub checkpoint_bytes: usize,
    pub checkpoint_sequence: u64,
    pub compacted_through_sequence: u64,
    /// The sequences of the first and last operations kept past the
    /// checkpoint, when any are.
    pub retained_sequences: Option<(u64, u64)>,
    pub retained_count: usize,
}

impl CollaborationDocumentSummary {
    fn of(resident: &Resident) -> Self {
        let envelope = &resident.envelope;
        let retained = &envelope.retained_operations;
        Self {
            document: CollaborationDocumentId::new(
                envelope.entity.clone(),
                envelope.resource_id.clone(),
            ),
            schema_version: envelope.schema_version,
            version: resident.accepted.clone(),
            generation: envelope.generation,
            etag: envelope.etag(),
            checkpoint_sha256: envelope.checkpoint_sha256.clone(),
            checkpoint_bytes: envelope.checkpoint_bytes,
            checkpoint_sequence: envelope.checkpoint_sequence,
            compacted_through_sequence: envelope.compacted_through_sequence,
            retained_sequences: retained
                .first()
                .zip(retained.last())
                .map(|(first, last)| (first.sequence, last.sequence)),
            retained_count: retained.len(),
        }
    }
}

/// A document as one read found it: what it is, and its accepted state
/// materialised, both of one stored version.
#[derive(Debug, Clone, PartialEq)]
pub struct CollaborationDocumentRead {
    pub summary: CollaborationDocumentSummary,
    pub document: Value,
    /// The frontier of the accepted state, which a text edit names as the
    /// state it read.
    pub accepted_frontier_base64: String,
}

/// How an import recognises a retry of an operation the envelope retains.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Retried {
    /// A retry carries the update its operation was accepted with.
    ByUpdate,
    /// A retry is prepared again under a newly allocated peer, so it differs
    /// from its operation's update: the operation id names it, as long as its
    /// principal made the operation.
    ByPrincipal,
}

impl Retried {
    /// Whether `request`, which carries `imported_update`, is a retry of
    /// `retained`, the operation its document retains under its operation id.
    fn recognises(
        self,
        retained: &CollaborationOperation,
        request: &CollaborationImportRequest,
        imported_update: &[u8],
    ) -> bool {
        match self {
            Self::ByUpdate => retained.update_sha256 == sha256_hex(imported_update),
            Self::ByPrincipal => retained.actor == request.actor,
        }
    }
}

/// One operation to commit over the envelope the service read.
#[derive(Debug, Clone)]
struct CollaborationCommit {
    accepter: Option<Principal>,
    document: CollaborationDocumentId,
    /// The incarnation of a history the commit gives the document. `None`
    /// keeps the document's own, and mints one for a document that has none.
    incarnation: Option<String>,
    schema_version: u32,
    operation_id: String,
    actor: Principal,
    intent: Option<String>,
    /// The peers the operation holds operations of that the envelope it is
    /// committed over may not bind yet.
    peers: Vec<u64>,
    imported_update: Vec<u8>,
    has_new_operations: bool,
    accepted_update: Vec<u8>,
    /// The accepted frontiers before and after the commit, when the caller
    /// read them.
    frontier_before: Option<String>,
    frontier_after: Option<String>,
    /// The deletion the commit reverses, when it restores the document the
    /// deletion removed.
    restores: Option<Restoration>,
}

/// The deletion a commit reverses.
#[derive(Debug, Clone)]
struct Restoration {
    /// The stored version of the tombstone the deletion wrote.
    over: String,
    /// The principal each peer of the history the deletion removed is bound
    /// to.
    peers: BTreeMap<u64, Principal>,
}

/// Why an import was not committed: the store refused or failed it, or the
/// application's validator refused the document it would leave.
enum ImportFailure<E> {
    Store(StoreError),
    Invalid(E),
}

impl<E> From<StoreError> for ImportFailure<E> {
    fn from(error: StoreError) -> Self {
        Self::Store(error)
    }
}

#[derive(Debug, Clone)]
enum CollaborationCommitOutcome {
    Accepted(Arc<Resident>),
    Duplicate(Arc<Resident>),
    /// Another writer replaced the envelope after it was read.
    Stale,
}

/// A document's accepted state as one peer receives it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CollaborationAuthoringState {
    pub schema_version: u32,
    /// The version the update brings the peer to.
    pub version: CollaborationVersion,
    pub accepted_frontier_base64: String,
    /// Operations after a known base, a shallow authoring snapshot, or the
    /// complete update requested by `checkpoint`.
    pub update_base64: String,
    /// Hashes the whole stored checkpoint, whatever the update carries.
    pub etag: String,
    /// Whether the peer named a base outside the accepted history.
    pub replaces_held: bool,
}

impl CollaborationAuthoringState {
    /// The state as an authoring state delivers it to a writer that writes
    /// the document under `peers`. The store accepts an import of the
    /// document in either exchange mode.
    pub fn into_authoring_state(self, peers: PeerBlock) -> AuthoringState {
        AuthoringState {
            schema_version: self.schema_version,
            accepted_frontier_base64: self.accepted_frontier_base64,
            update_base64: self.update_base64,
            etag: self.etag,
            exchange_modes: vec![
                CollaborationExchangeMode::Incremental,
                CollaborationExchangeMode::Bootstrap,
            ],
            peer_block: AuthoringPeerBlock {
                nonce: peers.nonce,
                base: peers.base.to_string(),
                index_bits: PEER_INDEX_BITS,
            },
            replaces_held: self.replaces_held,
        }
    }
}

#[derive(Debug, Clone)]
pub struct CollaborationImportRequest {
    pub document: CollaborationDocumentId,
    pub schema_version: u32,
    pub operation_id: String,
    pub exchange_mode: CollaborationExchangeMode,
    pub base_frontier_base64: String,
    pub update_base64: String,
    pub fence: ImportFence,
    /// The principal the host authenticated the import's connection as.
    pub actor: Principal,
    /// The nonce of every block the update's new operations are written
    /// under.
    pub peer_nonces: Vec<String>,
    /// Why the principal made the change, as its client describes it.
    pub intent: Option<String>,
}

/// What a validator judges: the document a commit would leave and the
/// document the store holds.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CollaborationCandidate<'a> {
    /// The document the commit would leave.
    pub document: &'a Value,
    /// The document as the store holds it. A creation and a migration have
    /// none: the store holds no document the plan reads.
    pub accepted: Option<&'a Value>,
}

/// What a deletion removed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CollaborationDeletion {
    /// The version of the checkpoint removed. `None` when what was stored
    /// was not an envelope the store reads.
    pub version: Option<CollaborationVersion>,
    /// The change the store journalled for the deletion. `None` when the
    /// document had no journal the deletion could close.
    pub change: Option<ChangeCursor>,
    /// Whether the deletion is a retry of one the store already made, which
    /// removed nothing more.
    pub duplicate: bool,
}

/// A principal's deletion of a document, as an operation it names.
#[derive(Debug, Clone)]
pub struct CollaborationDocumentDeletion {
    pub document: CollaborationDocumentId,
    pub operation_id: String,
    pub actor: Principal,
    /// Why the principal deleted the document.
    pub intent: Option<String>,
}

/// Who deletes a document, and as what operation.
struct Deletion<'a> {
    actor: &'a Principal,
    operation_id: Option<String>,
    intent: Option<String>,
}

/// A principal's creation of a document.
#[derive(Debug, Clone)]
pub struct CollaborationDocumentCreation {
    pub document: CollaborationDocumentId,
    pub operation_id: String,
    /// The document as its first version holds it.
    pub created: Value,
    pub actor: Principal,
    /// Why the principal made the document.
    pub intent: Option<String>,
}

/// A principal's edit of a whole document: the document as it read it at
/// `etag`, edited.
#[derive(Debug, Clone)]
pub struct CollaborationDocumentEdit {
    pub document: CollaborationDocumentId,
    pub operation_id: String,
    pub edited: Value,
    /// The etag of the accepted state the document was read at.
    pub etag: String,
    pub actor: Principal,
    /// Why the principal made the change.
    pub intent: Option<String>,
}

/// The text a text edit replaces, and what replaces it.
struct TextReplacement<'a> {
    field_path: &'a str,
    identities: &'a HashMap<String, String>,
    read: &'a str,
    replacement: &'a str,
}

/// A principal's replacement of the text it read in one text field.
#[derive(Debug, Clone)]
pub struct CollaborationTextEdit {
    pub document: CollaborationDocumentId,
    pub operation_id: String,
    /// The text field's path in the plan.
    pub field_path: String,
    /// The identity of each keyed item on the field's path, by its variable.
    pub identities: HashMap<String, String>,
    /// The frontier of the accepted state the text was read at.
    pub frontier_base64: String,
    /// The text the field held at the frontier.
    pub read: String,
    pub replacement: String,
    pub actor: Principal,
    /// Why the principal made the change.
    pub intent: Option<String>,
}

/// Who made a document's operations: the principal each peer is bound to,
/// and the principal and intent of each retained operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CollaborationAttribution {
    pub peers: BTreeMap<u64, Principal>,
    /// The retained operations, oldest first.
    pub operations: Vec<AttributedOperation>,
}

/// A retained operation and the commit that accepted it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttributedOperation {
    pub operation_id: String,
    pub sequence: u64,
    pub actor: Principal,
    pub intent: Option<String>,
}

/// What an import is judged against when it commits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImportFence {
    /// The accepted document must still be the one read at this etag.
    Etag(String),
    /// Operations after the base frontier merge under each field's conflict
    /// policy.
    Frontier,
}

#[derive(Debug, Clone)]
pub struct CollaborationImportResult {
    pub operation_id: String,
    pub duplicate: bool,
    pub schema_version: u32,
    /// The version of the document the import left accepted.
    pub version: CollaborationVersion,
    pub accepted_frontier_base64: String,
    /// The accepted operations the importer lacks: those beyond its base
    /// frontier and the update it sent.
    pub missing_update_base64: String,
    pub etag: String,
    pub materialized: Value,
    pub generation: u64,
    /// The change the store journalled for the import. `None` when the
    /// import changed nothing, and when it is a duplicate of an operation
    /// the document no longer retains.
    pub change: Option<ChangeCursor>,
    pub peer_id: String,
    pub oplog_version: String,
    pub state_frontiers: String,
    pub update_bytes: usize,
}

impl From<CollaborationImportResult> for CollaborationImportAcknowledgement {
    /// What a generated import mutation's result carries of `imported`.
    fn from(imported: CollaborationImportResult) -> Self {
        Self {
            operation_id: imported.operation_id,
            duplicate: imported.duplicate,
            collaboration_schema_version: imported.schema_version,
            etag: imported.etag,
            accepted_frontier_base64: imported.accepted_frontier_base64,
            missing_update_base64: imported.missing_update_base64,
            change: imported.change,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CollaborationDocumentInspection {
    pub entity: String,
    pub resource_id: String,
    pub schema_version: u32,
    pub generation: u64,
    pub checkpoint_sequence: u64,
    pub compacted_through_sequence: u64,
    pub retained_operation_count: usize,
    pub checkpoint_bytes: usize,
    pub retained_operation_bytes: usize,
    pub migration_required: bool,
    pub valid: bool,
    pub failure_code: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CollaborationRecoveryAction {
    Export,
    Quarantine,
    Repair,
    Reindex,
    Reset,
}

/// One audited request: who made it, when, and against which document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CollaborationAuditRecord {
    pub timestamp_unix_ms: u128,
    pub actor: Principal,
    pub entity: String,
    pub resource_id: String,
    pub event: CollaborationAuditEvent,
}

/// What an audited request asked for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum CollaborationAuditEvent {
    /// A recovery action. A reason is recorded by its digest.
    Recovery {
        action: CollaborationRecoveryAction,
        reason_sha256: Option<String>,
        destructive: bool,
    },
    /// An import the store refused, named by the code its refusal carries.
    Refusal {
        operation_id: String,
        code: String,
        base_frontier_base64: String,
        conflict_paths: Vec<String>,
        update_base64_sha256: String,
    },
}

/// The audit records a query selects: those of `document`, made by the
/// principal `actor_id` names, and recorded from `from_unix_ms` until before
/// `until_unix_ms`. A bound left out selects every record.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CollaborationAuditQuery {
    pub document: Option<CollaborationDocumentId>,
    pub actor_id: Option<String>,
    pub from_unix_ms: Option<u128>,
    pub until_unix_ms: Option<u128>,
}

impl CollaborationAuditQuery {
    pub fn selects(&self, record: &CollaborationAuditRecord) -> bool {
        self.document.as_ref().is_none_or(|document| {
            document.entity == record.entity && document.resource_id == record.resource_id
        }) && self
            .actor_id
            .as_ref()
            .is_none_or(|actor_id| *actor_id == record.actor.id)
            && self
                .from_unix_ms
                .is_none_or(|from| record.timestamp_unix_ms >= from)
            && self
                .until_unix_ms
                .is_none_or(|until| record.timestamp_unix_ms < until)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct CollaborationRuntimeCountersSnapshot {
    pub duplicate_imports: u64,
    pub dependency_blocks: u64,
    pub resync_requirements: u64,
    pub materialisation_failures: u64,
    pub commit_contention: u64,
    /// Documents the services sharing these counters hold in memory.
    pub resident_documents: u64,
    /// The accepted update bytes of the documents held in memory.
    pub resident_checkpoint_bytes: u64,
}

#[derive(Debug, Default)]
struct CollaborationRuntimeCounters {
    duplicate_imports: AtomicU64,
    dependency_blocks: AtomicU64,
    resync_requirements: AtomicU64,
    materialisation_failures: AtomicU64,
    commit_contention: AtomicU64,
    resident_documents: AtomicU64,
    resident_checkpoint_bytes: AtomicU64,
}

impl CollaborationRuntimeCounters {
    fn snapshot(&self) -> CollaborationRuntimeCountersSnapshot {
        CollaborationRuntimeCountersSnapshot {
            duplicate_imports: self.duplicate_imports.load(Ordering::Relaxed),
            dependency_blocks: self.dependency_blocks.load(Ordering::Relaxed),
            resync_requirements: self.resync_requirements.load(Ordering::Relaxed),
            materialisation_failures: self.materialisation_failures.load(Ordering::Relaxed),
            commit_contention: self.commit_contention.load(Ordering::Relaxed),
            resident_documents: self.resident_documents.load(Ordering::Relaxed),
            resident_checkpoint_bytes: self.resident_checkpoint_bytes.load(Ordering::Relaxed),
        }
    }
}

/// A stored envelope's bytes and the version a conditional write names them
/// by.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredEnvelope {
    pub version: String,
    pub bytes: Vec<u8>,
}

/// Where one journalled change sits in its document's history: the
/// incarnation it belongs to and the generation it accepted.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct JournalPosition {
    pub incarnation: String,
    pub generation: u64,
}

impl JournalPosition {
    /// What a kept swap that names `changes` appends to the change log: the
    /// position each entry names, in order. A swap that names no change
    /// appends one entry, which names no position.
    pub fn logged(changes: &[Self]) -> impl Iterator<Item = Option<Self>> + '_ {
        changes
            .is_empty()
            .then_some(None)
            .into_iter()
            .chain(changes.iter().cloned().map(Some))
    }

    /// The position of `event`, a journalled event.
    fn of(event: &ChangeEvent) -> Self {
        Self {
            incarnation: event.data.incarnation.clone(),
            generation: event
                .generation
                .expect("a journalled event has a generation"),
        }
    }
}

/// An immutable journal block, paired with the SHA-256 digest of its bytes.
pub type HistoryBlock = ([u8; 32], Vec<u8>);

/// One document's part of a [`CollaborationStoragePort::compare_and_write`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnvelopeWrite<'a> {
    /// Keeps `bytes` as `document`'s envelope over the version `expected`
    /// (`None`: nothing is stored), and logs an entry for each of `changes`,
    /// in order, or one entry that names no position when `changes` is
    /// empty.
    Keep {
        document: &'a CollaborationDocumentId,
        expected: Option<&'a str>,
        bytes: &'a [u8],
        changes: &'a [JournalPosition],
        /// Blocks the new head needs, oldest first. A port verifies their
        /// digests and makes them durable by the time it publishes the head.
        history: &'a [HistoryBlock],
    },
    /// Removes `document`'s envelope at the version `expected`, and logs one
    /// entry, which names no position.
    Remove {
        document: &'a CollaborationDocumentId,
        expected: &'a str,
    },
}

impl<'a> EnvelopeWrite<'a> {
    pub fn document(&self) -> &'a CollaborationDocumentId {
        match self {
            Self::Keep { document, .. } | Self::Remove { document, .. } => document,
        }
    }

    /// The version the write expects its document's envelope at: `None` when
    /// it expects none.
    pub fn expected(&self) -> Option<&'a str> {
        match self {
            Self::Keep { expected, .. } => *expected,
            Self::Remove { expected, .. } => Some(expected),
        }
    }

    /// The bytes the write keeps: `None` for a removal.
    pub fn bytes(&self) -> Option<&'a [u8]> {
        match self {
            Self::Keep { bytes, .. } => Some(bytes),
            Self::Remove { .. } => None,
        }
    }

    /// The journal blocks carried by this write.
    pub fn history(&self) -> &'a [HistoryBlock] {
        match self {
            Self::Keep { history, .. } => history,
            Self::Remove { .. } => &[],
        }
    }

    /// Refuses a batch with a block whose bytes do not match its digest.
    pub fn validate_history(writes: &[Self]) -> StoreResult<()> {
        for (digest, bytes) in writes.iter().flat_map(Self::history) {
            if Sha256::digest(bytes)[..] != *digest {
                return Err(StoreError::internal("Invalid history block digest."));
            }
        }
        Ok(())
    }

    /// The position each entry the write logs names, in order.
    pub fn logged(&self) -> Vec<Option<JournalPosition>> {
        match self {
            Self::Keep { changes, .. } => JournalPosition::logged(changes).collect(),
            Self::Remove { .. } => vec![None],
        }
    }
}

/// One entry of a store's change log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoggedChange {
    /// The entry's place in the log. The first entry's is 1, and each later
    /// entry's is one more than that of the entry before it.
    pub sequence: u64,
    pub document: CollaborationDocumentId,
    /// The journalled change the entry is of. `None` when the entry is of
    /// a write that journalled no change: a swap that named none, or the
    /// removal of `document`'s envelope.
    pub position: Option<JournalPosition>,
}

/// Where envelopes are kept. The service reads, builds and judges every
/// envelope; a port keeps each document's bytes and replaces or removes them
/// only from the version the writer read.
///
/// A port keeps the store's change log. Each kept swap and each removal
/// appends its entries in the same step as it changes the envelope: the log
/// holds an entry for every write the port made, and none for any other.
///
/// An adapter passes `conformance`, the suite behind the `conformance`
/// feature: its tests implement the suite's `Harness` and invoke
/// `collaboration_storage_conformance!`.
///
/// For a file-backed store, register
/// [`FileCollaborationStorage`](../clerkenwell_fs_kernel/collaboration_storage/struct.FileCollaborationStorage.html).
/// For a store held in a SQLite database, register
/// [`SqliteCollaborationStorage`](../clerkenwell_sqlite/struct.SqliteCollaborationStorage.html).
/// The [consumer example](https://github.com/thirtytwobits/london/blob/main/examples/micro/src/list.rs)
/// registers the adapter and loads the workspace's peer key.
pub trait CollaborationStoragePort: std::fmt::Debug + Send + Sync {
    /// Where `document`'s envelope is kept, named as `sources` names it.
    fn source(&self, document: &CollaborationDocumentId) -> String;

    /// Where each stored envelope of `entity` is kept, in a stable order.
    fn sources(&self, entity: &str) -> StoreResult<Vec<String>>;

    /// Each entity the port keeps an envelope of, once, in a stable order.
    fn entities(&self) -> StoreResult<Vec<String>>;

    /// The envelope kept at `source`, or `None` when none is.
    fn read(&self, source: &str) -> StoreResult<Option<StoredEnvelope>>;

    /// One result per source in request order, including missing and repeated
    /// sources. A remote port can fetch the set in one request. Each returned
    /// version fences its own bytes. The set need not share a snapshot.
    fn read_many(&self, sources: &[String]) -> StoreResult<Vec<Option<StoredEnvelope>>> {
        sources.iter().map(|source| self.read(source)).collect()
    }

    /// The immutable blocks in request order. A request for a block the
    /// port does not hold is an error.
    fn history_blocks(
        &self,
        requests: &[(&CollaborationDocumentId, [u8; 32])],
    ) -> StoreResult<Vec<Vec<u8>>> {
        requests
            .iter()
            .map(|(doc, digest)| {
                self.history_block(doc, *digest)?
                    .ok_or_else(|| missing_block(doc))
            })
            .collect()
    }

    /// A token, taken without reading the bytes kept at `source`, that differs
    /// from every earlier token for `source` once those bytes change. `None`
    /// when the port cannot vouch for such a token now; the reader then reads
    /// the bytes.
    fn stamp(&self, source: &str) -> StoreResult<Option<String>>;

    /// Makes every one of `writes` or none of them, in one step, and returns
    /// the version each leaves its document's envelope at: `None` for a
    /// removal. A version is one the port gives to no other bytes of its
    /// document. The change log takes the entries of each write, in the order
    /// of `writes`. Returns `None` and changes nothing when the stored
    /// version of any document is not the one its write expects. `writes`
    /// names each document at most once. Check every history digest before
    /// publishing any head. A transactional port can commit history, envelopes
    /// and the log together. A port staging immutable blocks first may leave
    /// unreachable blocks on interruption, but must never expose a head
    /// before its history, or stage any blocks on a version mismatch.
    fn compare_and_write(
        &self,
        writes: &[EnvelopeWrite<'_>],
    ) -> StoreResult<Option<Vec<Option<String>>>>;

    /// Keeps `bytes` as `document`'s envelope if its stored version is still
    /// `expected` (`None`: nothing is stored), and returns their version: the
    /// [`compare_and_write`](Self::compare_and_write) of one
    /// [`EnvelopeWrite::Keep`].
    fn compare_and_swap(
        &self,
        document: &CollaborationDocumentId,
        expected: Option<&str>,
        bytes: &[u8],
        changes: &[JournalPosition],
    ) -> StoreResult<Option<String>> {
        write_one(self, document, expected, bytes, changes, &[])
    }

    /// Removes `document`'s envelope if its stored version is still
    /// `expected`: the [`compare_and_write`](Self::compare_and_write) of one
    /// [`EnvelopeWrite::Remove`]. Returns false and changes nothing when the
    /// stored version has moved.
    fn compare_and_remove(
        &self,
        document: &CollaborationDocumentId,
        expected: &str,
    ) -> StoreResult<bool> {
        let write = EnvelopeWrite::Remove { document, expected };
        Ok(self.compare_and_write(&[write])?.is_some())
    }

    /// The entries of the change log whose sequence is greater than `after`,
    /// oldest first, and at most `limit` of them.
    fn change_log(&self, after: u64, limit: usize) -> StoreResult<Vec<LoggedChange>>;

    /// Durably stages a journal block of `document` under `digest`, the
    /// SHA-256 of `bytes`, before its referencing head is published. A port
    /// refuses bytes that are not `digest`'s.
    fn stage_history(
        &self,
        document: &CollaborationDocumentId,
        digest: [u8; 32],
        bytes: &[u8],
    ) -> StoreResult<()>;

    /// The immutable journal block staged for `document` under `digest`, or
    /// `None` when the port holds no such block. An error is a failure to
    /// read, which says nothing of whether the port holds the block.
    fn history_block(
        &self,
        document: &CollaborationDocumentId,
        digest: [u8; 32],
    ) -> StoreResult<Option<Vec<u8>>>;

    /// Keeps `bytes`, read as `document`'s envelope, as evidence under
    /// `label`, and returns where, as the port names places.
    fn preserve(
        &self,
        document: &CollaborationDocumentId,
        label: &str,
        bytes: &[u8],
    ) -> StoreResult<String>;

    fn append_audit(&self, record: &CollaborationAuditRecord) -> StoreResult<()>;

    /// The kept audit records `query` selects, oldest first.
    fn audit(&self, query: &CollaborationAuditQuery) -> StoreResult<Vec<CollaborationAuditRecord>>;

    /// Discards every audit record from before `unix_ms`, and returns how
    /// many it discarded.
    fn discard_audit_before(&self, unix_ms: u128) -> StoreResult<usize>;

    /// Makes durable what the port holds for `document`: once this returns,
    /// what [`Self::read`] gives for the document, an envelope or none, is
    /// what the port holds after a loss of power. A write that returned an
    /// error may have changed what the port holds without making the change
    /// durable, and a caller that finds the port already holding what it
    /// would write settles the document in place of the write. A port whose
    /// failed write changes nothing has nothing to do.
    fn settle(&self, document: &CollaborationDocumentId) -> StoreResult<()>;
}

fn write_one<S: CollaborationStoragePort + ?Sized>(
    storage: &S,
    document: &CollaborationDocumentId,
    expected: Option<&str>,
    bytes: &[u8],
    changes: &[JournalPosition],
    history: &[HistoryBlock],
) -> StoreResult<Option<String>> {
    let write = EnvelopeWrite::Keep {
        document,
        expected,
        bytes,
        changes,
        history,
    };
    match storage.compare_and_write(&[write])? {
        None => Ok(None),
        Some(versions) => versions
            .into_iter()
            .next()
            .flatten()
            .map(Some)
            .ok_or_else(|| {
                StoreError::internal(format!(
                    "The storage port kept the envelope of {}/{} without a version.",
                    document.entity, document.resource_id
                ))
            }),
    }
}

/// How a service commits imports: the history each envelope keeps, how it
/// tries again when another writer commits first, and the proposal policy
/// each document starts with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommitPolicy {
    /// Operations an envelope keeps past its checkpoint. An import retried
    /// while its operation is kept is recognised as a duplicate.
    pub retained_operations: usize,
    /// Commits an import attempts before it is refused as contended.
    pub attempts: NonZeroU32,
    /// The bound on the pause before an import's second attempt. Each later
    /// bound doubles, and the service's [`Pause`] waits within each bound.
    pub backoff: Duration,
    /// The proposal policy of a document the service creates. The document
    /// keeps the policy until `set_proposal_policy` gives it another.
    pub proposals: ProposalPolicy,
}

/// Entity-neutral collaboration transaction service.
///
/// Generated plans define document layout. Resource adapters provide only
/// their seed document and semantic validator.
#[derive(Debug, Clone)]
pub struct CollaborationService {
    storage: Arc<dyn CollaborationStoragePort>,
    plans: &'static [GeneratedCollaborationEntitySpec],
    policy: CommitPolicy,
    key: PeerKey,
    clock: WallClock,
    pause: Pause,
    /// Whether the store admits writes, shared by every clone.
    admission: Arc<admission::Admission>,
    counters: Arc<CollaborationRuntimeCounters>,
    changes: Arc<ChangeFeed>,
    source: Arc<str>,
    residency: Arc<Residency>,
    journal_wake: tokio::sync::watch::Sender<()>,
    /// What the service keeps to report the store's digest, once it has
    /// reported one.
    digests: Arc<std::sync::Mutex<Option<digest::KeptDigests>>>,
    presence: Arc<RwLock<proposals::Presence>>,
    traceparent: Option<String>,
    #[cfg(test)]
    faults: CollaborationFaults,
}

/// The stores an application keeps its documents in, each under a name. The
/// stores in a set share its plans, commit policy, peer key, clock, counters and
/// change feed, and each names itself as the source of the changes it
/// announces. The application registers each store's root and routes each
/// document to the store that holds it.
#[derive(Debug, Clone)]
pub struct CollaborationStores {
    plans: &'static [GeneratedCollaborationEntitySpec],
    policy: CommitPolicy,
    key: PeerKey,
    clock: WallClock,
    pause: Pause,
    counters: Arc<CollaborationRuntimeCounters>,
    changes: Arc<ChangeFeed>,
    stores: Arc<RwLock<BTreeMap<String, CollaborationService>>>,
}

/// The counters and the change feed the stores of one set share.
#[derive(Default)]
struct Shared {
    counters: Arc<CollaborationRuntimeCounters>,
    changes: Arc<ChangeFeed>,
}

fn registered(name: &str) -> StoreError {
    StoreError::conflict(format!(
        "A collaboration store is already registered as {name:?}."
    ))
    .with_data(serde_json::json!({
        "code": "collaboration_store_registered",
        "store": name,
    }))
}

impl CollaborationStores {
    /// A set, holding no store yet, for documents of `plans` committed under
    /// `policy`, whose writers write under peers `key` allocates, and whose
    /// stores read the time from `clock`.
    pub fn new(
        plans: &'static [GeneratedCollaborationEntitySpec],
        policy: CommitPolicy,
        key: PeerKey,
        clock: WallClock,
    ) -> Self {
        Self {
            plans,
            policy,
            key,
            clock,
            pause: Pause::default(),
            counters: Arc::new(CollaborationRuntimeCounters::default()),
            changes: Arc::new(ChangeFeed::default()),
            stores: Arc::default(),
        }
    }

    /// The set, whose stores registered from now on wait by `pause` before
    /// they try a contended commit again.
    pub fn with_pause(self, pause: Pause) -> Self {
        Self { pause, ..self }
    }

    /// Registers `storage` as the store named `name`, and refuses a name the
    /// set already holds.
    pub fn register(
        &self,
        name: &str,
        storage: impl CollaborationStoragePort + 'static,
    ) -> StoreResult<CollaborationService> {
        self.register_shared(name, Arc::new(storage))
    }

    /// Registers `storage` as the store `name`, as [`Self::register`] does.
    fn register_shared(
        &self,
        name: &str,
        storage: Arc<dyn CollaborationStoragePort>,
    ) -> StoreResult<CollaborationService> {
        self.register_once(name, storage, || Ok::<_, StoreError>(()))
    }

    /// Registers `storage` as the store `name` once `prepared` has succeeded,
    /// and refuses a name the set already holds without running `prepared`.
    /// The set gives the name to no other store, and the store to no caller,
    /// until `prepared` has returned. `prepared` does not use the set.
    pub fn register_once<E: From<StoreError>>(
        &self,
        name: &str,
        storage: Arc<dyn CollaborationStoragePort>,
        prepared: impl FnOnce() -> Result<(), E>,
    ) -> Result<CollaborationService, E> {
        let mut stores = self
            .stores
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if stores.contains_key(name) {
            return Err(registered(name).into());
        }
        prepared()?;
        let service = self.unregistered(name, storage);
        stores.insert(name.to_string(), service.clone());
        Ok(service)
    }

    /// The store registered as `name`, or the storage `storage` builds
    /// registered under it when the set holds none.
    pub fn store_or_register<P: CollaborationStoragePort + 'static>(
        &self,
        name: &str,
        storage: impl FnOnce() -> P,
    ) -> CollaborationService {
        if let Some(existing) = self.store(name) {
            return existing;
        }
        let mut stores = self
            .stores
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        stores
            .entry(name.to_string())
            .or_insert_with(|| self.unregistered(name, Arc::new(storage())))
            .clone()
    }

    /// A service named `name` over `storage`, as a store of this set is
    /// served, which the set does not hold: a copy of a store kept in
    /// another storage is read through one.
    pub fn unregistered(
        &self,
        name: &str,
        storage: Arc<dyn CollaborationStoragePort>,
    ) -> CollaborationService {
        CollaborationService::within(
            storage,
            self.plans,
            self.policy,
            self.key.clone(),
            self.clock.clone(),
            Shared {
                counters: self.counters.clone(),
                changes: self.changes.clone(),
            },
            name.to_string(),
        )
        .with_pause(self.pause.clone())
    }

    /// The store registered as `name`.
    pub fn store(&self, name: &str) -> Option<CollaborationService> {
        self.read().get(name).cloned()
    }

    /// Removes the store registered as `name` from the set, leaving its
    /// envelopes where they are. Returns whether the set held it.
    pub fn forget(&self, name: &str) -> bool {
        self.stores
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(name)
            .is_some()
    }

    /// Every store in the set, by name.
    pub fn stores(&self) -> Vec<(String, CollaborationService)> {
        self.read()
            .iter()
            .map(|(name, service)| (name.clone(), service.clone()))
            .collect()
    }

    /// The feed every store in the set announces its changes on.
    pub fn changes(&self) -> &ChangeFeed {
        &self.changes
    }

    /// What the stores in the set have counted between them.
    pub fn counters(&self) -> CollaborationRuntimeCountersSnapshot {
        self.counters.snapshot()
    }

    fn read(&self) -> std::sync::RwLockReadGuard<'_, BTreeMap<String, CollaborationService>> {
        self.stores
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

impl CollaborationService {
    /// A service for documents of `plans` committing through `storage`, whose
    /// writers write under peers `key` allocates, which reads the time from
    /// `clock`, and whose changes name `source` as their source.
    pub fn new(
        storage: impl CollaborationStoragePort + 'static,
        plans: &'static [GeneratedCollaborationEntitySpec],
        policy: CommitPolicy,
        key: PeerKey,
        clock: WallClock,
        source: impl Into<String>,
    ) -> Self {
        Self::within(
            Arc::new(storage),
            plans,
            policy,
            key,
            clock,
            Shared::default(),
            source.into(),
        )
    }

    /// A service sharing `shared`, as the stores of one set do.
    fn within(
        storage: Arc<dyn CollaborationStoragePort>,
        plans: &'static [GeneratedCollaborationEntitySpec],
        policy: CommitPolicy,
        key: PeerKey,
        clock: WallClock,
        shared: Shared,
        source: String,
    ) -> Self {
        let Shared { counters, changes } = shared;
        Self {
            storage,
            plans,
            policy,
            key,
            clock,
            pause: Pause::default(),
            admission: Arc::default(),
            journal_wake: tokio::sync::watch::channel(()).0,
            digests: Default::default(),
            presence: Default::default(),
            traceparent: None,
            residency: Arc::new(Residency::new(counters.clone())),
            counters,
            changes,
            source: source.into(),
            #[cfg(test)]
            faults: CollaborationFaults::default(),
        }
    }

    pub fn storage(&self) -> &dyn CollaborationStoragePort {
        self.storage.as_ref()
    }

    /// A new block of peers for `principal` to write `document` under.
    /// Allocating writes nothing.
    pub fn allocate_peers(
        &self,
        principal: &Principal,
        document: &CollaborationDocumentId,
    ) -> PeerBlock {
        self.key.allocate(principal, document)
    }

    /// The principal the service's own writes are made by.
    fn system(&self) -> Principal {
        Principal::new(self.source.as_ref(), ActorKind::System)
    }

    /// A peer for a write the service makes itself to `document`.
    fn system_peer(&self, document: &CollaborationDocumentId) -> u64 {
        self.key.allocate(&self.system(), document).base
    }

    /// The feed this service announces each change to a document's accepted
    /// state on: a commit, a repair or a deletion.
    pub fn changes(&self) -> &ChangeFeed {
        &self.changes
    }

    /// The service, waiting by `pause` before it tries a contended commit
    /// again.
    pub fn with_pause(self, pause: Pause) -> Self {
        Self { pause, ..self }
    }

    /// The name the store's changes name as their source.
    pub fn name(&self) -> &str {
        &self.source
    }

    /// Stops the store's writes, and returns once each write operation that
    /// began before has ended. Every clone of the service then refuses a
    /// write as `collaboration_store_closing`, and a refused operation
    /// writes nothing. The calling thread is in no write operation.
    pub fn close_to_writes(&self) {
        self.admission.close();
    }

    /// Accepts writes again after [`Self::close_to_writes`], unless the
    /// store was released.
    pub fn reopen_to_writes(&self) {
        self.admission.reopen();
    }

    /// Refuses every write from now on, as `collaboration_store_released`:
    /// no clone of the service accepts a write again.
    pub fn release(&self) {
        self.admission.release();
    }

    /// Binds the calling request's trace context to writes through this handle.
    pub fn with_traceparent(&self, traceparent: impl Into<String>) -> Self {
        Self {
            traceparent: Some(traceparent.into()),
            ..self.clone()
        }
    }

    fn event(
        &self,
        kind: ChangeKind,
        document: &CollaborationDocumentId,
        incarnation: &str,
        actor: &Principal,
        generation: Option<u64>,
    ) -> ChangeEvent {
        let mut event = ChangeEvent::new(
            Uuid::new_v4().to_string(),
            self.source.as_ref(),
            kind,
            format!("{:.3}", self.clock.utc()),
            generation,
            actor,
            ChangeData {
                accepted_by: None,
                entity: document.entity.clone(),
                resource_id: document.resource_id.clone(),
                incarnation: incarnation.to_owned(),
                sequence: 0,
                diff: Vec::new(),
                etag_before: None,
                etag_after: None,
                frontier_before: None,
                frontier_after: None,
                operation_id: None,
            },
        );
        event.traceparent = self.traceparent.clone();
        event
    }

    fn baseline(
        &self,
        doc: &CollaborationDocumentId,
        envelope: &DurableCollaborationEnvelope,
    ) -> StoreResult<ChangeEvent> {
        let mut event = self.event(
            ChangeKind::Baseline,
            doc,
            &envelope.incarnation,
            &self.system(),
            Some(envelope.generation),
        );
        event.data.etag_after = Some(envelope.etag());
        if let Some(plan) = self
            .plans
            .iter()
            .find(|p| p.name == doc.entity && p.schema_version == envelope.schema_version)
        {
            let replica = load_authoring_document(plan, doc, envelope)?;
            event.data.frontier_after = Some(replica.accepted_frontier_base64());
            let snapshot = replica
                .materialized_document(&envelope.etag())
                .map_err(|error| replica_error(doc, error))?;
            event.data.diff = clerkenwell_doc::document_changes(plan, None, Some(&snapshot))
                .map_err(|e| replica_error(doc, e))?;
        }
        Ok(event)
    }

    fn prior_head(
        &self,
        doc: &CollaborationDocumentId,
        envelope: &DurableCollaborationEnvelope,
    ) -> StoreResult<history::HistoryNode> {
        match &envelope.history {
            Some(node) => {
                self.validate_live_head(
                    doc,
                    node,
                    Some((&envelope.incarnation, envelope.generation)),
                )?;
                Ok(node.clone())
            }
            None => Ok(history::HistoryNode::first(self.baseline(doc, envelope)?)),
        }
    }

    /// Starts history at an existing document's accepted generation. Earlier attribution is unknown.
    pub fn initialise_history(&self, doc: &CollaborationDocumentId) -> StoreResult<()> {
        let _admitted = self.admission.admit()?;
        loop {
            let read = self.read_envelope(doc)?.ok_or_else(|| missing_state(doc))?;
            if read.envelope.history.is_some() {
                return Ok(());
            }
            let mut envelope = read.envelope.clone();
            let baseline = self.prior_head(doc, &envelope)?;
            let journalled = [JournalPosition::of(&baseline.event)];
            envelope.history = Some(baseline);
            if self
                .swap(doc, Some(&read.version), &envelope, &journalled, &[])?
                .is_some()
            {
                self.journal_wake.send_replace(());
                return Ok(());
            }
        }
    }

    fn terminal(
        &self,
        doc: &CollaborationDocumentId,
        previous: &history::HistoryNode,
        actor: &Principal,
    ) -> StoreResult<ChangeEvent> {
        let head = &previous.event;
        let generation = head
            .generation
            .and_then(|g| g.checked_add(1))
            .ok_or_else(|| corrupt_state(doc, "invalid terminal generation"))?;
        let mut event = self.event(
            ChangeKind::Deleted,
            doc,
            &head.data.incarnation,
            actor,
            Some(generation),
        );
        event.data.etag_before = head.data.etag_after.clone();
        event.data.frontier_before = head.data.frontier_after.clone();
        event.data.diff.push(clerkenwell_events::ChangeDelta {
            path: vec![],
            operation: clerkenwell_events::ChangeOperation::Remove,
        });
        Ok(event)
    }

    /// The accepted frontier `envelope` holds, when its plan can read it.
    fn accepted_frontier(&self, envelope: &DurableCollaborationEnvelope) -> Option<String> {
        let plan = self
            .plans
            .iter()
            .find(|plan| plan.name == envelope.entity)?;
        let document =
            CollaborationDocumentId::new(envelope.entity.clone(), envelope.resource_id.clone());
        // The held replica, when it is of this state, serves the readers the
        // announcement brings as well.
        let held = self
            .residency
            .get(&self.storage.source(&document))
            .filter(|held| {
                held.envelope.checkpoint_sha256 == envelope.checkpoint_sha256
                    && held.envelope.schema_version == envelope.schema_version
            });
        match held {
            Some(held) => Self::replica(plan, &document, &held).ok(),
            None => load_authoring_document(plan, &document, envelope)
                .ok()
                .map(Arc::new),
        }
        .map(|authoring| authoring.accepted_frontier_base64())
    }

    /// `document`'s validated envelope, or `None` when it has none.
    #[cfg(any(test, feature = "testing"))]
    pub(crate) fn load(
        &self,
        document: &CollaborationDocumentId,
    ) -> StoreResult<Option<DurableCollaborationEnvelope>> {
        Ok(self
            .read_envelope(document)?
            .map(|read| read.envelope.clone()))
    }

    /// What `document` is, or `None` when none is stored.
    pub fn summary(
        &self,
        document: &CollaborationDocumentId,
    ) -> StoreResult<Option<CollaborationDocumentSummary>> {
        Ok(self
            .read_envelope(document)?
            .map(|read| CollaborationDocumentSummary::of(&read)))
    }

    /// What every stored document of `entity` is, in resource order.
    pub fn summaries(&self, entity: &str) -> StoreResult<Vec<CollaborationDocumentSummary>> {
        let mut summaries = Vec::new();
        for source in self.storage.sources(entity)? {
            if let Some(read) = self.resident(&source, None)? {
                summaries.push(CollaborationDocumentSummary::of(&read));
            }
        }
        summaries.sort_by(|left, right| left.document.resource_id.cmp(&right.document.resource_id));
        Ok(summaries)
    }

    /// `document`'s accepted state materialised with what it is, or `None`
    /// when none is stored.
    pub fn read_document(
        &self,
        plan: &'static GeneratedCollaborationEntitySpec,
        document: &CollaborationDocumentId,
    ) -> StoreResult<Option<CollaborationDocumentRead>> {
        let Some(resident) = self.read_envelope(document)? else {
            return Ok(None);
        };
        self.materialized_read(plan, document, &resident).map(Some)
    }

    fn materialized_read(
        &self,
        plan: &'static GeneratedCollaborationEntitySpec,
        document: &CollaborationDocumentId,
        resident: &Resident,
    ) -> StoreResult<CollaborationDocumentRead> {
        Ok(CollaborationDocumentRead {
            document: (*Self::materialized(plan, document, resident)?).clone(),
            accepted_frontier_base64: Self::replica(plan, document, resident)?
                .accepted_frontier_base64(),
            summary: CollaborationDocumentSummary::of(resident),
        })
    }

    /// Reads a set in one storage request. Each result corresponds to the
    /// document in the same position. A caller needing a consistent aggregate
    /// can check its manifest revision after reading the members.
    pub fn read_documents(
        &self,
        plan: &'static GeneratedCollaborationEntitySpec,
        documents: &[CollaborationDocumentId],
    ) -> StoreResult<Vec<Option<CollaborationDocumentRead>>> {
        let sources: Vec<_> = documents
            .iter()
            .map(|doc| self.storage.source(doc))
            .collect();
        let rows = self.storage.read_many(&sources)?;
        if rows.len() != documents.len() {
            return Err(StoreError::internal("Incomplete envelope batch."));
        }
        documents
            .iter()
            .zip(&sources)
            .zip(rows)
            .map(|((doc, source), row)| {
                let Some(resident) = self.hold_read(source, Some(doc), None, row)? else {
                    return Ok(None);
                };
                self.materialized_read(plan, doc, &resident).map(Some)
            })
            .collect()
    }

    /// An anchor at `offset`, in UTF-16 code units, of the declared text
    /// field `field_path` of `document`'s accepted state, holding to the
    /// character `affinity` names. The anchor resolves to its place after
    /// edits before it, in the store and in a client's replica of the
    /// document.
    pub fn text_anchor(
        &self,
        plan: &'static GeneratedCollaborationEntitySpec,
        document: &CollaborationDocumentId,
        field_path: &str,
        identities: &HashMap<String, String>,
        offset: usize,
        affinity: TextAffinity,
    ) -> StoreResult<String> {
        let resident = self
            .read_envelope(document)?
            .ok_or_else(|| not_stored(document))?;
        Self::replica(plan, document, &resident)?
            .text_anchor(field_path, identities, offset, affinity)
            .map_err(|error| replica_error(document, error))
    }

    /// The place `anchor` names in the declared text field `field_path` of
    /// `document`'s accepted state, or `None` when the document's history
    /// holds no character the anchor holds to: an anchor made in another
    /// incarnation of the document.
    pub fn resolve_text_anchor(
        &self,
        plan: &'static GeneratedCollaborationEntitySpec,
        document: &CollaborationDocumentId,
        field_path: &str,
        identities: &HashMap<String, String>,
        anchor: &str,
    ) -> StoreResult<Option<TextPlace>> {
        let resident = self
            .read_envelope(document)?
            .ok_or_else(|| not_stored(document))?;
        Self::replica(plan, document, &resident)?
            .resolve_text_anchor(field_path, identities, anchor)
            .map_err(|error| replica_error(document, error))
    }

    /// Stores `envelope` for a document that has none, and returns the
    /// document's envelope either way.
    #[cfg(test)]
    pub(crate) fn install(
        &self,
        envelope: DurableCollaborationEnvelope,
    ) -> StoreResult<DurableCollaborationEnvelope> {
        let _admitted = self.admission.admit()?;
        let document =
            CollaborationDocumentId::new(envelope.entity.clone(), envelope.resource_id.clone());
        loop {
            if let Some(current) = self.load(&document)? {
                return Ok(current);
            }
            if self.swap(&document, None, &envelope, &[], &[])?.is_some() {
                return Ok(envelope);
            }
        }
    }

    fn read_envelope(
        &self,
        document: &CollaborationDocumentId,
    ) -> StoreResult<Option<Arc<Resident>>> {
        self.resident(&self.storage.source(document), Some(document))
    }

    /// The document kept at `source` as this service holds it. What it holds
    /// is served while the storage port's stamp vouches for it, and kept when
    /// the bytes read in its place carry its version; anything else is read,
    /// judged as `document`'s envelope (or as the envelope it names) and held.
    fn resident(
        &self,
        source: &str,
        document: Option<&CollaborationDocumentId>,
    ) -> StoreResult<Option<Arc<Resident>>> {
        let held = self.residency.get(source);
        // Taken before the read, so a write between the two leaves a stamp
        // that no longer vouches for what was read.
        let stamp = self.storage.stamp(source)?;
        if let Some(held) = held
            .as_ref()
            .filter(|held| held.vouched_for_by(stamp.as_deref()))
        {
            return Ok(Some(held.clone()));
        }
        self.hold_read(source, document, stamp, self.storage.read(source)?)
    }

    fn hold_read(
        &self,
        source: &str,
        document: Option<&CollaborationDocumentId>,
        stamp: Option<String>,
        stored: Option<StoredEnvelope>,
    ) -> StoreResult<Option<Arc<Resident>>> {
        let held = self.residency.get(source);
        let Some(stored) = stored else {
            self.residency.forget(source);
            return Ok(None);
        };
        if let Some(held) = held.filter(|held| held.version == stored.version) {
            held.restamp(stamp);
            return Ok(Some(held));
        }
        if self.deleted_head(source, &stored.bytes)?.is_some() {
            self.residency.forget(source);
            return Ok(None);
        }
        let envelope = parse_envelope(document, source, &stored.bytes)?;
        let peers = match document {
            Some(document) => self.validate_envelope(document, &envelope)?,
            None => self.validate_envelope(
                &CollaborationDocumentId::new(
                    envelope.entity.clone(),
                    envelope.resource_id.clone(),
                ),
                &envelope,
            )?,
        };
        let resident = Arc::new(Resident::new(stored.version, stamp, envelope, peers));
        self.residency.hold(source, resident.clone());
        Ok(Some(resident))
    }

    fn validate_envelope(
        &self,
        document: &CollaborationDocumentId,
        envelope: &DurableCollaborationEnvelope,
    ) -> StoreResult<BTreeMap<u64, u64>> {
        self.journals().validate_envelope(document, envelope)
    }

    /// The replica of the document `resident` holds, built once.
    fn replica(
        plan: &'static GeneratedCollaborationEntitySpec,
        document: &CollaborationDocumentId,
        resident: &Resident,
    ) -> StoreResult<Arc<CollaborationReplica>> {
        resident.replica(|envelope| load_authoring_document(plan, document, envelope))
    }

    /// The document `resident` holds, materialised once.
    fn materialized(
        plan: &'static GeneratedCollaborationEntitySpec,
        document: &CollaborationDocumentId,
        resident: &Resident,
    ) -> StoreResult<Arc<Value>> {
        let replica = Self::replica(plan, document, resident)?;
        resident.materialized(|| {
            replica
                .materialized_document(&resident.envelope.etag())
                .map_err(|error| replica_error(document, error))
        })
    }

    /// Stores `envelope` as `document`'s if the stored version is still
    /// `expected`, returning the document as the service now holds it, or
    /// `None` when the stored version has moved. `journalled` names each
    /// event `envelope` adds to the document's journal, oldest first, for
    /// the store's change log.
    fn swap(
        &self,
        document: &CollaborationDocumentId,
        expected: Option<&str>,
        envelope: &DurableCollaborationEnvelope,
        journalled: &[JournalPosition],
        blocks: &[HistoryBlock],
    ) -> StoreResult<Option<Arc<Resident>>> {
        let _admitted = self.admission.admit()?;
        let peers = self.validate_envelope(document, envelope)?;
        let bytes = encode_envelope(envelope)?;
        let Some(version) = write_one(
            self.storage.as_ref(),
            document,
            expected,
            &bytes,
            journalled,
            blocks,
        )?
        else {
            return Ok(None);
        };
        let resident = Arc::new(Resident::new(version, None, envelope.clone(), peers));
        self.residency
            .hold(&self.storage.source(document), resident.clone());
        Ok(Some(resident))
    }

    /// Removes `document`'s envelope if its stored version is still
    /// `expected`, and stops holding it.
    fn remove(&self, document: &CollaborationDocumentId, expected: &str) -> StoreResult<bool> {
        let _admitted = self.admission.admit()?;
        let removed = self.storage.compare_and_remove(document, expected)?;
        if removed {
            self.residency.forget(&self.storage.source(document));
        }
        Ok(removed)
    }

    /// Appends `commit`'s operation to the envelope the service read, or
    /// reports it as a duplicate of one that envelope already holds.
    fn commit(
        &self,
        current: Option<&Arc<Resident>>,
        commit: CollaborationCommit,
        plan: &'static GeneratedCollaborationEntitySpec,
        materialized: &Value,
    ) -> StoreResult<CollaborationCommitOutcome> {
        let document = commit.document.clone();
        let operation_id = commit.operation_id.clone();
        if let Some(read) = current {
            let envelope = &read.envelope;
            if let Some(existing) = envelope
                .retained_operations
                .iter()
                .find(|operation| operation.operation_id == operation_id)
            {
                if existing.update_sha256 == sha256_hex(&commit.imported_update) {
                    return Ok(CollaborationCommitOutcome::Duplicate(read.clone()));
                }
                return Err(operation_id_collision(&document, &operation_id));
            }
            if commit.accepter.is_none()
                && (!commit.has_new_operations
                    || envelope.checkpoint_sha256 == sha256_hex(&commit.accepted_update))
            {
                return Ok(CollaborationCommitOutcome::Duplicate(read.clone()));
            }
        }
        let current_envelope = current.map(|read| &read.envelope);
        if let Some(envelope) = current_envelope {
            let bound_elsewhere: Vec<String> = commit
                .peers
                .iter()
                .filter(|peer| {
                    envelope
                        .peers
                        .get(peer)
                        .is_some_and(|bound| *bound != commit.actor)
                })
                .map(u64::to_string)
                .collect();
            if !bound_elsewhere.is_empty() {
                return Err(StoreError::conflict(format!(
                    "Collaboration document {}/{} binds peers {} to another principal.",
                    document.entity,
                    document.resource_id,
                    bound_elsewhere.join(", ")
                ))
                .with_data(serde_json::json!({
                    "code": "collaboration_peer_bound",
                    "entity": document.entity,
                    "resource_id": document.resource_id,
                    "peers": bound_elsewhere,
                })));
            }
        }
        let mut envelope = self.next_envelope(current_envelope, &document, &commit)?;
        let mut expected = current.map(|read| read.version.clone());
        let mut prior = current_envelope
            .map(|e| self.prior_head(&document, e))
            .transpose()?;
        // A document that had no journal is given a baseline, which the
        // commit journals with its own event.
        let mut journalled: Vec<JournalPosition> = prior
            .iter()
            .filter(|_| current_envelope.is_some_and(|e| e.history.is_none()))
            .map(|baseline| JournalPosition::of(&baseline.event))
            .collect();
        let mut blocks = Vec::new();
        let mut closed = None;
        let migrated = current_envelope.is_some_and(|e| e.incarnation != envelope.incarnation);
        if let Some(head) = prior.as_ref().filter(|_| migrated) {
            let terminal = self.append_node(
                &document,
                prior.as_ref(),
                self.terminal(&document, head, &commit.actor)?,
                &mut blocks,
            )?;
            journalled.push(JournalPosition::of(&terminal.event));
            closed = Some(terminal.event.clone());
            prior = Some(terminal);
        } else if current.is_none() {
            let source = self.storage.source(&document);
            let stored = self.storage.read(&source)?;
            // A restoration is committed over the tombstone it was read from.
            if let Some(restoration) = &commit.restores {
                if stored.as_ref().map(|stored| &stored.version) != Some(&restoration.over) {
                    return Ok(CollaborationCommitOutcome::Stale);
                }
            }
            if let Some(stored) = stored {
                let Some(tail) = self.deleted_head(&source, &stored.bytes)? else {
                    return Ok(CollaborationCommitOutcome::Stale);
                };
                if commit.incarnation.is_some() {
                    self.check_new_incarnation(&document, tail.clone(), &envelope.incarnation)?;
                }
                prior = Some(tail);
                expected = Some(stored.version);
            }
        }
        let before = current
            .filter(|_| !migrated)
            .map(|r| Self::materialized(plan, &document, r))
            .transpose()?;
        let mut event = self.event(
            ChangeKind::Committed,
            &document,
            &envelope.incarnation,
            &commit.actor,
            Some(envelope.generation),
        );
        if let Some(accepter) = commit.accepter {
            let proposal = envelope
                .proposals
                .get_mut(&operation_id)
                .ok_or_else(|| proposals::missing(&operation_id))?;
            proposal.decide(ProposalStatus::Accepted {
                by: accepter.clone(),
                generation: envelope.generation,
            })?;
            event.proposalstate = Some("accepted".into());
            event.data.accepted_by = Some(accepter);
        }
        event.intent = commit.intent;
        event.data.operation_id = Some(operation_id);
        event.data.etag_before = current_envelope
            .filter(|_| !migrated)
            .map(DurableCollaborationEnvelope::etag);
        event.data.etag_after = Some(envelope.etag());
        event.data.frontier_before = if before.is_some() {
            commit.frontier_before
        } else {
            None
        };
        event.data.frontier_after = commit
            .frontier_after
            .or_else(|| self.accepted_frontier(&envelope));
        event.data.diff =
            clerkenwell_doc::document_changes(plan, before.as_deref(), Some(materialized))
                .map_err(|e| replica_error(&document, e))?;
        let head = self.append_node(&document, prior.as_ref(), event, &mut blocks)?;
        journalled.push(JournalPosition::of(&head.event));
        envelope.history = Some(head.clone());
        // Hold the presence read lock through CAS so a subscription and an agent commit have a definite order.
        let accepted = {
            let presence = self
                .presence
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if head.event.data.accepted_by.is_none() {
                presence.check_direct(&document, &commit.actor, envelope.proposal_policy)?;
            }
            self.swap(
                &document,
                expected.as_deref(),
                &envelope,
                &journalled,
                &blocks,
            )?
        };
        let Some(accepted) = accepted else {
            return Ok(CollaborationCommitOutcome::Stale);
        };
        // A migration's commit closes the incarnation it leaves in the same write.
        let change: Vec<ChangeEvent> = closed.into_iter().chain([head.event]).collect();
        self.publish_change(&change);
        Ok(CollaborationCommitOutcome::Accepted(accepted))
    }

    /// The envelope `document` has once `commit` is accepted over `current`,
    /// its history kept within the service's commit policy.
    fn next_envelope(
        &self,
        current: Option<&DurableCollaborationEnvelope>,
        document: &CollaborationDocumentId,
        commit: &CollaborationCommit,
    ) -> StoreResult<DurableCollaborationEnvelope> {
        let sequence = current
            .map_or(0, |state| state.checkpoint_sequence)
            .checked_add(1)
            .ok_or_else(|| corrupt_state(document, "checkpoint sequence exhausted"))?;
        let schema_changed =
            current.is_some_and(|state| state.schema_version != commit.schema_version);
        let mut retained_operations = if schema_changed {
            Vec::new()
        } else {
            current.map_or_else(Vec::new, |state| state.retained_operations.clone())
        };
        retained_operations.push(CollaborationOperation::from_update(
            commit.operation_id.clone(),
            sequence,
            commit.schema_version,
            commit.actor.clone(),
            commit.intent.clone(),
            &commit.imported_update,
        ));
        let restored = || {
            commit
                .restores
                .as_ref()
                .map(|restoration| restoration.peers.clone())
        };
        let mut peers = current.map_or_else(
            || restored().unwrap_or_default(),
            |state| state.peers.clone(),
        );
        for peer in &commit.peers {
            peers.entry(*peer).or_insert_with(|| commit.actor.clone());
        }
        let kept = self.policy.retained_operations;
        if retained_operations.len() > kept {
            retained_operations.drain(0..retained_operations.len() - kept);
        }
        let retained_from = retained_operations
            .first()
            .map_or(sequence, |operation| operation.sequence);
        let incarnation = commit
            .incarnation
            .clone()
            .or_else(|| current.map(|state| state.incarnation.clone()))
            .unwrap_or_else(new_incarnation);
        Ok(DurableCollaborationEnvelope {
            history: None,
            proposal_policy: current.map_or(self.policy.proposals, |e| e.proposal_policy),
            proposals: current
                .filter(|e| e.incarnation == incarnation)
                .map(|e| e.proposals.clone())
                .unwrap_or_default(),
            envelope_version: ENVELOPE_VERSION,
            entity: document.entity.clone(),
            resource_id: document.resource_id.clone(),
            incarnation,
            schema_version: commit.schema_version,
            generation: current
                .map_or(0, |state| state.generation)
                .checked_add(1)
                .ok_or_else(|| corrupt_state(document, "document generation exhausted"))?,
            checkpoint_sequence: sequence,
            compacted_through_sequence: retained_from.saturating_sub(1),
            checkpoint_update_base64: BASE64.encode(&commit.accepted_update),
            checkpoint_sha256: sha256_hex(&commit.accepted_update),
            checkpoint_bytes: commit.accepted_update.len(),
            retained_operations,
            peers,
        })
    }

    pub fn detail(
        &self,
        plan: &'static GeneratedCollaborationEntitySpec,
        document: &CollaborationDocumentId,
    ) -> StoreResult<Option<Value>> {
        let Some(resident) = self.read_envelope(document)? else {
            return Ok(None);
        };
        Ok(Some(
            (*Self::materialized(plan, document, &resident)?).clone(),
        ))
    }

    /// Who made `document`'s operations, or `None` when none is stored.
    pub fn attribution(
        &self,
        document: &CollaborationDocumentId,
    ) -> StoreResult<Option<CollaborationAttribution>> {
        Ok(self.read_envelope(document)?.map(|resident| {
            let envelope = &resident.envelope;
            CollaborationAttribution {
                peers: envelope.peers.clone(),
                operations: envelope
                    .retained_operations
                    .iter()
                    .map(|operation| AttributedOperation {
                        operation_id: operation.operation_id.clone(),
                        sequence: operation.sequence,
                        actor: operation.actor.clone(),
                        intent: operation.intent.clone(),
                    })
                    .collect(),
            }
        }))
    }

    /// Reads the complete accepted operations, version and etag together for store replication.
    pub fn checkpoint(
        &self,
        plan: &'static GeneratedCollaborationEntitySpec,
        document: &CollaborationDocumentId,
    ) -> StoreResult<CollaborationAuthoringState> {
        self.read_authoring_state(plan, document, None, true)
    }

    /// The accepted state for a peer that holds what `held` names, or
    /// nothing when it is `None`.
    pub fn authoring_state(
        &self,
        plan: &'static GeneratedCollaborationEntitySpec,
        document: &CollaborationDocumentId,
        held: Option<CollaborationHeld<'_>>,
    ) -> StoreResult<CollaborationAuthoringState> {
        self.read_authoring_state(plan, document, held, false)
    }

    fn read_authoring_state(
        &self,
        plan: &'static GeneratedCollaborationEntitySpec,
        document: &CollaborationDocumentId,
        held: Option<CollaborationHeld<'_>>,
        checkpoint: bool,
    ) -> StoreResult<CollaborationAuthoringState> {
        let resident = self
            .read_envelope(document)?
            .ok_or_else(|| not_stored(document))?;
        let authoring = Self::replica(plan, document, &resident)?;
        let envelope = &resident.envelope;
        let snapshot = |base| authoring.export_shallow_snapshot_base64(base);
        let fresh = || snapshot(None).map_err(|error| replica_error(document, error));
        let (lacking, replaces_held) = match held {
            None if checkpoint => (envelope.checkpoint_update_base64.clone(), false),
            None => (fresh()?, false),
            Some(CollaborationHeld::SnapshotFrom(base)) => match snapshot(Some(base)) {
                Ok(snapshot) => (snapshot, false),
                Err(CollaborationReplicaError::UnknownFrontier) => (fresh()?, true),
                Err(error) => return Err(replica_error(document, error)),
            },
            Some(CollaborationHeld::Frontier(held)) => {
                match authoring.export_incremental_update_base64(held) {
                    Ok(lacking) => (lacking, false),
                    // A frontier from another history places nothing the peer holds.
                    Err(CollaborationReplicaError::UnknownFrontier) => (fresh()?, true),
                    Err(error) => return Err(replica_error(document, error)),
                }
            }
            // A version of another incarnation names nothing of this history.
            Some(CollaborationHeld::Version(held))
                if held.incarnation != resident.accepted.incarnation =>
            {
                (fresh()?, true)
            }
            Some(CollaborationHeld::Version(held)) => (
                authoring
                    .export_update_since_version_base64(&held.peers)
                    .map_err(|error| replica_error(document, error))?,
                false,
            ),
        };
        Ok(CollaborationAuthoringState {
            schema_version: envelope.schema_version,
            version: resident.accepted.clone(),
            accepted_frontier_base64: authoring.accepted_frontier_base64(),
            update_base64: lacking,
            etag: envelope.etag(),
            replaces_held,
        })
    }

    /// Commits `request`'s update, made by its actor, or refuses it. Every
    /// refusal is audited; an import whose refusal cannot be audited fails.
    pub fn import<E: From<StoreError>>(
        &self,
        plan: &'static GeneratedCollaborationEntitySpec,
        request: CollaborationImportRequest,
        validate: impl Fn(&CollaborationCandidate<'_>) -> Result<(), E>,
    ) -> Result<CollaborationImportResult, E> {
        let _admitted = self.admission.admit()?;
        self.import_recognising(plan, request, Retried::ByUpdate, validate)
    }

    /// Commits the update a generated import mutation's parameters carry,
    /// made to `document` by `actor`, as [`import`](Self::import) commits a
    /// request. An update no request can hold is refused as an import is: one
    /// whose schema version is out of a version's range, and an incremental
    /// one without a base frontier.
    pub fn import_update<E: From<StoreError>>(
        &self,
        plan: &'static GeneratedCollaborationEntitySpec,
        document: CollaborationDocumentId,
        actor: &Principal,
        update: impl Into<CollaborationImportUpdate>,
        validate: impl Fn(&CollaborationCandidate<'_>) -> Result<(), E>,
    ) -> Result<CollaborationImportResult, E> {
        let _admitted = self.admission.admit()?;
        let mut update = update.into();
        let Ok(schema_version) = u32::try_from(update.collaboration_schema_version) else {
            let error = unsupported_schema_version(
                &document,
                update.collaboration_schema_version,
                plan.schema_version,
            );
            return Err(self.refuse_update(actor, &document, &update, error));
        };
        let base_frontier_base64 = match (update.exchange_mode, update.base_frontier_base64.take())
        {
            (CollaborationExchangeMode::Bootstrap, _) => String::new(),
            (CollaborationExchangeMode::Incremental, Some(base)) => base,
            (CollaborationExchangeMode::Incremental, None) => {
                let error = StoreError::invalid_request(
                    "An incremental import names the frontier its update follows.",
                )
                .with_data(serde_json::json!({
                    "code": "invalid_collaboration_update",
                    "entity": document.entity,
                    "resource_id": document.resource_id,
                }));
                return Err(self.refuse_update(actor, &document, &update, error));
            }
        };
        self.import(
            plan,
            CollaborationImportRequest {
                document,
                schema_version,
                operation_id: update.operation_id,
                exchange_mode: update.exchange_mode,
                base_frontier_base64,
                update_base64: update.update_base64,
                fence: match update.expected_etag {
                    Some(etag) => ImportFence::Etag(etag),
                    None => ImportFence::Frontier,
                },
                actor: actor.clone(),
                peer_nonces: update.peer_nonces,
                intent: update.intent,
            },
            validate,
        )
    }

    /// `error`, which refuses `update` before a request holds it, audited as
    /// an import's refusal is. A refusal that cannot be audited fails.
    fn refuse_update<E: From<StoreError>>(
        &self,
        actor: &Principal,
        document: &CollaborationDocumentId,
        update: &CollaborationImportUpdate,
        error: StoreError,
    ) -> E {
        let code = error
            .data
            .as_ref()
            .and_then(|data| data["code"].as_str())
            .unwrap_or("collaboration_import_refused");
        let audited = self.audit_request(
            actor,
            document,
            CollaborationAuditEvent::Refusal {
                operation_id: update.operation_id.clone(),
                code: code.to_owned(),
                base_frontier_base64: update.base_frontier_base64.clone().unwrap_or_default(),
                conflict_paths: Vec::new(),
                update_base64_sha256: sha256_hex(update.update_base64.as_bytes()),
            },
        );
        match audited {
            Ok(()) => error.into(),
            Err(unaudited) => unaudited.into(),
        }
    }

    /// Commits `request` as `import` does, recognising a retry as `retried`
    /// says.
    fn import_recognising<E: From<StoreError>>(
        &self,
        plan: &'static GeneratedCollaborationEntitySpec,
        request: CollaborationImportRequest,
        retried: Retried,
        validate: impl Fn(&CollaborationCandidate<'_>) -> Result<(), E>,
    ) -> Result<CollaborationImportResult, E> {
        self.import_internal(plan, &request, retried, None, validate)
            .map_err(|failure| self.refuse(&request, failure))
    }

    /// `failure` of `request`, audited as its refusal unless the store failed
    /// internally. An import whose refusal cannot be audited fails.
    fn refuse<E: From<StoreError>>(
        &self,
        request: &CollaborationImportRequest,
        failure: ImportFailure<E>,
    ) -> E {
        match failure {
            ImportFailure::Store(error) if error.kind == StoreErrorKind::Internal => error.into(),
            ImportFailure::Store(error) => {
                let data = error.data.as_ref();
                let code = data
                    .and_then(|data| data["code"].as_str())
                    .map(|code| {
                        match (code, data.and_then(|data| data["conflict_kind"].as_str())) {
                            ("conflict", Some(kind)) => kind,
                            _ => code,
                        }
                    })
                    .unwrap_or("collaboration_import_refused");
                let conflict_paths = data
                    .and_then(|data| data["conflict_paths"].as_array())
                    .map(|paths| {
                        paths
                            .iter()
                            .filter_map(Value::as_str)
                            .map(str::to_owned)
                            .collect()
                    })
                    .unwrap_or_default();
                match self.audit_refusal(request, code, conflict_paths) {
                    Ok(()) => error.into(),
                    Err(unaudited) => unaudited.into(),
                }
            }
            ImportFailure::Invalid(error) => {
                match self.audit_refusal(request, "collaboration_document_invalid", Vec::new()) {
                    Ok(()) => error,
                    Err(unaudited) => unaudited.into(),
                }
            }
        }
    }

    /// Writes `creation`'s document as operations under a peer allocated to
    /// its actor, and commits them as the first version of a document the
    /// store does not hold. A document the store holds is refused as
    /// `collaboration_document_exists`. A retry of a creation the document
    /// still retains is answered as a duplicate, with the document as the
    /// store holds it.
    pub fn create<E: From<StoreError>>(
        &self,
        plan: &'static GeneratedCollaborationEntitySpec,
        creation: CollaborationDocumentCreation,
        validate: impl Fn(&CollaborationCandidate<'_>) -> Result<(), E>,
    ) -> Result<CollaborationImportResult, E> {
        let _admitted = self.admission.admit()?;
        let mut request = CollaborationImportRequest {
            document: creation.document,
            schema_version: plan.schema_version,
            operation_id: creation.operation_id,
            exchange_mode: CollaborationExchangeMode::Bootstrap,
            base_frontier_base64: String::new(),
            update_base64: String::new(),
            fence: ImportFence::Frontier,
            actor: creation.actor,
            peer_nonces: Vec::new(),
            intent: creation.intent,
        };
        match self.prepare_creation(plan, &mut request, &creation.created) {
            Ok(()) => self.import_recognising(plan, request, Retried::ByPrincipal, validate),
            Err(error) => Err(self.refuse(&request, ImportFailure::Store(error))),
        }
    }

    /// Fills `request` with `created` written as operations under a peer
    /// allocated to its actor. A creation the document retains as the
    /// operation that made it is not prepared again: it carries the retained
    /// update.
    fn prepare_creation(
        &self,
        plan: &'static GeneratedCollaborationEntitySpec,
        request: &mut CollaborationImportRequest,
        created: &Value,
    ) -> StoreResult<()> {
        let retained = self
            .read_envelope(&request.document)?
            .and_then(|resident| retained_creation(&resident, &request.operation_id));
        let block = self.allocate_peers(&request.actor, &request.document);
        request.update_base64 = match retained {
            Some(retained) => retained,
            None => CollaborationReplica::from_document(plan, created, block.base)
                .and_then(|replica| replica.export_update_base64())
                .map_err(|error| replica_error(&request.document, error))?,
        };
        request.peer_nonces = vec![block.nonce];
        Ok(())
    }

    /// Writes `edit`'s document as the operations between the accepted
    /// document and it, under a peer allocated to its actor, and commits them
    /// as an import fenced on the etag the document was read at. A document
    /// changed since is refused as a `collaboration_revision` conflict
    /// carrying the accepted document and its etag. A retry of an edit the
    /// document still retains is answered as a duplicate, with the document
    /// as the store holds it.
    pub fn edit<E: From<StoreError>>(
        &self,
        plan: &'static GeneratedCollaborationEntitySpec,
        edit: CollaborationDocumentEdit,
        validate: impl Fn(&CollaborationCandidate<'_>) -> Result<(), E>,
    ) -> Result<CollaborationImportResult, E> {
        let _admitted = self.admission.admit()?;
        let mut request = CollaborationImportRequest {
            document: edit.document,
            schema_version: plan.schema_version,
            operation_id: edit.operation_id,
            exchange_mode: CollaborationExchangeMode::Incremental,
            base_frontier_base64: String::new(),
            update_base64: String::new(),
            fence: ImportFence::Etag(edit.etag),
            actor: edit.actor,
            peer_nonces: Vec::new(),
            intent: edit.intent,
        };
        match self.prepare_edit(plan, &mut request, &edit.edited) {
            Ok(()) => self.import_recognising(plan, request, Retried::ByPrincipal, validate),
            Err(error) => Err(self.refuse(&request, ImportFailure::Store(error))),
        }
    }

    /// Fills `request` with the operations between the accepted document and
    /// `edited`, written under a peer allocated to its actor, and the
    /// frontier they were written from. An edit whose operation the document
    /// retains is not prepared again: it carries the retained update.
    fn prepare_edit(
        &self,
        plan: &'static GeneratedCollaborationEntitySpec,
        request: &mut CollaborationImportRequest,
        edited: &Value,
    ) -> StoreResult<()> {
        let resident = self
            .read_envelope(&request.document)?
            .ok_or_else(|| not_stored(&request.document))?;
        let mut replica = load_authoring_document(plan, &request.document, &resident.envelope)?;
        request.base_frontier_base64 = replica.accepted_frontier_base64();
        let block = self.allocate_peers(&request.actor, &request.document);
        request.update_base64 = match retained_update(&resident, &request.operation_id) {
            Some(retained) => retained,
            None => replica
                .set_peer(block.base)
                .and_then(|()| replica.replace_document(edited))
                .and_then(|()| {
                    replica.export_incremental_update_base64(&request.base_frontier_base64)
                })
                .map_err(|error| replica_error(&request.document, error))?,
        };
        request.peer_nonces = vec![block.nonce];
        Ok(())
    }

    /// Writes `edit`'s replacement of the text it read at its frontier, under
    /// a peer allocated to its actor, and commits it as an import fenced on
    /// that frontier: edits made since merge with it. Text other than what
    /// the field held at the frontier is refused as
    /// `collaboration_text_mismatch`. A retry of an edit the document still
    /// retains is answered as a duplicate, with the document as the store
    /// holds it.
    pub fn edit_text<E: From<StoreError>>(
        &self,
        plan: &'static GeneratedCollaborationEntitySpec,
        edit: CollaborationTextEdit,
        validate: impl Fn(&CollaborationCandidate<'_>) -> Result<(), E>,
    ) -> Result<CollaborationImportResult, E> {
        let _admitted = self.admission.admit()?;
        let mut request = CollaborationImportRequest {
            document: edit.document,
            schema_version: plan.schema_version,
            operation_id: edit.operation_id,
            exchange_mode: CollaborationExchangeMode::Incremental,
            base_frontier_base64: edit.frontier_base64,
            update_base64: String::new(),
            fence: ImportFence::Frontier,
            actor: edit.actor,
            peer_nonces: Vec::new(),
            intent: edit.intent,
        };
        let replacement = TextReplacement {
            field_path: &edit.field_path,
            identities: &edit.identities,
            read: &edit.read,
            replacement: &edit.replacement,
        };
        match self.prepare_text_edit(plan, &mut request, replacement) {
            Ok(()) => self.import_recognising(plan, request, Retried::ByPrincipal, validate),
            Err(error) => Err(self.refuse(&request, ImportFailure::Store(error))),
        }
    }

    /// Fills `request` with `replacement` prepared at its base frontier,
    /// written under a peer allocated to its actor. An edit whose operation
    /// the document retains is not prepared again: it carries the retained
    /// update.
    fn prepare_text_edit(
        &self,
        plan: &'static GeneratedCollaborationEntitySpec,
        request: &mut CollaborationImportRequest,
        replacement: TextReplacement<'_>,
    ) -> StoreResult<()> {
        let resident = self
            .read_envelope(&request.document)?
            .ok_or_else(|| not_stored(&request.document))?;
        let block = self.allocate_peers(&request.actor, &request.document);
        request.update_base64 = match retained_update(&resident, &request.operation_id) {
            Some(retained) => retained,
            None => Self::replica(plan, &request.document, &resident)?
                .prepare_text_replacement_at_frontier(
                    replacement.field_path,
                    replacement.identities,
                    &request.base_frontier_base64,
                    replacement.read,
                    replacement.replacement,
                    block.base,
                )
                .map_err(|error| replica_error(&request.document, error))?,
        };
        request.peer_nonces = vec![block.nonce];
        Ok(())
    }

    fn audit_refusal(
        &self,
        request: &CollaborationImportRequest,
        code: &str,
        conflict_paths: Vec<String>,
    ) -> StoreResult<()> {
        self.audit_request(
            &request.actor,
            &request.document,
            CollaborationAuditEvent::Refusal {
                operation_id: request.operation_id.clone(),
                code: code.to_owned(),
                base_frontier_base64: request.base_frontier_base64.clone(),
                conflict_paths,
                update_base64_sha256: sha256_hex(request.update_base64.as_bytes()),
            },
        )
    }

    /// Refuses the operations of `peers` unless each is in a block one of
    /// `request`'s nonces names for its actor.
    fn require_allocated_peers(
        &self,
        request: &CollaborationImportRequest,
        peers: &[u64],
    ) -> StoreResult<()> {
        let blocks: BTreeSet<u64> = request
            .peer_nonces
            .iter()
            .map(|nonce| self.key.base(&request.actor, &request.document, nonce))
            .collect();
        let unallocated: Vec<String> = peers
            .iter()
            .filter(|peer| !blocks.contains(&peers::block_of(**peer)))
            .map(u64::to_string)
            .collect();
        if unallocated.is_empty() {
            return Ok(());
        }
        Err(StoreError::invalid_request(format!(
            "The update for {}/{} holds operations under peers {} that were not allocated to {}.",
            request.document.entity,
            request.document.resource_id,
            unallocated.join(", "),
            request.actor.id
        ))
        .with_data(serde_json::json!({
            "code": "collaboration_peer_not_allocated",
            "entity": request.document.entity,
            "resource_id": request.document.resource_id,
            "peers": unallocated,
            "draft_retained": true,
        })))
    }

    fn import_internal<E>(
        &self,
        plan: &'static GeneratedCollaborationEntitySpec,
        request: &CollaborationImportRequest,
        retried: Retried,
        accepter: Option<&Principal>,
        validate: impl Fn(&CollaborationCandidate<'_>) -> Result<(), E>,
    ) -> Result<CollaborationImportResult, ImportFailure<E>> {
        if request.schema_version != plan.schema_version {
            return Err(unsupported_schema_version(
                &request.document,
                request.schema_version.into(),
                plan.schema_version,
            )
            .into());
        }
        if request.document.resource_id.trim().is_empty() {
            return Err(StoreError::invalid_request(
                "A collaboration resource identity must not be empty.",
            )
            .into());
        }
        if request.operation_id.trim().is_empty() {
            return Err(StoreError::invalid_request(
                "A collaboration import requires a stable non-empty operation_id.",
            )
            .with_data(serde_json::json!({
                "code": "invalid_collaboration_operation_id",
                "entity": request.document.entity,
                "resource_id": request.document.resource_id,
            }))
            .into());
        }
        let imported_update = BASE64
            .decode(request.update_base64.as_bytes())
            .map_err(|error| {
                StoreError::invalid_request(format!("Invalid update_base64: {error}")).with_data(
                    serde_json::json!({
                        "code": "invalid_collaboration_update",
                        "entity": request.document.entity,
                        "resource_id": request.document.resource_id,
                    }),
                )
            })?;

        for attempt in 0..self.policy.attempts.get() {
            if attempt > 0 {
                self.pause_before_attempt(attempt);
            }
            let read = self.read_envelope(&request.document)?;
            let current = match read.as_ref().map(|read| &read.envelope) {
                // A retry of the operation that made the document is answered
                // below as a duplicate.
                Some(current)
                    if request.exchange_mode == CollaborationExchangeMode::Bootstrap
                        && !current.retained_operations.iter().any(|retained| {
                            made_its_document(retained)
                                && retained.operation_id == request.operation_id
                                && retried.recognises(retained, request, &imported_update)
                        }) =>
                {
                    return Err(StoreError::conflict(format!(
                        "Collaborative {} document \"{}\" already exists.",
                        request.document.entity, request.document.resource_id
                    ))
                    .with_data(serde_json::json!({
                        "code": "collaboration_document_exists",
                        "entity": request.document.entity,
                        "resource_id": request.document.resource_id,
                        "exchange_mode": "bootstrap",
                        "draft_retained": true,
                    }))
                    .into())
                }
                Some(current) => current.clone(),
                None if request.exchange_mode == CollaborationExchangeMode::Bootstrap => {
                    if matches!(request.fence, ImportFence::Etag(_)) {
                        return Err(StoreError::invalid_request(
                            "An etag fence requires an existing document.",
                        )
                        .into());
                    }
                    CollaborationReplica::require_untrimmed_update(&imported_update)
                        .map_err(|error| replica_error(&request.document, error))?;
                    let authoring = CollaborationReplica::from_versioned_update_base64(
                        plan,
                        request.schema_version,
                        &request.update_base64,
                    )
                    .map_err(|error| {
                        self.record_replica_failure(&error);
                        replica_error(&request.document, error)
                    })?;
                    let accepted_update = BASE64
                        .decode(
                            authoring
                                .export_update_base64()
                                .map_err(|error| replica_error(&request.document, error))?,
                        )
                        .map_err(|error| StoreError::internal(error.to_string()))?;
                    DurableCollaborationEnvelope {
                        history: None,
                        proposals: Default::default(),
                        proposal_policy: self.policy.proposals,
                        envelope_version: ENVELOPE_VERSION,
                        entity: request.document.entity.clone(),
                        resource_id: request.document.resource_id.clone(),
                        incarnation: new_incarnation(),
                        schema_version: request.schema_version,
                        generation: 0,
                        checkpoint_sequence: 0,
                        compacted_through_sequence: 0,
                        checkpoint_update_base64: BASE64.encode(&accepted_update),
                        checkpoint_sha256: sha256_hex(&accepted_update),
                        checkpoint_bytes: accepted_update.len(),
                        retained_operations: Vec::new(),
                        peers: BTreeMap::new(),
                    }
                }
                None => {
                    return Err(StoreError::not_found(format!(
                        "No collaborative {} document exists for \"{}\".",
                        request.document.entity, request.document.resource_id
                    ))
                    .with_data(serde_json::json!({
                        "code": "collaboration_document_not_found",
                        "entity": request.document.entity,
                        "resource_id": request.document.resource_id,
                        "exchange_mode": "incremental",
                    }))
                    .into())
                }
            };
            if let Some(accepter) = accepter {
                proposals::require_acceptance(&current, &request.operation_id, accepter)?;
            } else if current.proposals.contains_key(&request.operation_id) {
                return Err(
                    operation_id_collision(&request.document, &request.operation_id).into(),
                );
            }
            // A retry is answered as a duplicate with the document as it
            // stands, before anything is judged of it again.
            if let Some(resident) = &read {
                if let Some(retained) = resident
                    .envelope
                    .retained_operations
                    .iter()
                    .find(|operation| operation.operation_id == request.operation_id)
                {
                    if accepter.is_some() {
                        return Err(operation_id_collision(
                            &request.document,
                            &request.operation_id,
                        )
                        .into());
                    }
                    if !retried.recognises(retained, request, &imported_update) {
                        return Err(operation_id_collision(
                            &request.document,
                            &request.operation_id,
                        )
                        .into());
                    }
                    self.counters
                        .duplicate_imports
                        .fetch_add(1, Ordering::Relaxed);
                    let authoring = Self::replica(plan, &request.document, resident)?;
                    let materialized = Self::materialized(plan, &request.document, resident)?;
                    return Ok(self.import_result(
                        request,
                        resident,
                        &authoring,
                        (*materialized).clone(),
                        true,
                    )?);
                }
            }
            let mut authoring = load_authoring_document(plan, &request.document, &current)?;
            // An edit descends from the document's one root, its seed. A
            // history built apart, as a re-seed leaves a client, is answered
            // with a resynchronisation before anything else is judged of it.
            if read.is_some() {
                authoring
                    .require_related_history(&request.update_base64)
                    .map_err(|error| {
                        self.record_replica_failure(&error);
                        replica_error(&request.document, error)
                    })?;
            }
            // A document the import creates holds nothing yet: every peer in
            // the update is new.
            let new_peers = match read {
                None => CollaborationReplica::peers_in_update(&request.update_base64),
                Some(_) => authoring.peers_with_new_operations(&request.update_base64),
            }
            .map_err(|error| replica_error(&request.document, error))?;
            if !new_peers.is_empty() {
                CollaborationReplica::require_untrimmed_update(&imported_update)
                    .map_err(|error| replica_error(&request.document, error))?;
            }
            if accepter.is_some() {
                let branch = &current.proposals[&request.operation_id];
                if new_peers.iter().any(|peer| *peer != branch.peer) {
                    return Err(corrupt_state(
                        &request.document,
                        "proposal holds operations outside its allocated peer",
                    )
                    .into());
                }
            } else {
                self.require_allocated_peers(request, &new_peers)?;
            }
            if read.is_none() {
                require_creatable(&authoring, request, accepter.is_some())?;
            }
            let current_update = current.checkpoint_update(&request.document)?;
            let current_etag = collaboration_etag(&current_update);
            if let ImportFence::Etag(expected_etag) = &request.fence {
                if *expected_etag != current_etag {
                    let current_document = authoring
                        .materialized_document(&current_etag)
                        .map_err(|error| replica_error(&request.document, error))?;
                    let mut data = serde_json::json!({
                        "code": "conflict",
                        "conflict_kind": "collaboration_revision",
                        "entity": request.document.entity,
                        "resource_id": request.document.resource_id,
                        "current": current_document,
                        "current_etag": current_etag,
                        "expected_etag": expected_etag,
                        "draft_retained": true,
                    });
                    // A caller names the document by its plan's identity field.
                    data[plan.id_field] = Value::from(request.document.resource_id.clone());
                    return Err(StoreError::conflict(format!(
                        "{} \"{}\" has advanced since the caller read it.",
                        request.document.entity, request.document.resource_id
                    ))
                    .with_data(data)
                    .into());
                }
            }
            if request.exchange_mode == CollaborationExchangeMode::Incremental {
                authoring
                    .require_frontier_base64(&request.base_frontier_base64)
                    .map_err(|error| {
                        self.record_replica_failure(&error);
                        replica_error(&request.document, error)
                    })?;
            }
            if request.exchange_mode == CollaborationExchangeMode::Incremental {
                let decision = authoring
                    .assess_update(
                        &request.base_frontier_base64,
                        request.schema_version,
                        &request.update_base64,
                        request.actor.kind,
                    )
                    .map_err(|error| {
                        self.record_replica_failure(&error);
                        replica_error(&request.document, error)
                    })?;
                if accepter.is_none() && !decision.requires_proposal.is_empty() {
                    return Err(proposals::fields_require_review(decision.requires_proposal).into());
                }
                let conflicts = decision.conflicts;
                if !conflicts.is_empty() {
                    let current_document = authoring
                        .materialized_document(&current_etag)
                        .map_err(|error| replica_error(&request.document, error))?;
                    // The refused client rebases its edit on what it lacks and sends it again.
                    let missing_update_base64 = authoring
                        .missing_update_base64(
                            Some(&request.base_frontier_base64),
                            &request.update_base64,
                        )
                        .map_err(|error| replica_error(&request.document, error))?;
                    return Err(StoreError::conflict(format!(
                        "The {} edit by {} conflicts with the policy of: {}.",
                        request.document.entity,
                        request.actor.id,
                        conflicts.join(", ")
                    ))
                    .with_data(serde_json::json!({
                        "code": "conflict",
                        "conflict_kind": "collaboration_policy",
                        "entity": request.document.entity,
                        "resource_id": request.document.resource_id,
                        "conflict_paths": conflicts,
                        "current": current_document,
                        "current_etag": current_etag,
                        "base_frontier_base64": request.base_frontier_base64,
                        "accepted_frontier_base64": authoring.accepted_frontier_base64(),
                        "missing_update_base64": missing_update_base64,
                        "draft_retained": true,
                    }))
                    .into());
                }
            }
            let before_import = authoring.accepted_frontier_base64();
            authoring
                .adopt_versioned_update_base64(request.schema_version, &request.update_base64)
                .map_err(|error| {
                    self.record_replica_failure(&error);
                    replica_error(&request.document, error)
                })?;
            #[cfg(test)]
            self.faults
                .fail_if(CollaborationFaultPoint::CandidateImported)?;
            let accepted_update = BASE64
                .decode(
                    authoring
                        .export_update_base64()
                        .map_err(|error| replica_error(&request.document, error))?,
                )
                .map_err(|error| StoreError::internal(error.to_string()))?;
            let etag = collaboration_etag(&accepted_update);
            let materialized = authoring.materialized_document(&etag).map_err(|error| {
                self.counters
                    .materialisation_failures
                    .fetch_add(1, Ordering::Relaxed);
                replica_error(&request.document, error)
            })?;
            #[cfg(test)]
            self.faults.fail_if(CollaborationFaultPoint::Materialised)?;
            let held = read
                .as_deref()
                .map(|resident| Self::materialized(plan, &request.document, resident))
                .transpose()?;
            validate(&CollaborationCandidate {
                document: &materialized,
                accepted: held.as_deref(),
            })
            .map_err(ImportFailure::Invalid)?;
            #[cfg(test)]
            self.faults.fail_if(CollaborationFaultPoint::Validated)?;
            let outcome = self.commit(
                read.as_ref(),
                CollaborationCommit {
                    accepter: accepter.cloned(),
                    document: request.document.clone(),
                    // A document the import creates is the history `current`
                    // was built from.
                    incarnation: read.is_none().then(|| current.incarnation.clone()),
                    schema_version: request.schema_version,
                    operation_id: request.operation_id.clone(),
                    actor: request.actor.clone(),
                    intent: request.intent.clone(),
                    peers: new_peers.clone(),
                    imported_update: imported_update.clone(),
                    has_new_operations: before_import != authoring.accepted_frontier_base64(),
                    accepted_update: accepted_update.clone(),
                    frontier_before: Some(before_import.clone()),
                    frontier_after: Some(authoring.accepted_frontier_base64()),
                    restores: None,
                },
                plan,
                &materialized,
            )?;
            let (accepted, duplicate) = match outcome {
                CollaborationCommitOutcome::Stale => continue,
                CollaborationCommitOutcome::Accepted(accepted) => (accepted, false),
                CollaborationCommitOutcome::Duplicate(accepted) => (accepted, true),
            };
            #[cfg(test)]
            self.faults
                .fail_if(CollaborationFaultPoint::AfterDurableCommit)?;
            if duplicate {
                self.counters
                    .duplicate_imports
                    .fetch_add(1, Ordering::Relaxed);
            }
            // Report the durable checkpoint, including on retries. Exporting the
            // same history again need not reproduce its original snapshot bytes.
            let durable_update = accepted.envelope.checkpoint_update(&request.document)?;
            let (authoring, materialized) = if durable_update == accepted_update {
                (authoring, materialized)
            } else {
                let durable = load_authoring_document(plan, &request.document, &accepted.envelope)?;
                let value = durable
                    .materialized_document(&collaboration_etag(&durable_update))
                    .map_err(|error| replica_error(&request.document, error))?;
                (durable, value)
            };
            let authoring = Arc::new(authoring);
            if let Some(held) = self
                .residency
                .get(&self.storage.source(&request.document))
                .filter(|held| {
                    held.envelope.generation == accepted.envelope.generation
                        && held.envelope.checkpoint_sha256 == accepted.envelope.checkpoint_sha256
                })
            {
                held.offer(authoring.clone(), materialized.clone());
            }
            return Ok(self.import_result(
                request,
                &accepted,
                &authoring,
                materialized,
                duplicate,
            )?);
        }
        Err(self.contended(&request.document).into())
    }

    /// The refusal of a commit to `document` that other writers outpaced at
    /// every attempt the commit policy allows.
    fn contended(&self, document: &CollaborationDocumentId) -> StoreError {
        self.counters
            .commit_contention
            .fetch_add(1, Ordering::Relaxed);
        StoreError::conflict(format!(
            "Collaboration document {}/{} changed repeatedly while committing; the draft was retained.",
            document.entity, document.resource_id
        ))
        .with_data(serde_json::json!({
            "code": "collaboration_commit_contended",
            "entity": document.entity,
            "resource_id": document.resource_id,
            "draft_retained": true,
        }))
    }

    /// Waits by the service's pause before commit `attempt`, within a bound
    /// that doubles from the policy's backoff with each attempt after the
    /// second.
    fn pause_before_attempt(&self, attempt: u32) {
        self.pause.wait(
            self.policy
                .backoff
                .saturating_mul(1 << (attempt - 1).min(16)),
        );
    }

    /// Removes `document`'s envelope, whatever it holds, as `actor` asked,
    /// and returns what it removed: `None` when the store held no envelope
    /// of the document. A deletion of a document the store reads keeps the
    /// document's accepted state for [`revert`](Self::revert) to restore.
    pub fn delete(
        &self,
        actor: &Principal,
        document: &CollaborationDocumentId,
    ) -> StoreResult<Option<CollaborationDeletion>> {
        let _admitted = self.admission.admit()?;
        let deletion = Deletion {
            actor,
            operation_id: None,
            intent: None,
        };
        self.delete_as(document, deletion)
    }

    /// Removes `deletion`'s document as [`delete`](Self::delete) does, and
    /// journals the deletion as the operation it names, with its intent. A
    /// retry of a deletion whose tombstone the store still holds is answered
    /// as a duplicate, with the change the deletion journalled. A deletion
    /// under a blank operation id is refused.
    pub fn delete_document(
        &self,
        deletion: CollaborationDocumentDeletion,
    ) -> StoreResult<Option<CollaborationDeletion>> {
        let _admitted = self.admission.admit()?;
        if deletion.operation_id.trim().is_empty() {
            return Err(StoreError::invalid_request(
                "A deletion requires a stable non-empty operation_id.",
            )
            .with_data(serde_json::json!({ "code": "invalid_collaboration_operation_id" })));
        }
        let document = deletion.document;
        let deletion = Deletion {
            actor: &deletion.actor,
            operation_id: Some(deletion.operation_id),
            intent: deletion.intent,
        };
        self.delete_as(&document, deletion)
    }

    /// Removes `document`'s envelope as `deletion` names. A tombstone the
    /// deletion's operation wrote answers it as a duplicate; any other
    /// tombstone answers it with `None`.
    fn delete_as(
        &self,
        document: &CollaborationDocumentId,
        deletion: Deletion<'_>,
    ) -> StoreResult<Option<CollaborationDeletion>> {
        let source = self.storage.source(document);
        while let Some(stored) = self.storage.read(&source)? {
            if let Ok(Some(head)) = self.deleted_head(&source, &stored.bytes) {
                let retried = deletion.operation_id.is_some()
                    && head.event.data.operation_id == deletion.operation_id;
                return Ok(retried.then(|| CollaborationDeletion {
                    version: None,
                    change: head.event.cursor(),
                    duplicate: true,
                }));
            }
            let deletion = Deletion {
                actor: deletion.actor,
                operation_id: deletion.operation_id.clone(),
                intent: deletion.intent.clone(),
            };
            if let Some(deleted) = self.delete_stored(document, &stored, deletion)? {
                return Ok(Some(deleted));
            }
        }
        Ok(None)
    }

    /// Removes the envelope of `document` read as `stored`, and returns what
    /// it removed: `None` when the stored version has moved since.
    fn delete_stored(
        &self,
        document: &CollaborationDocumentId,
        stored: &StoredEnvelope,
        deletion: Deletion<'_>,
    ) -> StoreResult<Option<CollaborationDeletion>> {
        let (prior, adopted, removed) = self.deletion_predecessor(document, &stored.bytes);
        let (version, removed) = removed.unzip();
        if let Some(prior) = prior {
            let mut terminal = self.terminal(document, &prior, deletion.actor)?;
            terminal.data.operation_id = deletion.operation_id;
            terminal.intent = deletion.intent;
            let mut blocks = Vec::new();
            let node = self.append_node(document, Some(&prior), terminal, &mut blocks)?;
            let journalled: Vec<JournalPosition> = adopted
                .then(|| JournalPosition::of(&prior.event))
                .into_iter()
                .chain([JournalPosition::of(&node.event)])
                .collect();
            let change = node.event.cursor();
            if self.write_tombstone(
                document,
                &stored.version,
                node,
                removed,
                &journalled,
                &blocks,
            )? {
                return Ok(Some(CollaborationDeletion {
                    version,
                    change,
                    duplicate: false,
                }));
            }
        } else if self.remove(document, &stored.version)? {
            let deleted = self.event(ChangeKind::Deleted, document, "", deletion.actor, None);
            self.publish_change(std::slice::from_ref(&deleted));
            return Ok(Some(CollaborationDeletion {
                version,
                change: None,
                duplicate: false,
            }));
        }
        Ok(None)
    }

    /// The journal head that can accept a terminal event, whether the
    /// deletion gives a document that had no journal that head as its
    /// baseline, and the version of the checkpoint being removed with what
    /// the deletion keeps of it. Recovery can read the head and the version
    /// independently.
    fn deletion_predecessor(
        &self,
        document: &CollaborationDocumentId,
        bytes: &[u8],
    ) -> (
        Option<history::HistoryNode>,
        bool,
        Option<(CollaborationVersion, history::Removed)>,
    ) {
        #[derive(Deserialize)]
        struct Journal {
            history: history::HistoryNode,
            #[serde(default)]
            incarnation: Value,
            #[serde(default)]
            generation: Value,
        }

        let (head, adopted, removed) = match decode_envelope(bytes) {
            Ok(mut envelope) => {
                if envelope.entity != document.entity
                    || envelope.resource_id != document.resource_id
                {
                    return (None, false, None);
                }
                let adopted = envelope.history.is_none();
                let removed = validate_checkpoint(document, &envelope).ok().map(|peers| {
                    (
                        CollaborationVersion {
                            incarnation: envelope.incarnation.clone(),
                            peers,
                        },
                        history::Removed::of(&envelope),
                    )
                });
                let head = match envelope.history.take() {
                    Some(node) => Some(node),
                    None if removed.is_some() => self
                        .baseline(document, &envelope)
                        .ok()
                        .map(history::HistoryNode::first),
                    None => {
                        let mut anchor = self.event(
                            ChangeKind::Baseline,
                            document,
                            &envelope.incarnation,
                            &self.system(),
                            Some(envelope.generation),
                        );
                        anchor.data.etag_after = Some(envelope.etag());
                        Some(history::HistoryNode::first(anchor))
                    }
                };
                (
                    head.filter(|node| {
                        self.validate_live_head(
                            document,
                            node,
                            Some((&envelope.incarnation, envelope.generation)),
                        )
                        .is_ok()
                    }),
                    adopted,
                    removed,
                )
            }
            Err(_) => {
                let head = serde_json::from_slice::<Journal>(bytes)
                    .ok()
                    .and_then(|journal| {
                        let accepted = journal
                            .incarnation
                            .as_str()
                            .zip(journal.generation.as_u64());
                        self.validate_live_head(document, &journal.history, accepted)
                            .ok()?;
                        Some(journal.history)
                    });
                (head, false, None)
            }
        };
        // A fully consumed sequence or generation has no position for a deletion.
        (
            head.filter(|node| {
                node.event.generation != Some(u64::MAX) && node.event.data.sequence < u64::MAX
            }),
            adopted,
            removed,
        )
    }

    /// Redacted metadata for the stored documents, in entity and resource
    /// order. `limit` bounds how many are read; `None` reads every one. The
    /// flag reports whether more exist than were read.
    pub fn inspect(
        &self,
        entity: Option<&str>,
        resource_id: Option<&str>,
        limit: Option<usize>,
    ) -> StoreResult<(Vec<CollaborationDocumentInspection>, bool)> {
        let entities = entity
            .map(|value| vec![value.to_string()])
            .unwrap_or_else(|| {
                self.plans
                    .iter()
                    .map(|spec| spec.name.to_string())
                    .collect()
            });
        let sort = |inspections: &mut Vec<CollaborationDocumentInspection>| {
            inspections.sort_by(|left, right| {
                (&left.entity, &left.resource_id).cmp(&(&right.entity, &right.resource_id))
            });
        };
        if let Some(resource_id) = resource_id {
            let mut inspections = Vec::new();
            for entity_name in entities {
                let source = self
                    .storage
                    .source(&CollaborationDocumentId::new(&entity_name, resource_id));
                if let Some(stored) = self.storage.read(&source)? {
                    inspections.extend(self.inspect_stored(
                        &entity_name,
                        Some(resource_id),
                        &source,
                        &stored.bytes,
                    ));
                }
            }
            sort(&mut inspections);
            return Ok((inspections, false));
        }

        let mut sources = Vec::new();
        for entity_name in entities {
            for source in self.storage.sources(&entity_name)? {
                sources.push((entity_name.clone(), source));
            }
        }
        sources.sort();
        let limit = limit.unwrap_or(sources.len());
        let mut truncated = false;
        let mut inspections = Vec::new();
        for (entity_name, source) in sources {
            if let Some(stored) = self.storage.read(&source)? {
                let Some(inspection) =
                    self.inspect_stored(&entity_name, None, &source, &stored.bytes)
                else {
                    continue;
                };
                if inspections.len() == limit {
                    truncated = true;
                    break;
                }
                inspections.push(inspection);
            }
        }
        sort(&mut inspections);
        Ok((inspections, truncated))
    }

    /// The inspection of the bytes kept at `source`, or `None` when they
    /// are the tombstone of a deleted document whose journal is whole.
    fn inspect_stored(
        &self,
        entity: &str,
        requested_resource_id: Option<&str>,
        source: &str,
        bytes: &[u8],
    ) -> Option<CollaborationDocumentInspection> {
        let unread = |resource_id: Option<&str>, failure_code: &str| {
            let resource_id = resource_id
                .map(str::to_string)
                .unwrap_or_else(|| soundness::unnamed(source));
            let mut inspection = uninspected(entity, resource_id, failure_code);
            inspection.checkpoint_bytes = bytes.len();
            Some(inspection)
        };
        if let Ok(Some(head)) = self.deleted_head(source, bytes) {
            let data = &head.event.data;
            let document = CollaborationDocumentId::new(&data.entity, &data.resource_id);
            let fault = self.journals().journal_fault(&document, &head)?;
            return unread(Some(&document.resource_id), fault.inspection_code());
        }
        let envelope = match decode_envelope(bytes) {
            Ok(envelope) => envelope,
            Err(fault) => return unread(requested_resource_id, fault.inspection_code()),
        };
        let document =
            CollaborationDocumentId::new(envelope.entity.clone(), envelope.resource_id.clone());
        let failure_code = self
            .journals()
            .envelope_fault(&document, &envelope)
            .map(|fault| fault.inspection_code());
        Some(inspection_from_envelope(
            self.plans,
            envelope,
            failure_code.is_none(),
            failure_code.map(str::to_string),
        ))
    }

    /// The inspection of `document`'s stored bytes. A document the storage
    /// holds no envelope of, a deleted document included, is inspected as
    /// unreadable.
    pub fn verify(&self, document: &CollaborationDocumentId) -> CollaborationDocumentInspection {
        let source = self.storage.source(document);
        let inspected = match self.storage.read(&source) {
            Ok(Some(stored)) => self.inspect_stored(
                &document.entity,
                Some(&document.resource_id),
                &source,
                &stored.bytes,
            ),
            Ok(None) | Err(_) => None,
        };
        inspected.unwrap_or_else(|| {
            uninspected(
                &document.entity,
                document.resource_id.clone(),
                "collaboration_state_unreadable",
            )
        })
    }

    pub fn counters(&self) -> CollaborationRuntimeCountersSnapshot {
        self.counters.snapshot()
    }

    /// `document`'s stored bytes, which need not be a readable envelope.
    fn stored(&self, document: &CollaborationDocumentId) -> StoreResult<StoredEnvelope> {
        let source = self.storage.source(document);
        let stored = self
            .storage
            .read(&source)?
            .ok_or_else(|| missing_state(document))?;
        if self.has_valid_tombstone(&source, &stored.bytes) {
            return Err(missing_state(document));
        }
        Ok(stored)
    }

    pub fn export_for_recovery(
        &self,
        actor: &Principal,
        document: &CollaborationDocumentId,
    ) -> StoreResult<Vec<u8>> {
        let _admitted = self.admission.admit()?;
        self.audit_recovery_request(
            actor,
            CollaborationRecoveryAction::Export,
            document,
            None,
            false,
        )?;
        Ok(self.stored(document)?.bytes)
    }

    pub fn quarantine(
        &self,
        actor: &Principal,
        document: &CollaborationDocumentId,
        reason: &str,
    ) -> StoreResult<String> {
        let _admitted = self.admission.admit()?;
        self.audit_recovery_request(
            actor,
            CollaborationRecoveryAction::Quarantine,
            document,
            Some(reason),
            false,
        )?;
        let stored = self.stored(document)?;
        self.storage
            .preserve(document, &evidence_label(reason), &stored.bytes)
    }

    /// Keeps the stored envelope as evidence, then drops its retained
    /// operations so the document reads from its checkpoint alone.
    pub fn repair(
        &self,
        actor: &Principal,
        document: &CollaborationDocumentId,
        reason: &str,
    ) -> StoreResult<String> {
        let _admitted = self.admission.admit()?;
        self.audit_recovery_request(
            actor,
            CollaborationRecoveryAction::Repair,
            document,
            Some(reason),
            false,
        )?;
        let stored = self.stored(document)?;
        let mut envelope = parse_envelope(
            Some(document),
            &self.storage.source(document),
            &stored.bytes,
        )
        .map_err(|_| {
            corrupt_state(
                document,
                "the envelope JSON cannot be repaired automatically",
            )
        })?;
        let checkpoint = envelope.checkpoint_update(document)?;
        CollaborationReplica::require_untrimmed_update(&checkpoint)
            .map_err(|error| corrupt_state(document, error.to_string()))?;
        let evidence = self
            .storage
            .preserve(document, &evidence_label(reason), &stored.bytes)?;
        let prior = self.prior_head(document, &envelope)?;
        let mut journalled: Vec<JournalPosition> = envelope
            .history
            .is_none()
            .then(|| JournalPosition::of(&prior.event))
            .into_iter()
            .collect();
        let etag_before = envelope.etag();
        let frontier_before = self.accepted_frontier(&envelope);
        envelope.retained_operations.clear();
        envelope.compacted_through_sequence = envelope.checkpoint_sequence;
        envelope.generation = envelope
            .generation
            .checked_add(1)
            .ok_or_else(|| corrupt_state(document, "document generation exhausted"))?;
        let mut event = self.event(
            ChangeKind::Committed,
            document,
            &envelope.incarnation,
            actor,
            Some(envelope.generation),
        );
        event.data.etag_before = Some(etag_before);
        event.data.etag_after = Some(envelope.etag());
        event.data.frontier_before = frontier_before.clone();
        event.data.frontier_after = frontier_before;
        let mut blocks = Vec::new();
        let head = self.append_node(document, Some(&prior), event, &mut blocks)?;
        journalled.push(JournalPosition::of(&head.event));
        envelope.history = Some(head.clone());
        if self
            .swap(
                document,
                Some(&stored.version),
                &envelope,
                &journalled,
                &blocks,
            )?
            .is_none()
        {
            return Err(StoreError::conflict(format!(
                "Collaboration document {}/{} changed while it was being repaired.",
                document.entity, document.resource_id
            ))
            .with_data(serde_json::json!({
                "code": "collaboration_repair_contended",
                "entity": document.entity,
                "resource_id": document.resource_id,
            })));
        }
        self.publish_change(std::slice::from_ref(&head.event));
        Ok(evidence)
    }

    /// Re-reads every stored document and fingerprints the redacted catalogue.
    pub fn reindex(&self, actor: &Principal) -> StoreResult<(usize, String)> {
        let _admitted = self.admission.admit()?;
        self.audit_recovery_request(
            actor,
            CollaborationRecoveryAction::Reindex,
            &CollaborationDocumentId::new("*", "*"),
            None,
            false,
        )?;
        let (documents, _) = self.inspect(None, None, None)?;
        let bytes = serde_json::to_vec(&documents)
            .map_err(|error| StoreError::internal(error.to_string()))?;
        Ok((documents.len(), sha256_hex(&bytes)))
    }

    /// The kept audit records `query` selects, oldest first.
    pub fn audit(
        &self,
        query: &CollaborationAuditQuery,
    ) -> StoreResult<Vec<CollaborationAuditRecord>> {
        self.storage.audit(query)
    }

    /// Discards every audit record from before `cutoff`, as the application's
    /// retention decides, and returns how many it discarded.
    pub fn discard_audit_before(&self, cutoff: SystemTime) -> StoreResult<usize> {
        let _admitted = self.admission.admit()?;
        self.storage.discard_audit_before(unix_ms(cutoff)?)
    }

    pub fn reset(&self, actor: &Principal, document: &CollaborationDocumentId) -> StoreResult<()> {
        let _admitted = self.admission.admit()?;
        self.audit_recovery_request(
            actor,
            CollaborationRecoveryAction::Reset,
            document,
            None,
            true,
        )?;
        self.delete(actor, document)?;
        Ok(())
    }

    fn audit_recovery_request(
        &self,
        actor: &Principal,
        action: CollaborationRecoveryAction,
        document: &CollaborationDocumentId,
        reason: Option<&str>,
        destructive: bool,
    ) -> StoreResult<()> {
        self.audit_request(
            actor,
            document,
            CollaborationAuditEvent::Recovery {
                action,
                reason_sha256: reason.map(|value| sha256_hex(value.as_bytes())),
                destructive,
            },
        )
    }

    fn audit_request(
        &self,
        actor: &Principal,
        document: &CollaborationDocumentId,
        event: CollaborationAuditEvent,
    ) -> StoreResult<()> {
        let _admitted = self.admission.admit()?;
        self.storage.append_audit(&CollaborationAuditRecord {
            timestamp_unix_ms: unix_ms(self.clock.now())?,
            actor: actor.clone(),
            entity: document.entity.clone(),
            resource_id: document.resource_id.clone(),
            event,
        })
    }

    fn record_replica_failure(&self, error: &CollaborationReplicaError) {
        match error {
            CollaborationReplicaError::MissingDependency => {
                self.counters
                    .dependency_blocks
                    .fetch_add(1, Ordering::Relaxed);
            }
            CollaborationReplicaError::UnknownFrontier
            | CollaborationReplicaError::UnrelatedHistory => {
                self.counters
                    .resync_requirements
                    .fetch_add(1, Ordering::Relaxed);
            }
            _ => {}
        }
    }

    pub fn bootstrap<E: From<StoreError>>(
        &self,
        plan: &'static GeneratedCollaborationEntitySpec,
        document: &CollaborationDocumentId,
        seed: &Value,
        validate: impl Fn(&CollaborationCandidate<'_>) -> Result<(), E>,
    ) -> Result<CollaborationDocumentSummary, E> {
        let _admitted = self.admission.admit()?;
        if let Some(current) = self.read_envelope(document)? {
            return Ok(CollaborationDocumentSummary::of(&current));
        }
        let authoring = CollaborationReplica::from_document(plan, seed, self.system_peer(document))
            .map_err(|error| replica_error(document, error))?;
        let accepted_update = BASE64
            .decode(
                authoring
                    .export_update_base64()
                    .map_err(|error| replica_error(document, error))?,
            )
            .map_err(|error| StoreError::internal(error.to_string()))?;
        let etag = collaboration_etag(&accepted_update);
        let materialized = authoring
            .materialized_document(&etag)
            .map_err(|error| replica_error(document, error))?;
        validate(&CollaborationCandidate {
            document: &materialized,
            accepted: None,
        })?;
        let seeded = self.seed(plan, document, None, accepted_update, &materialized)?;
        Ok(CollaborationDocumentSummary::of(&seeded))
    }

    /// Creates `document` holding the history `update_base64` is, made by
    /// the service itself, and returns what the document is either way.
    /// `incarnation` names the history when it was read from another store
    /// that holds it; `None` gives the document a new one.
    pub fn bootstrap_update<E: From<StoreError>>(
        &self,
        plan: &'static GeneratedCollaborationEntitySpec,
        document: &CollaborationDocumentId,
        schema_version: u32,
        update_base64: &str,
        incarnation: Option<&str>,
        validate: impl Fn(&CollaborationCandidate<'_>) -> Result<(), E>,
    ) -> Result<CollaborationDocumentSummary, E> {
        let _admitted = self.admission.admit()?;
        if let Some(current) = self.read_envelope(document)? {
            return Ok(CollaborationDocumentSummary::of(&current));
        }
        if incarnation.is_some_and(|incarnation| incarnation.trim().is_empty()) {
            return Err(StoreError::invalid_request(
                "A collaboration incarnation must not be empty.",
            )
            .with_data(serde_json::json!({
                "code": "invalid_collaboration_incarnation",
                "entity": document.entity,
                "resource_id": document.resource_id,
            }))
            .into());
        }
        let authoring =
            CollaborationReplica::from_versioned_update_base64(plan, schema_version, update_base64)
                .map_err(|error| replica_error(document, error))?;
        let accepted_update = BASE64
            .decode(update_base64)
            .map_err(|error| StoreError::invalid_request(error.to_string()))?;
        CollaborationReplica::require_untrimmed_update(&accepted_update)
            .map_err(|error| replica_error(document, error))?;
        let etag = collaboration_etag(&accepted_update);
        let materialized = authoring
            .materialized_document(&etag)
            .map_err(|error| replica_error(document, error))?;
        validate(&CollaborationCandidate {
            document: &materialized,
            accepted: None,
        })?;
        let seeded = self.seed(
            plan,
            document,
            incarnation.map(str::to_owned),
            accepted_update,
            &materialized,
        )?;
        Ok(CollaborationDocumentSummary::of(&seeded))
    }

    pub fn migrate<E: From<StoreError>>(
        &self,
        plan: &'static GeneratedCollaborationEntitySpec,
        document: &CollaborationDocumentId,
        from_schema_version: u32,
        migrated_update_base64: &str,
        validate: impl Fn(&CollaborationCandidate<'_>) -> Result<(), E>,
    ) -> Result<CollaborationDocumentSummary, E> {
        let _admitted = self.admission.admit()?;
        let migrated = CollaborationReplica::from_versioned_update_base64(
            plan,
            plan.schema_version,
            migrated_update_base64,
        )
        .map_err(|error| replica_error(document, error))?;
        let accepted_update = BASE64
            .decode(migrated_update_base64)
            .map_err(|error| StoreError::internal(error.to_string()))?;
        CollaborationReplica::require_untrimmed_update(&accepted_update)
            .map_err(|error| replica_error(document, error))?;
        let materialized = migrated
            .materialized_document(&collaboration_etag(&accepted_update))
            .map_err(|error| replica_error(document, error))?;
        validate(&CollaborationCandidate {
            document: &materialized,
            accepted: None,
        })?;

        loop {
            let read = self
                .read_envelope(document)?
                .ok_or_else(|| missing_state(document))?;
            let current = &read.envelope;
            if current.schema_version == plan.schema_version {
                return Ok(CollaborationDocumentSummary::of(&read));
            }
            if current.schema_version != from_schema_version {
                return Err(StoreError::invalid_request(format!(
                    "Collaboration state for {}/{} uses schema version {}; migration expects {}.",
                    document.entity,
                    document.resource_id,
                    current.schema_version,
                    from_schema_version
                ))
                .with_data(serde_json::json!({
                    "code": "collaboration_migration_required",
                    "entity": document.entity,
                    "resource_id": document.resource_id,
                    "actual": current.schema_version,
                    "expected": plan.schema_version,
                }))
                .into());
            }
            let operation_id = format!(
                "migration:{}-to-{}:{}",
                from_schema_version,
                plan.schema_version,
                sha256_hex(&accepted_update)
            );
            // The rewrite keeps each operation it carries over under the
            // principal it was bound to, and is the author of the rest.
            let peers = CollaborationReplica::peers_in_update(migrated_update_base64)
                .map_err(|error| replica_error(document, error))?
                .into_iter()
                .filter(|peer| !current.peers.contains_key(peer))
                .collect();
            match self.commit(
                Some(&read),
                CollaborationCommit {
                    accepter: None,
                    document: document.clone(),
                    // The rewrite is a new history.
                    incarnation: Some(new_incarnation()),
                    schema_version: plan.schema_version,
                    operation_id,
                    actor: self.system(),
                    intent: None,
                    peers,
                    imported_update: accepted_update.clone(),
                    has_new_operations: true,
                    accepted_update: accepted_update.clone(),
                    frontier_before: None,
                    frontier_after: Some(migrated.accepted_frontier_base64()),
                    restores: None,
                },
                plan,
                &materialized,
            )? {
                CollaborationCommitOutcome::Accepted(migrated)
                | CollaborationCommitOutcome::Duplicate(migrated) => {
                    return Ok(CollaborationDocumentSummary::of(&migrated))
                }
                CollaborationCommitOutcome::Stale => continue,
            }
        }
    }

    /// Stores `accepted_update` as the first checkpoint of a document that
    /// has none, made by the service itself, and returns the document as the
    /// service holds it either way. `incarnation` names the history the
    /// update is; `None` mints one.
    fn seed(
        &self,
        plan: &'static GeneratedCollaborationEntitySpec,
        document: &CollaborationDocumentId,
        incarnation: Option<String>,
        accepted_update: Vec<u8>,
        materialized: &Value,
    ) -> StoreResult<Arc<Resident>> {
        let operation_id = format!("seed:{}", sha256_hex(&accepted_update));
        let peers = CollaborationReplica::peers_in_update(&BASE64.encode(&accepted_update))
            .map_err(|error| replica_error(document, error))?;
        loop {
            if let Some(current) = self.read_envelope(document)? {
                return Ok(current);
            }
            match self.commit(
                None,
                CollaborationCommit {
                    accepter: None,
                    document: document.clone(),
                    incarnation: incarnation.clone(),
                    schema_version: plan.schema_version,
                    operation_id: operation_id.clone(),
                    actor: self.system(),
                    intent: None,
                    peers: peers.clone(),
                    imported_update: accepted_update.clone(),
                    has_new_operations: true,
                    accepted_update: accepted_update.clone(),
                    frontier_before: None,
                    frontier_after: None,
                    restores: None,
                },
                plan,
                materialized,
            )? {
                CollaborationCommitOutcome::Accepted(seeded)
                | CollaborationCommitOutcome::Duplicate(seeded) => return Ok(seeded),
                CollaborationCommitOutcome::Stale => continue,
            }
        }
    }
}

fn unix_ms(time: SystemTime) -> StoreResult<u128> {
    Ok(time
        .duration_since(UNIX_EPOCH)
        .map_err(|error| StoreError::internal(error.to_string()))?
        .as_millis())
}

fn missing_state(document: &CollaborationDocumentId) -> StoreError {
    StoreError::not_found(format!(
        "No collaboration state exists for {}/{}.",
        document.entity, document.resource_id
    ))
}

/// Names recovery evidence by its reason without recording the reason.
fn evidence_label(reason: &str) -> String {
    sha256_hex(reason.as_bytes())[..12].to_string()
}

fn load_authoring_document(
    plan: &'static GeneratedCollaborationEntitySpec,
    document: &CollaborationDocumentId,
    envelope: &DurableCollaborationEnvelope,
) -> StoreResult<CollaborationReplica> {
    if envelope.schema_version != plan.schema_version {
        return Err(StoreError::invalid_request(format!(
            "Collaboration state for {}/{} uses schema version {}; expected {}.",
            document.entity, document.resource_id, envelope.schema_version, plan.schema_version
        ))
        .with_data(serde_json::json!({
            "code": "collaboration_migration_required",
            "entity": document.entity,
            "resource_id": document.resource_id,
            "actual": envelope.schema_version,
            "expected": plan.schema_version,
        })));
    }
    let update_base64 = BASE64.encode(envelope.checkpoint_update(document)?);
    CollaborationReplica::from_versioned_update_base64(
        plan,
        envelope.schema_version,
        &update_base64,
    )
    .map_err(|error| replica_error(document, error))
}

/// The update of the operation `operation_id` that `resident` retains. An
/// edit whose operation is retained is not prepared again: its import is
/// recognised as a retry and answered as a duplicate.
fn retained_update(resident: &Resident, operation_id: &str) -> Option<String> {
    resident
        .envelope
        .retained_operations
        .iter()
        .find(|operation| operation.operation_id == operation_id)
        .map(|operation| operation.update_base64.clone())
}

/// The update of the operation `operation_id` that `resident` retains as the
/// operation that made its document.
fn retained_creation(resident: &Resident, operation_id: &str) -> Option<String> {
    resident
        .envelope
        .retained_operations
        .iter()
        .find(|operation| made_its_document(operation) && operation.operation_id == operation_id)
        .map(|operation| operation.update_base64.clone())
}

/// Whether `operation` made its document: the import, creation or seed
/// committed as the first of the document's history. A later operation of
/// the same history is an edit.
fn made_its_document(operation: &CollaborationOperation) -> bool {
    operation.sequence == 1
}

/// The refusal of an operation id an operation the import is not a retry of
/// already holds.
fn operation_id_collision(document: &CollaborationDocumentId, operation_id: &str) -> StoreError {
    StoreError::invalid_request(format!(
        "Collaboration operation id {operation_id:?} was reused for another operation."
    ))
    .with_data(serde_json::json!({
        "code": "collaboration_operation_id_collision",
        "entity": document.entity,
        "resource_id": document.resource_id,
        "operation_id": operation_id,
    }))
}

/// Refuses the document `authoring` holds as one `request`'s actor creates,
/// where a field's policy refuses it. `reviewed` says the creation accepts a
/// proposal.
fn require_creatable(
    authoring: &CollaborationReplica,
    request: &CollaborationImportRequest,
    reviewed: bool,
) -> StoreResult<()> {
    let decision = authoring
        .assess_creation(request.actor.kind)
        .map_err(|error| replica_error(&request.document, error))?;
    if !reviewed && !decision.requires_proposal.is_empty() {
        return Err(proposals::fields_require_review(decision.requires_proposal));
    }
    let conflicts = decision.conflicts;
    if conflicts.is_empty() {
        return Ok(());
    }
    Err(StoreError::conflict(format!(
        "The {} created by {} conflicts with the policy of: {}.",
        request.document.entity,
        request.actor.id,
        conflicts.join(", ")
    ))
    .with_data(serde_json::json!({
        "code": "conflict",
        "conflict_kind": "collaboration_policy",
        "entity": request.document.entity,
        "resource_id": request.document.resource_id,
        "conflict_paths": conflicts,
        "draft_retained": true,
    })))
}

impl CollaborationService {
    /// What an import of `request` reports once `accepted` holds its
    /// operation: `authoring` and `materialized` are `accepted`'s replica and
    /// document.
    fn import_result(
        &self,
        request: &CollaborationImportRequest,
        accepted: &Resident,
        authoring: &CollaborationReplica,
        materialized: Value,
        duplicate: bool,
    ) -> StoreResult<CollaborationImportResult> {
        let change = if duplicate {
            self.change_of_operation(&request.document, &accepted.envelope, &request.operation_id)?
        } else {
            let head = accepted.envelope.history.as_ref();
            head.and_then(|node| node.event.cursor())
        };
        let accepted_update = accepted.envelope.checkpoint_update(&request.document)?;
        let missing_update_base64 = authoring
            .missing_update_base64(
                (request.exchange_mode == CollaborationExchangeMode::Incremental)
                    .then_some(request.base_frontier_base64.as_str()),
                &request.update_base64,
            )
            .map_err(|error| replica_error(&request.document, error))?;
        let debug = authoring.debug();
        Ok(CollaborationImportResult {
            operation_id: request.operation_id.clone(),
            duplicate,
            schema_version: accepted.envelope.schema_version,
            version: accepted.accepted.clone(),
            accepted_frontier_base64: authoring.accepted_frontier_base64(),
            missing_update_base64,
            etag: collaboration_etag(&accepted_update),
            materialized,
            generation: accepted.envelope.generation,
            change,
            peer_id: debug.peer_id,
            oplog_version: debug.oplog_version,
            state_frontiers: debug.state_frontiers,
            update_bytes: accepted_update.len(),
        })
    }
}

/// The refusal of a read or edit of `document`, which is not stored.
fn not_stored(document: &CollaborationDocumentId) -> StoreError {
    StoreError::not_found(format!(
        "No collaborative {} document exists for \"{}\".",
        document.entity, document.resource_id
    ))
    .with_data(serde_json::json!({
        "code": "collaboration_document_not_found",
        "entity": document.entity,
        "resource_id": document.resource_id,
    }))
}

fn collaboration_etag(accepted_update: &[u8]) -> String {
    checkpoint_etag(&sha256_hex(accepted_update))
}

fn checkpoint_etag(checkpoint_sha256: &str) -> String {
    format!("loro:{checkpoint_sha256}")
}

/// The refusal of an import of `document` written in the schema version
/// `actual`, which is not the `expected` one its plan declares.
fn unsupported_schema_version(
    document: &CollaborationDocumentId,
    actual: i64,
    expected: u32,
) -> StoreError {
    StoreError::invalid_request(format!(
        "Unsupported {} collaboration schema version {actual}; expected {expected}.",
        document.entity
    ))
    .with_data(serde_json::json!({
        "code": "unsupported_collaboration_schema_version",
        "entity": document.entity,
        "resource_id": document.resource_id,
        "actual": actual,
        "expected": expected,
    }))
}

fn replica_error(
    document: &CollaborationDocumentId,
    error: CollaborationReplicaError,
) -> StoreError {
    let resync = |message: String| {
        StoreError::conflict(message).with_data(serde_json::json!({
            "code": "conflict",
            "conflict_kind": "collaboration_resync_required",
            "entity": document.entity,
            "resource_id": document.resource_id,
            "draft_retained": true,
        }))
    };
    match error {
        CollaborationReplicaError::UnrelatedHistory => resync(format!(
            "The collaboration update for {}/{} holds a history built apart from the document's; resynchronise without discarding the retained draft.",
            document.entity, document.resource_id
        )),
        CollaborationReplicaError::UnknownFrontier => resync(format!(
            "The collaboration frontier for {}/{} is no longer available; resynchronise without discarding the retained draft.",
            document.entity, document.resource_id
        )),
        CollaborationReplicaError::MissingDependency => StoreError::conflict(format!(
            "The collaboration update for {}/{} has operations whose causal dependencies are missing; the draft was retained.",
            document.entity, document.resource_id
        ))
        .with_data(serde_json::json!({
            "code": "collaboration_dependency_blocked",
            "entity": document.entity,
            "resource_id": document.resource_id,
            "draft_retained": true,
        })),
        error @ CollaborationReplicaError::TextCaptureMismatch => {
            StoreError::invalid_request(error.to_string()).with_data(serde_json::json!({
                "code": "collaboration_text_mismatch",
                "entity": document.entity,
                "resource_id": document.resource_id,
            }))
        }
        error @ CollaborationReplicaError::InvalidOffset { .. } => {
            StoreError::invalid_request(error.to_string()).with_data(serde_json::json!({
                "code": "invalid_text_offset",
                "entity": document.entity,
                "resource_id": document.resource_id,
            }))
        }
        error @ CollaborationReplicaError::InvalidAnchor(_) => {
            StoreError::invalid_request(error.to_string()).with_data(serde_json::json!({
                "code": "invalid_text_anchor",
                "entity": document.entity,
                "resource_id": document.resource_id,
            }))
        }
        error @ CollaborationReplicaError::InvalidVersion { .. } => {
            StoreError::invalid_request(error.to_string()).with_data(serde_json::json!({
                "code": "invalid_collaboration_version",
                "entity": document.entity,
                "resource_id": document.resource_id,
            }))
        }
        error => StoreError::invalid_request(error.to_string()).with_data(serde_json::json!({
            "code": "invalid_collaboration_update",
            "entity": document.entity,
            "resource_id": document.resource_id,
        })),
    }
}

/// The inspection of a document whose stored bytes give no envelope to
/// inspect, with why.
fn uninspected(
    entity: &str,
    resource_id: String,
    failure_code: &str,
) -> CollaborationDocumentInspection {
    CollaborationDocumentInspection {
        entity: entity.to_string(),
        resource_id,
        schema_version: 0,
        generation: 0,
        checkpoint_sequence: 0,
        compacted_through_sequence: 0,
        retained_operation_count: 0,
        checkpoint_bytes: 0,
        retained_operation_bytes: 0,
        migration_required: false,
        valid: false,
        failure_code: Some(failure_code.to_string()),
    }
}

fn inspection_from_envelope(
    plans: &[GeneratedCollaborationEntitySpec],
    envelope: DurableCollaborationEnvelope,
    valid: bool,
    failure_code: Option<String>,
) -> CollaborationDocumentInspection {
    let expected_schema_version = plans
        .iter()
        .find(|plan| plan.name == envelope.entity)
        .map(|plan| plan.schema_version);
    CollaborationDocumentInspection {
        entity: envelope.entity,
        resource_id: envelope.resource_id,
        schema_version: envelope.schema_version,
        generation: envelope.generation,
        checkpoint_sequence: envelope.checkpoint_sequence,
        compacted_through_sequence: envelope.compacted_through_sequence,
        retained_operation_count: envelope.retained_operations.len(),
        checkpoint_bytes: envelope.checkpoint_bytes,
        retained_operation_bytes: envelope
            .retained_operations
            .iter()
            .map(|operation| operation.update_bytes)
            .sum(),
        migration_required: expected_schema_version
            .is_some_and(|expected| expected != envelope.schema_version),
        valid,
        failure_code,
    }
}

/// The format version an envelope's bytes declare, read before the rest.
#[derive(Deserialize)]
struct DeclaredEnvelopeVersion {
    envelope_version: u32,
}

/// Why stored bytes are not an envelope this store reads.
enum EnvelopeFault {
    InvalidJson(serde_json::Error),
    /// Valid JSON declaring a format other than [`ENVELOPE_VERSION`].
    UnsupportedFormat(u32),
}

impl EnvelopeFault {
    /// The failure code an inspection reports for the fault.
    fn inspection_code(&self) -> &'static str {
        match self {
            EnvelopeFault::InvalidJson(_) => "invalid_envelope_json",
            EnvelopeFault::UnsupportedFormat(_) => "collaboration_state_corrupt",
        }
    }

    fn describe(&self, source: &str) -> String {
        match self {
            EnvelopeFault::InvalidJson(error) => {
                format!("envelope {source} is invalid JSON: {error}")
            }
            EnvelopeFault::UnsupportedFormat(declared) => {
                format!("envelope {source} is in unsupported format {declared}")
            }
        }
    }
}

/// `bytes` as an envelope in format [`ENVELOPE_VERSION`].
fn decode_envelope(bytes: &[u8]) -> Result<DurableCollaborationEnvelope, EnvelopeFault> {
    let declared = serde_json::from_slice::<DeclaredEnvelopeVersion>(bytes)
        .map_err(EnvelopeFault::InvalidJson)?
        .envelope_version;
    if declared != ENVELOPE_VERSION {
        return Err(EnvelopeFault::UnsupportedFormat(declared));
    }
    serde_json::from_slice(bytes).map_err(EnvelopeFault::InvalidJson)
}

/// The bytes `envelope` is stored as.
fn encode_envelope(envelope: &DurableCollaborationEnvelope) -> StoreResult<Vec<u8>> {
    serde_json::to_vec_pretty(envelope).map_err(|error| StoreError::internal(error.to_string()))
}

/// `bytes` as the envelope kept at `source`, which `document` names when it
/// is known. An envelope in any format but [`ENVELOPE_VERSION`] is corrupt.
fn parse_envelope(
    document: Option<&CollaborationDocumentId>,
    source: &str,
    bytes: &[u8],
) -> StoreResult<DurableCollaborationEnvelope> {
    decode_envelope(bytes).map_err(|fault| {
        let message = fault.describe(source);
        match document {
            Some(document) => corrupt_state(document, message),
            None => StoreError::internal(format!("Collaboration {message}")),
        }
    })
}

/// Checks `envelope` is `document`'s and whole, and returns, for each peer
/// its checkpoint holds operations of, the counter after its last one.
fn validate_checkpoint(
    document: &CollaborationDocumentId,
    envelope: &DurableCollaborationEnvelope,
) -> StoreResult<BTreeMap<u64, u64>> {
    if envelope.entity != document.entity || envelope.resource_id != document.resource_id {
        return Err(corrupt_state(
            document,
            format!(
                "envelope identifies {}/{}, expected {}/{}",
                envelope.entity, envelope.resource_id, document.entity, document.resource_id
            ),
        ));
    }
    if envelope.schema_version == 0 {
        return Err(corrupt_state(
            document,
            "collaboration schema version must be explicit",
        ));
    }
    if envelope.incarnation.trim().is_empty() {
        return Err(corrupt_state(document, "the envelope names no incarnation"));
    }
    let checkpoint = envelope.checkpoint_update(document)?;
    CollaborationReplica::require_untrimmed_update(&checkpoint)
        .map_err(|error| corrupt_state(document, error.to_string()))?;
    let accepted = CollaborationReplica::version_of_update(&envelope.checkpoint_update_base64)
        .map_err(|error| corrupt_state(document, error.to_string()))?;
    let unbound: Vec<String> = accepted
        .keys()
        .filter(|peer| !envelope.peers.contains_key(peer))
        .map(|peer| peer.to_string())
        .collect();
    if !unbound.is_empty() {
        return Err(corrupt_state(
            document,
            format!(
                "the operations of peers {} are bound to no principal",
                unbound.join(", ")
            ),
        ));
    }
    for (id, proposal) in &envelope.proposals {
        proposal.verify(id, document)?;
    }
    let mut previous_sequence = envelope.compacted_through_sequence;
    for operation in &envelope.retained_operations {
        if operation.sequence <= previous_sequence {
            return Err(corrupt_state(
                document,
                "retained operation sequences are not strictly increasing",
            ));
        }
        if operation.schema_version != envelope.schema_version {
            return Err(corrupt_state(
                document,
                format!(
                    "operation {} uses schema version {}, envelope uses {}",
                    operation.operation_id, operation.schema_version, envelope.schema_version
                ),
            ));
        }
        let _ = operation.decode(document)?;
        previous_sequence = operation.sequence;
    }
    if previous_sequence != envelope.checkpoint_sequence {
        return Err(corrupt_state(
            document,
            "retained operation window does not end at the checkpoint sequence",
        ));
    }
    Ok(accepted)
}

/// The failure of a read that needs a journal block `document`'s storage
/// does not hold.
pub fn missing_block(document: &CollaborationDocumentId) -> StoreError {
    corrupt_state(document, "missing history block")
}

fn corrupt_state(document: &CollaborationDocumentId, message: impl Into<String>) -> StoreError {
    StoreError::internal(format!(
        "Collaboration state for {}/{} is corrupt: {}. Use collaboration recovery tooling to inspect or quarantine it; authoritative state was not replaced with an empty document.",
        document.entity,
        document.resource_id,
        message.into()
    ))
    .with_data(serde_json::json!({
        "code": "collaboration_state_corrupt",
        "entity": document.entity,
        "resource_id": document.resource_id,
        "recovery_required": true,
    }))
}

pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut output = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut output, "{byte:02x}");
    }
    output
}

/// The stored envelope format, for Clerkenwell's own tests.
#[cfg(feature = "testing")]
pub mod testing {
    mod memory;

    pub use crate::envelope::{CollaborationOperation, DurableCollaborationEnvelope};
    use crate::{CollaborationDocumentId, CollaborationService, StoreResult};
    pub use memory::MemoryStorage;

    /// `document`'s validated envelope, or `None` when it has none.
    pub fn load(
        service: &CollaborationService,
        document: &CollaborationDocumentId,
    ) -> StoreResult<Option<DurableCollaborationEnvelope>> {
        service.load(document)
    }
}

#[cfg(test)]
mod tests;
