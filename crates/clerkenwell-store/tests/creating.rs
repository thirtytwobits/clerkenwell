//! The store writes a principal's new document as operations under a peer
//! allocated to the principal, and commits them as the first version of a
//! document it does not hold.

mod support;

use std::sync::{Arc, Mutex};

use clerkenwell_doc::CollaborationReplica;
use clerkenwell_events::{ChangeEvent, ChangeKind, Principal};
use clerkenwell_schema::CollaborationExchangeMode;
use clerkenwell_store::testing::MemoryStorage;
use clerkenwell_store::{
    CollaborationAuditEvent, CollaborationAuditQuery, CollaborationCandidate,
    CollaborationDocumentCreation, CollaborationDocumentEdit, CollaborationDocumentId,
    CollaborationDocumentRead, CollaborationService, StoreError, StoreErrorKind, StoreResult,
};
use serde_json::{json, Value};
use support::{accept, bodies, client, key, operator, request, writer, NOTE_PLAN, PLANS, POLICY};

fn note() -> CollaborationDocumentId {
    CollaborationDocumentId::new("Note", "note-1")
}

/// A service holding nothing, and everything it announces.
fn empty() -> (CollaborationService, Arc<Mutex<Vec<ChangeEvent>>>) {
    let service = CollaborationService::new(
        MemoryStorage::default(),
        PLANS,
        POLICY,
        key(),
        clerkenwell_store::WallClock::new(|| std::time::UNIX_EPOCH),
        "notes",
    );
    let heard = Arc::new(Mutex::new(Vec::new()));
    let log = heard.clone();
    service
        .changes()
        .listen(move |change| log.lock().unwrap().extend_from_slice(change));
    (service, heard)
}

/// The creation of the note with `body`, by `actor`.
fn creation(actor: &Principal, operation_id: &str, body: &str) -> CollaborationDocumentCreation {
    CollaborationDocumentCreation {
        document: note(),
        operation_id: operation_id.to_owned(),
        created: json!({ "note_id": "note-1", "body": body, "etag": "" }),
        actor: actor.clone(),
        intent: None,
    }
}

fn stored(service: &CollaborationService) -> Option<CollaborationDocumentRead> {
    service.read_document(&NOTE_PLAN, &note()).expect("read")
}

/// Commits `actor`'s edit of the stored note's body to `body`.
fn edit_body(service: &CollaborationService, actor: &Principal, operation_id: &str, body: &str) {
    let read = stored(service).expect("the note");
    let mut edited = read.document.clone();
    edited["body"] = Value::from(body);
    service
        .edit(
            &NOTE_PLAN,
            CollaborationDocumentEdit {
                document: note(),
                operation_id: operation_id.to_owned(),
                edited,
                etag: read.summary.etag,
                actor: actor.clone(),
                intent: None,
            },
            accept,
        )
        .expect("an edit of the note");
}

fn refusal_code(error: &StoreError) -> Option<&str> {
    error.data.as_ref().and_then(|data| data["code"].as_str())
}

/// The refusals `service` has audited, as the principal, operation id and
/// code of each.
fn audited_refusals(service: &CollaborationService) -> Vec<(Principal, String, String)> {
    service
        .audit(&CollaborationAuditQuery::default())
        .expect("audit")
        .into_iter()
        .filter_map(|record| match record.event {
            CollaborationAuditEvent::Refusal {
                operation_id, code, ..
            } => Some((record.actor, operation_id, code)),
            CollaborationAuditEvent::Recovery { .. } => None,
        })
        .collect()
}

#[test]
fn a_created_document_is_stored_as_its_principal_and_announced() {
    let (service, heard) = empty();
    let mut creation = creation(&writer(), "create-note", "Created.");
    creation.intent = Some("start the note".to_owned());

    let created = service
        .create(&NOTE_PLAN, creation, accept)
        .expect("a document the store does not hold");

    assert!(!created.duplicate);
    assert_eq!(created.materialized["body"], "Created.");
    let now = stored(&service).expect("the note");
    assert_eq!(now.document, created.materialized);
    assert_eq!(now.summary.etag, created.etag);
    assert_eq!(now.summary.generation, created.generation);

    let attribution = service
        .attribution(&note())
        .expect("attribution")
        .expect("the note");
    let [operation] = attribution.operations.as_slice() else {
        panic!("one operation, not {}", attribution.operations.len());
    };
    assert_eq!(operation.operation_id, "create-note");
    assert_eq!(operation.actor, writer());
    assert_eq!(operation.intent.as_deref(), Some("start the note"));
    assert!(
        attribution
            .peers
            .values()
            .all(|principal| *principal == writer()),
        "every peer of the new document is the creator's"
    );
    assert_eq!(
        attribution.peers.len(),
        1,
        "the document is written under one allocated peer"
    );

    let heard = heard.lock().unwrap();
    let [announced] = heard.as_slice() else {
        panic!("one announcement, not {}", heard.len());
    };
    assert_eq!(announced.kind, ChangeKind::Committed);
    assert_eq!(announced.actorid, writer().id);
    assert_eq!(announced.intent.as_deref(), Some("start the note"));
    assert_eq!(announced.generation, Some(now.summary.generation));
    assert_eq!(announced.data.etag_before, None);
    assert_eq!(
        announced.data.etag_after.as_deref(),
        Some(created.etag.as_str())
    );
}

#[test]
fn creating_a_document_the_store_holds_is_refused_and_changes_nothing() {
    let (service, heard) = empty();
    service
        .create(&NOTE_PLAN, creation(&writer(), "first", "First."), accept)
        .expect("the note");
    let held = stored(&service);

    // Another creation, and the first creation's operation id used by another
    // principal, which is no retry of it.
    for (actor, operation_id) in [(writer(), "second"), (operator(), "first")] {
        let refused = service
            .create(
                &NOTE_PLAN,
                creation(&actor, operation_id, "Second."),
                accept,
            )
            .expect_err("the store holds the note");

        assert_eq!(refused.kind, StoreErrorKind::Conflict, "{operation_id}");
        assert_eq!(
            refusal_code(&refused),
            Some("collaboration_document_exists"),
            "{operation_id}"
        );
    }

    assert_eq!(stored(&service), held);
    assert_eq!(
        heard.lock().unwrap().len(),
        1,
        "a refusal announces nothing"
    );
    assert_eq!(
        audited_refusals(&service),
        [
            (
                writer(),
                "second".to_owned(),
                "collaboration_document_exists".to_owned()
            ),
            (
                operator(),
                "first".to_owned(),
                "collaboration_document_exists".to_owned()
            ),
        ]
    );
}

#[test]
fn a_retried_creation_is_answered_as_a_duplicate() {
    let (service, heard) = empty();
    let creation = creation(&writer(), "create-note", "Created.");
    let accepted = service
        .create(&NOTE_PLAN, creation.clone(), accept)
        .expect("the note");

    let retried = service
        .create(&NOTE_PLAN, creation, accept)
        .expect("the same creation again");

    assert!(retried.duplicate);
    assert_eq!(retried.etag, accepted.etag);
    assert_eq!(retried.generation, accepted.generation);
    assert_eq!(retried.materialized, accepted.materialized);
    assert_eq!(
        heard.lock().unwrap().len(),
        1,
        "the retry announces nothing"
    );
    assert_eq!(audited_refusals(&service), []);
}

#[test]
fn a_retried_creation_is_a_duplicate_however_far_the_document_has_moved() {
    let (service, heard) = empty();
    let creation = creation(&writer(), "create-note", "Created.");
    service
        .create(&NOTE_PLAN, creation.clone(), accept)
        .expect("the note");
    edit_body(&service, &operator(), "later", "Later.");
    let moved = stored(&service).expect("the note");

    let retried = service
        .create(&NOTE_PLAN, creation, accept)
        .expect("the same creation again");

    assert!(retried.duplicate);
    assert_eq!(
        (&retried.materialized, &retried.etag),
        (&moved.document, &moved.summary.etag),
        "the retry is answered with the document as the store holds it"
    );
    assert_eq!(stored(&service), Some(moved), "the retry changed nothing");
    assert_eq!(
        heard.lock().unwrap().len(),
        2,
        "the retry announces nothing"
    );
}

/// A creation is a retry of the operation that made the document alone. An
/// edit the document retains under the same operation id, by the same
/// principal, is another operation.
#[test]
fn a_creation_under_the_operation_id_of_an_edit_is_refused_and_changes_nothing() {
    let (service, _) = empty();
    service
        .create(
            &NOTE_PLAN,
            creation(&writer(), "create-note", "Created."),
            accept,
        )
        .expect("the note");
    edit_body(&service, &writer(), "rewrite", "Rewritten.");
    let held = stored(&service);

    let refused = service
        .create(
            &NOTE_PLAN,
            creation(&writer(), "rewrite", "Created."),
            accept,
        )
        .expect_err("the store holds the note");

    assert_eq!(
        refusal_code(&refused),
        Some("collaboration_document_exists")
    );
    assert_eq!(stored(&service), held);
}

#[test]
fn a_creation_s_validator_is_given_no_stored_document() {
    let (service, _) = empty();
    let seen = Mutex::new(Vec::new());

    service
        .create(
            &NOTE_PLAN,
            creation(&writer(), "create", "Written."),
            bodies(&seen),
        )
        .expect("the creation");

    assert_eq!(*seen.lock().unwrap(), [(None, "Written.".to_owned())]);
}

#[test]
fn a_creation_the_application_refuses_stores_nothing() {
    let (service, heard) = empty();
    let refuse = |candidate: &CollaborationCandidate<'_>| -> StoreResult<()> {
        if candidate.document["body"] == "Refused." {
            Err(StoreError::invalid_request("refused"))
        } else {
            Ok(())
        }
    };

    service
        .create(
            &NOTE_PLAN,
            creation(&writer(), "refused", "Refused."),
            refuse,
        )
        .expect_err("a document the validator refuses");

    assert_eq!(stored(&service), None);
    assert!(heard.lock().unwrap().is_empty(), "nothing is announced");
    assert_eq!(
        audited_refusals(&service),
        [(
            writer(),
            "refused".to_owned(),
            "collaboration_document_invalid".to_owned()
        )]
    );
}

#[test]
fn a_document_its_plan_cannot_hold_is_refused_and_stores_nothing() {
    let (service, heard) = empty();
    let mut creation = creation(&writer(), "malformed", "");
    creation.created["body"] = json!(7);

    let refused = service
        .create(&NOTE_PLAN, creation, accept)
        .expect_err("a body that is no text");

    assert_eq!(refused.kind, StoreErrorKind::InvalidRequest);
    assert_eq!(stored(&service), None);
    assert!(heard.lock().unwrap().is_empty(), "nothing is announced");
    let [(actor, operation_id, _)] = audited_refusals(&service).try_into().expect("one refusal");
    assert_eq!((actor, operation_id.as_str()), (writer(), "malformed"));
}

#[test]
fn a_creation_under_a_blank_operation_id_is_refused() {
    let (service, _) = empty();

    let refused = service
        .create(&NOTE_PLAN, creation(&writer(), " ", "Created."), accept)
        .expect_err("an operation id that names nothing");

    assert_eq!(
        refusal_code(&refused),
        Some("invalid_collaboration_operation_id")
    );
    assert_eq!(stored(&service), None);
}

/// A client that imports a new document's history itself, as a generated
/// import mutation does, retries with the update it sent: the retry is
/// answered as a duplicate, and a different update under the same operation
/// id is refused because the store holds the document.
#[test]
fn a_retried_import_of_a_new_document_is_answered_as_a_duplicate() {
    let (service, heard) = empty();
    let block = service.allocate_peers(&writer(), &note());
    let history = |body: &str| {
        CollaborationReplica::from_document(
            &NOTE_PLAN,
            &json!({ "note_id": "note-1", "body": body, "etag": "" }),
            block.base,
        )
        .and_then(|replica| replica.export_update_base64())
        .expect("a new note's history")
    };
    let bootstrap = |update: String| {
        let mut request = request(&note(), &writer(), &block, "bootstrap", "", update);
        request.exchange_mode = CollaborationExchangeMode::Bootstrap;
        request
    };
    let sent = history("Imported.");
    let accepted = service
        .import(&NOTE_PLAN, bootstrap(sent.clone()), accept)
        .expect("the note");

    let retried = service
        .import(&NOTE_PLAN, bootstrap(sent), accept)
        .expect("the same import again");
    let other = service
        .import(&NOTE_PLAN, bootstrap(history("Another.")), accept)
        .expect_err("another history under the same operation id");

    assert!(retried.duplicate);
    assert_eq!(retried.etag, accepted.etag);
    assert_eq!(refusal_code(&other), Some("collaboration_document_exists"));
    assert_eq!(
        heard.lock().unwrap().len(),
        1,
        "the retry announces nothing"
    );
}

/// An import that creates a document is a retry of the operation that made
/// the document alone. The update of an edit the document retains, sent again
/// under the edit's operation id as a new document's history, is refused.
#[test]
fn an_edit_s_update_imported_as_a_new_document_is_refused_and_changes_nothing() {
    let (service, _) = empty();
    service
        .create(
            &NOTE_PLAN,
            creation(&writer(), "create-note", "Created."),
            accept,
        )
        .expect("the note");
    let state = service
        .authoring_state(&NOTE_PLAN, &note(), None)
        .expect("authoring state");
    let (mut replica, block) = client(&service, &note(), &writer(), &state);
    let mut edited = replica.materialized_document("edit").expect("document");
    edited["body"] = Value::from("Edited.");
    replica.replace_document(&edited).expect("edit");
    let update = replica
        .export_incremental_update_base64(&state.accepted_frontier_base64)
        .expect("update");
    let edit = || {
        request(
            &note(),
            &writer(),
            &block,
            "edit",
            &state.accepted_frontier_base64,
            update.clone(),
        )
    };
    service
        .import(&NOTE_PLAN, edit(), accept)
        .expect("the edit");
    let held = stored(&service);

    let mut bootstrap = edit();
    bootstrap.exchange_mode = CollaborationExchangeMode::Bootstrap;
    bootstrap.base_frontier_base64 = String::new();
    let refused = service
        .import(&NOTE_PLAN, bootstrap, accept)
        .expect_err("the store holds the note");

    assert_eq!(
        refusal_code(&refused),
        Some("collaboration_document_exists")
    );
    assert_eq!(stored(&service), held);
}
