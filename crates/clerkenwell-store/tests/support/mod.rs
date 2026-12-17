//! A small plan the integration tests share.

// Each test binary uses a different part of this module.
#![allow(dead_code)]

use clerkenwell_doc::CollaborationReplica;
use clerkenwell_events::{ActorKind, ChangeCursor, ChangeEvent, Principal};
use clerkenwell_schema::{
    CollaborationExchangeMode, GeneratedCollaborationConflict, GeneratedCollaborationEntitySpec,
    GeneratedCollaborationFieldSpec, GeneratedCollaborationStorageKind,
    GeneratedCollaborationValueCodec,
};
use clerkenwell_store::testing::MemoryStorage;
use clerkenwell_store::{
    CollaborationAttribution, CollaborationAuditQuery, CollaborationAuditRecord,
    CollaborationAuthoringState, CollaborationCandidate, CollaborationDocumentId,
    CollaborationDocumentRead, CollaborationImportRequest, CollaborationService,
    CollaborationStoragePort, CommitPolicy, EnvelopeWrite, ImportFence, LoggedChange, PeerBlock,
    PeerKey, StoreChange, StoreResult, StoredEnvelope,
};
use serde_json::{json, Value};
use std::num::{NonZeroU32, NonZeroUsize};
use std::sync::Mutex;
use std::time::Duration;

/// The key the tests' store sets derive peer blocks from.
pub fn key() -> PeerKey {
    PeerKey::new([7; 32]).expect("a key of 32 bytes")
}

/// The principal the tests write as.
pub fn writer() -> Principal {
    Principal::new("writer", ActorKind::Human)
}

/// The principal the tests recover documents as.
pub fn operator() -> Principal {
    Principal::new("operator", ActorKind::Human)
}

/// A replica of what `state` delivers, writing under the first peer of a
/// block `service` allocates to `actor` for `document`, and that block.
pub fn client(
    service: &CollaborationService,
    document: &CollaborationDocumentId,
    actor: &Principal,
    state: &CollaborationAuthoringState,
) -> (CollaborationReplica, PeerBlock) {
    let replica = CollaborationReplica::from_versioned_update_base64(
        &NOTE_PLAN,
        state.schema_version,
        &state.update_base64,
    )
    .expect("client replica");
    let block = service.allocate_peers(actor, document);
    replica.set_peer(block.base).expect("allocated peer");
    (replica, block)
}

/// An import of `update`, made from `base` by `actor` under `block`.
pub fn request(
    document: &CollaborationDocumentId,
    actor: &Principal,
    block: &PeerBlock,
    operation_id: &str,
    base: &str,
    update: String,
) -> CollaborationImportRequest {
    CollaborationImportRequest {
        document: document.clone(),
        schema_version: NOTE_PLAN.schema_version,
        operation_id: operation_id.to_string(),
        exchange_mode: CollaborationExchangeMode::Incremental,
        base_frontier_base64: base.to_string(),
        update_base64: update,
        fence: ImportFence::Frontier,
        actor: actor.clone(),
        peer_nonces: vec![block.nonce.clone()],
        intent: None,
    }
}

pub const fn field(
    path: &'static str,
    storage_kind: GeneratedCollaborationStorageKind,
    container: Option<&'static str>,
    key: Option<&'static str>,
    conflict: GeneratedCollaborationConflict,
) -> GeneratedCollaborationFieldSpec {
    GeneratedCollaborationFieldSpec {
        path,
        storage_kind,
        container,
        container_template: None,
        key,
        identity_path: None,
        identity_variable: None,
        order_container: None,
        item_container_template: None,
        metadata_container: None,
        metadata_container_template: None,
        metadata_key: None,
        codec: GeneratedCollaborationValueCodec::String,
        value_schema: None,
        rich_text: None,
        required: true,
        required_in_parent: true,
        conflict,
        writers: &[],
    }
}

static NOTE_FIELDS: &[GeneratedCollaborationFieldSpec] = &[
    GeneratedCollaborationFieldSpec {
        ..field(
            "note_id",
            GeneratedCollaborationStorageKind::Scalar,
            Some("note"),
            Some("note_id"),
            GeneratedCollaborationConflict::Immutable,
        )
    },
    field(
        "body",
        GeneratedCollaborationStorageKind::Text,
        Some("body"),
        None,
        GeneratedCollaborationConflict::Merge,
    ),
    field(
        "etag",
        GeneratedCollaborationStorageKind::DerivedRevision,
        None,
        None,
        GeneratedCollaborationConflict::Immutable,
    ),
];
pub static NOTE_PLAN: GeneratedCollaborationEntitySpec = GeneratedCollaborationEntitySpec {
    name: "Note",
    id_field: "note_id",
    schema_version: 1,
    authoring_projection: "notes.authoringState",
    authoring_document: None,
    authoring_store_params: &[],
    import_mutation: "note.importUpdate",
    root_container: "note",
    fields: NOTE_FIELDS,
};
/// A validator that accepts every document.
pub fn accept(_: &CollaborationCandidate<'_>) -> StoreResult<()> {
    Ok(())
}

/// A validator that accepts every note and keeps in `seen`, for each
/// candidate it is given, the body the store holds and the body the commit
/// would leave.
pub fn bodies(
    seen: &Mutex<Vec<(Option<String>, String)>>,
) -> impl Fn(&CollaborationCandidate<'_>) -> StoreResult<()> + '_ {
    move |candidate| {
        let body = |note: &Value| note["body"].as_str().expect("a body").to_owned();
        seen.lock()
            .unwrap()
            .push((candidate.accepted.map(body), body(candidate.document)));
        Ok(())
    }
}

pub static PLANS: &[GeneratedCollaborationEntitySpec] = &[NOTE_PLAN];

/// The commit policy these tests run under.
pub const POLICY: CommitPolicy = CommitPolicy {
    retained_operations: 8,
    attempts: match NonZeroU32::new(8) {
        Some(attempts) => attempts,
        None => panic!("attempts are non-zero"),
    },
    backoff: Duration::from_millis(2),
    proposals: clerkenwell_store::ProposalPolicy::WhenHumanPresent,
};

/// The note `resource_id` names.
pub fn note(resource_id: &str) -> CollaborationDocumentId {
    CollaborationDocumentId::new("Note", resource_id)
}

/// A service over `storage`, as a process that opens the store builds it.
pub fn open(storage: &MemoryStorage) -> CollaborationService {
    CollaborationService::new(
        storage.clone(),
        PLANS,
        POLICY,
        key(),
        clerkenwell_store::WallClock::new(|| std::time::UNIX_EPOCH),
        "notes",
    )
}

/// Creates the note `resource_id`.
pub fn create(service: &CollaborationService, resource_id: &str) {
    service
        .bootstrap(
            &NOTE_PLAN,
            &note(resource_id),
            &json!({ "note_id": resource_id, "body": "Seeded.", "etag": "" }),
            accept,
        )
        .expect("bootstrap");
}

/// Imports an edit that sets the note's body, from what the store holds now.
pub fn edit(service: &CollaborationService, resource_id: &str, operation_id: &str, body: &str) {
    let document = note(resource_id);
    let state = service
        .authoring_state(&NOTE_PLAN, &document, None)
        .expect("authoring state");
    let (mut client, block) = client(service, &document, &writer(), &state);
    let mut edited = client.materialized_document("edit").expect("document");
    edited["body"] = Value::from(body);
    client.replace_document(&edited).expect("edit");
    let update = client
        .export_incremental_update_base64(&state.accepted_frontier_base64)
        .expect("update");
    service
        .import(
            &NOTE_PLAN,
            request(
                &document,
                &writer(),
                &block,
                operation_id,
                &state.accepted_frontier_base64,
                update,
            ),
            accept,
        )
        .expect("import");
}

/// Replaces the stored envelope of `resource_id` with what `rewrite` makes of
/// its bytes, as a writer outside the service would.
pub fn rewrite(storage: &MemoryStorage, resource_id: &str, rewrite: impl Fn(&[u8]) -> Vec<u8>) {
    let document = note(resource_id);
    let stored = storage.read(&storage.source(&document)).unwrap().unwrap();
    storage
        .compare_and_swap(
            &document,
            Some(&stored.version),
            &rewrite(&stored.bytes),
            &[],
        )
        .unwrap()
        .expect("a swap over the version just read is kept");
}

/// Every entry of `service`'s change log, oldest first.
pub fn log(service: &CollaborationService) -> Vec<StoreChange> {
    service
        .change_log(None, NonZeroUsize::MAX)
        .expect("the change log")
}

/// What a store holds for one document: what it is and its accepted state,
/// who made its operations, and the journal of its incarnation.
#[derive(Debug, PartialEq)]
pub struct Held {
    pub read: CollaborationDocumentRead,
    pub attribution: Option<CollaborationAttribution>,
    pub history: Vec<ChangeEvent>,
    pub through: ChangeCursor,
}

/// What `service` holds for the note `resource_id`, or `None` when it holds
/// no such note.
pub fn held(service: &CollaborationService, resource_id: &str) -> Option<Held> {
    let document = note(resource_id);
    let read = service
        .read_document(&NOTE_PLAN, &document)
        .expect("a readable document")?;
    let history = service
        .history(&document, None, None, NonZeroUsize::MAX)
        .expect("history");
    Some(Held {
        read,
        attribution: service.attribution(&document).expect("attribution"),
        history: history.records,
        through: history.through,
    })
}

/// A port keeping its bytes in memory under sources and versions named
/// otherwise than [`MemoryStorage`] names them.
#[derive(Debug, Clone, Default)]
pub struct Renamed(pub MemoryStorage);

impl Renamed {
    fn inner_version(version: &str) -> &str {
        version.strip_prefix("renamed-").unwrap_or(version)
    }

    fn outer_version(version: String) -> String {
        format!("renamed-{version}")
    }
}

impl CollaborationStoragePort for Renamed {
    fn source(&self, document: &CollaborationDocumentId) -> String {
        format!("renamed:{}", self.0.source(document))
    }

    fn sources(&self, entity: &str) -> StoreResult<Vec<String>> {
        Ok(self
            .0
            .sources(entity)?
            .into_iter()
            .map(|source| format!("renamed:{source}"))
            .collect())
    }

    fn entities(&self) -> StoreResult<Vec<String>> {
        self.0.entities()
    }

    fn read(&self, source: &str) -> StoreResult<Option<StoredEnvelope>> {
        let inner = source.strip_prefix("renamed:").unwrap_or(source);
        Ok(self.0.read(inner)?.map(|stored| StoredEnvelope {
            version: Self::outer_version(stored.version),
            bytes: stored.bytes,
        }))
    }

    fn stamp(&self, source: &str) -> StoreResult<Option<String>> {
        let inner = source.strip_prefix("renamed:").unwrap_or(source);
        Ok(self.0.stamp(inner)?.map(Self::outer_version))
    }

    fn compare_and_write(
        &self,
        writes: &[EnvelopeWrite<'_>],
    ) -> StoreResult<Option<Vec<Option<String>>>> {
        let inner: Vec<EnvelopeWrite<'_>> = writes
            .iter()
            .map(|write| match *write {
                EnvelopeWrite::Keep {
                    history,
                    document,
                    expected,
                    bytes,
                    changes,
                } => EnvelopeWrite::Keep {
                    history,
                    document,
                    expected: expected.map(Self::inner_version),
                    bytes,
                    changes,
                },
                EnvelopeWrite::Remove { document, expected } => EnvelopeWrite::Remove {
                    document,
                    expected: Self::inner_version(expected),
                },
            })
            .collect();
        Ok(self.0.compare_and_write(&inner)?.map(|versions| {
            versions
                .into_iter()
                .map(|version| version.map(Self::outer_version))
                .collect()
        }))
    }

    fn change_log(&self, after: u64, limit: usize) -> StoreResult<Vec<LoggedChange>> {
        self.0.change_log(after, limit)
    }

    fn stage_history(
        &self,
        document: &CollaborationDocumentId,
        digest: [u8; 32],
        bytes: &[u8],
    ) -> StoreResult<()> {
        self.0.stage_history(document, digest, bytes)
    }
    fn history_block(
        &self,
        document: &CollaborationDocumentId,
        digest: [u8; 32],
    ) -> StoreResult<Option<Vec<u8>>> {
        self.0.history_block(document, digest)
    }
    fn preserve(
        &self,
        document: &CollaborationDocumentId,
        label: &str,
        bytes: &[u8],
    ) -> StoreResult<String> {
        Ok(format!(
            "renamed:{}",
            self.0.preserve(document, label, bytes)?
        ))
    }

    fn append_audit(&self, record: &CollaborationAuditRecord) -> StoreResult<()> {
        self.0.append_audit(record)
    }

    fn audit(&self, query: &CollaborationAuditQuery) -> StoreResult<Vec<CollaborationAuditRecord>> {
        self.0.audit(query)
    }

    fn settle(&self, document: &CollaborationDocumentId) -> StoreResult<()> {
        self.0.settle(document)
    }

    fn discard_audit_before(&self, unix_ms: u128) -> StoreResult<usize> {
        self.0.discard_audit_before(unix_ms)
    }
}
