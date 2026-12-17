//! A small plan the integration tests share.

// Each test binary uses a different part of this module.
#![allow(dead_code)]

use clerkenwell_doc::CollaborationReplica;
use clerkenwell_events::{ActorKind, Principal};
use clerkenwell_schema::{
    CollaborationExchangeMode, GeneratedCollaborationConflict, GeneratedCollaborationEntitySpec,
    GeneratedCollaborationFieldSpec, GeneratedCollaborationStorageKind,
    GeneratedCollaborationValueCodec,
};
use clerkenwell_store::testing::MemoryStorage;
use clerkenwell_store::{
    CollaborationAuthoringState, CollaborationCandidate, CollaborationDocumentId,
    CollaborationImportRequest, CollaborationService, CommitPolicy, ImportFence, PeerBlock,
    PeerKey, StoreResult,
};
use serde_json::{json, Value};
use std::num::NonZeroU32;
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
