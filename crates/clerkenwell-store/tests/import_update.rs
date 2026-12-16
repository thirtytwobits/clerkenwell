//! A store imports the update a generated import mutation's parameters carry
//! as it imports a request, and refuses an update no request can hold.

mod support;

use clerkenwell_doc::CollaborationReplica;
use clerkenwell_schema::{
    CollaborationExchangeMode, CollaborationImportAcknowledgement, CollaborationImportUpdate,
};
use clerkenwell_store::testing::MemoryStorage;
use clerkenwell_store::{
    CollaborationAuditEvent, CollaborationAuditQuery, CollaborationDocumentId,
    CollaborationService, StoreError, StoreErrorKind,
};
use serde_json::{json, Value};
use support::{accept, client, key, writer, NOTE_PLAN, PLANS, POLICY};

fn note() -> CollaborationDocumentId {
    CollaborationDocumentId::new("Note", "note-1")
}

fn service() -> CollaborationService {
    CollaborationService::new(
        MemoryStorage::default(),
        PLANS,
        POLICY,
        key(),
        clerkenwell_store::WallClock::new(|| std::time::UNIX_EPOCH),
        "notes",
    )
}

fn seeded() -> CollaborationService {
    let service = service();
    let seed = json!({ "note_id": "note-1", "body": "Seeded.", "etag": "" });
    service
        .bootstrap(&NOTE_PLAN, &note(), &seed, accept)
        .expect("bootstrap");
    service
}

/// The update of the writer's edit setting the note's body to `body`, made
/// from what `service` holds now and fenced on its frontier.
fn edit(
    service: &CollaborationService,
    operation_id: &str,
    body: &str,
) -> CollaborationImportUpdate {
    let state = service
        .authoring_state(&NOTE_PLAN, &note(), None)
        .expect("authoring state");
    let (mut replica, block) = client(service, &note(), &writer(), &state);
    let mut edited = replica
        .materialized_document(&state.etag)
        .expect("a document");
    edited["body"] = json!(body);
    replica.replace_document(&edited).expect("an edit");
    CollaborationImportUpdate {
        operation_id: operation_id.to_string(),
        collaboration_schema_version: NOTE_PLAN.schema_version.into(),
        expected_etag: None,
        exchange_mode: CollaborationExchangeMode::Incremental,
        update_base64: replica
            .export_incremental_update_base64(&state.accepted_frontier_base64)
            .expect("an update"),
        base_frontier_base64: Some(state.accepted_frontier_base64),
        peer_nonces: vec![block.nonce],
        intent: None,
    }
}

fn body(service: &CollaborationService) -> Value {
    service
        .read_document(&NOTE_PLAN, &note())
        .expect("read store")
        .expect("a note")
        .document["body"]
        .clone()
}

fn etag(service: &CollaborationService) -> String {
    service
        .summary(&note())
        .expect("read store")
        .expect("a note")
        .etag
}

fn code(error: &StoreError) -> Option<&str> {
    error.data.as_ref().and_then(|data| data["code"].as_str())
}

/// The refusals `service` has audited, as the operation id and the code of
/// each.
fn audited_refusals(service: &CollaborationService) -> Vec<(String, String)> {
    service
        .audit(&CollaborationAuditQuery::default())
        .expect("audit")
        .into_iter()
        .map(|record| {
            assert_eq!(record.actor, writer());
            match record.event {
                CollaborationAuditEvent::Refusal {
                    operation_id, code, ..
                } => (operation_id, code),
                event => panic!("only imports were made, not {event:?}"),
            }
        })
        .collect()
}

#[test]
fn an_update_is_committed_as_its_actors_and_a_retry_is_acknowledged_as_a_duplicate() {
    let service = seeded();
    let update = edit(&service, "edit-body", "Edited.");

    let imported = service
        .import_update::<StoreError>(&NOTE_PLAN, note(), &writer(), update.clone(), accept)
        .expect("accepted");
    assert_eq!(imported.operation_id, "edit-body");
    assert!(!imported.duplicate);
    assert_eq!(body(&service), "Edited.");
    assert_eq!(imported.etag, etag(&service));
    let attributed = service
        .attribution(&note())
        .expect("read store")
        .expect("a note");
    assert!(attributed
        .operations
        .iter()
        .any(|operation| operation.operation_id == "edit-body" && operation.actor == writer()));

    let retried = service
        .import_update::<StoreError>(&NOTE_PLAN, note(), &writer(), update, accept)
        .expect("acknowledged");
    assert!(retried.duplicate);
    assert_eq!(retried.etag, imported.etag);
}

#[test]
fn an_update_that_expects_an_etag_is_committed_only_while_the_document_is_read_at_it() {
    let service = seeded();
    let read_at = etag(&service);
    let mut late = edit(&service, "late", "Late.");
    late.expected_etag = Some(read_at.clone());
    let mut first = edit(&service, "first", "First.");
    first.expected_etag = Some(read_at);

    service
        .import_update::<StoreError>(&NOTE_PLAN, note(), &writer(), first, accept)
        .expect("the document is still read at the etag");
    let refused = service
        .import_update::<StoreError>(&NOTE_PLAN, note(), &writer(), late, accept)
        .expect_err("the document has changed since the etag");

    assert_eq!(refused.kind, StoreErrorKind::Conflict);
    assert_eq!(
        refused.data.expect("detail")["conflict_kind"],
        "collaboration_revision"
    );
    assert_eq!(body(&service), "First.");
}

#[test]
fn a_bootstrap_update_creates_its_document_without_a_base_frontier() {
    let service = service();
    let block = service.allocate_peers(&writer(), &note());
    let seed = json!({ "note_id": "note-1", "body": "Created.", "etag": "" });
    let replica =
        CollaborationReplica::from_document(&NOTE_PLAN, &seed, block.base).expect("a replica");
    let update = CollaborationImportUpdate {
        operation_id: "create".to_string(),
        collaboration_schema_version: NOTE_PLAN.schema_version.into(),
        expected_etag: None,
        exchange_mode: CollaborationExchangeMode::Bootstrap,
        base_frontier_base64: None,
        update_base64: replica.export_update_base64().expect("an update"),
        peer_nonces: vec![block.nonce],
        intent: None,
    };

    service
        .import_update::<StoreError>(&NOTE_PLAN, note(), &writer(), update, accept)
        .expect("created");

    assert_eq!(body(&service), "Created.");
}

#[test]
fn an_incremental_update_without_a_base_frontier_is_refused_and_audited() {
    let service = seeded();
    let mut update = edit(&service, "unbased", "Edited.");
    update.base_frontier_base64 = None;

    let refused = service
        .import_update::<StoreError>(&NOTE_PLAN, note(), &writer(), update, accept)
        .expect_err("refused");

    assert_eq!(refused.kind, StoreErrorKind::InvalidRequest);
    assert_eq!(code(&refused), Some("invalid_collaboration_update"));
    assert_eq!(body(&service), "Seeded.");
    assert_eq!(
        audited_refusals(&service),
        [(
            "unbased".to_string(),
            "invalid_collaboration_update".to_string()
        )]
    );
}

#[test]
fn an_update_whose_schema_version_is_out_of_a_versions_range_is_refused_and_audited() {
    let service = seeded();
    let out_of_range = [-1, i64::from(u32::MAX) + 1];
    for (index, version) in out_of_range.into_iter().enumerate() {
        let mut update = edit(&service, &format!("version-{index}"), "Edited.");
        update.collaboration_schema_version = version;

        let refused = service
            .import_update::<StoreError>(&NOTE_PLAN, note(), &writer(), update, accept)
            .expect_err("refused");

        assert_eq!(refused.kind, StoreErrorKind::InvalidRequest);
        assert_eq!(
            code(&refused),
            Some("unsupported_collaboration_schema_version")
        );
        let data = refused.data.expect("detail");
        assert_eq!(data["actual"], version);
        assert_eq!(data["expected"], NOTE_PLAN.schema_version);
    }

    assert_eq!(body(&service), "Seeded.");
    let unsupported = "unsupported_collaboration_schema_version".to_string();
    assert_eq!(
        audited_refusals(&service),
        [
            ("version-0".to_string(), unsupported.clone()),
            ("version-1".to_string(), unsupported)
        ]
    );
}

#[test]
fn an_acknowledgement_carries_what_the_import_left_accepted() {
    let service = seeded();
    let imported = service
        .import_update::<StoreError>(
            &NOTE_PLAN,
            note(),
            &writer(),
            edit(&service, "edit-body", "Edited."),
            accept,
        )
        .expect("accepted");

    assert_eq!(
        CollaborationImportAcknowledgement::from(imported.clone()),
        CollaborationImportAcknowledgement {
            operation_id: "edit-body".to_string(),
            duplicate: false,
            collaboration_schema_version: NOTE_PLAN.schema_version,
            etag: etag(&service),
            accepted_frontier_base64: imported.accepted_frontier_base64,
            missing_update_base64: imported.missing_update_base64,
            change: imported.change,
        }
    );
}
