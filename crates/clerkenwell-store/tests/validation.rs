//! A validator judges the document a commit would leave against the document
//! the store holds, and its own error reaches the caller unchanged.

mod support;

use clerkenwell_store::testing::MemoryStorage;
use clerkenwell_store::{
    CollaborationCandidate, CollaborationDocumentId, CollaborationService, StoreError,
};
use serde_json::json;
use std::sync::Mutex;
use support::{bodies, client, key, request, writer, NOTE_PLAN, PLANS, POLICY};

#[derive(Debug)]
enum AppError {
    Store(StoreError),
    Rejected(String),
}

impl From<StoreError> for AppError {
    fn from(error: StoreError) -> Self {
        Self::Store(error)
    }
}

#[test]
fn a_rejecting_validator_fails_the_commit_with_its_own_error() {
    let service = CollaborationService::new(
        MemoryStorage::default(),
        PLANS,
        POLICY,
        key(),
        clerkenwell_store::WallClock::new(|| std::time::UNIX_EPOCH),
        "notes",
    );
    let document = CollaborationDocumentId::new("Note", "note-1");
    let reason = "notes must not be empty";
    let seed = json!({ "note_id": "note-1", "body": "", "etag": "" });

    let refused = service.bootstrap(
        &NOTE_PLAN,
        &document,
        &seed,
        |note: &CollaborationCandidate<'_>| {
            if note.document["body"].as_str().is_some_and(str::is_empty) {
                Err(AppError::Rejected(reason.to_string()))
            } else {
                Ok(())
            }
        },
    );

    match refused {
        Err(AppError::Rejected(message)) => assert_eq!(message, reason),
        Err(AppError::Store(error)) => panic!("expected the validator's rejection, got {error}"),
        Ok(envelope) => panic!("expected the validator's rejection, got {envelope:?}"),
    }
    assert!(service.summary(&document).expect("read store").is_none());
}

#[test]
fn an_import_s_validator_is_given_the_document_the_store_holds() {
    let service = CollaborationService::new(
        MemoryStorage::default(),
        PLANS,
        POLICY,
        key(),
        clerkenwell_store::WallClock::new(|| std::time::UNIX_EPOCH),
        "notes",
    );
    let document = CollaborationDocumentId::new("Note", "note-1");
    let seen = Mutex::new(Vec::new());
    let seed = json!({ "note_id": "note-1", "body": "Seeded.", "etag": "" });
    service
        .bootstrap(&NOTE_PLAN, &document, &seed, bodies(&seen))
        .expect("the seed");
    let state = service
        .authoring_state(&NOTE_PLAN, &document, None)
        .expect("authoring state");
    let (mut replica, block) = client(&service, &document, &writer(), &state);
    let mut edited = replica.materialized_document("edit").expect("document");
    edited["body"] = json!("Edited.");
    replica.replace_document(&edited).expect("edit");
    let update = replica
        .export_incremental_update_base64(&state.accepted_frontier_base64)
        .expect("update");

    service
        .import(
            &NOTE_PLAN,
            request(
                &document,
                &writer(),
                &block,
                "edit",
                &state.accepted_frontier_base64,
                update,
            ),
            bodies(&seen),
        )
        .expect("the import");

    assert_eq!(
        *seen.lock().unwrap(),
        [
            (None, "Seeded.".to_owned()),
            (Some("Seeded.".to_owned()), "Edited.".to_owned()),
        ]
    );
}
