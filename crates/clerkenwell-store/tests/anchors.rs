//! Anchors in a text field of a stored document: the store makes an anchor
//! against the document's accepted state and resolves it there after edits
//! before its place.

mod support;

use std::collections::HashMap;

use clerkenwell_store::testing::MemoryStorage;
use clerkenwell_store::{
    CollaborationDocumentEdit, CollaborationDocumentId, CollaborationService, TextAffinity,
    TextPlace,
};
use serde_json::json;
use support::{accept, key, writer, NOTE_PLAN, PLANS, POLICY};

fn note() -> CollaborationDocumentId {
    CollaborationDocumentId::new("Note", "note-1")
}

/// A service holding a note whose body is `body`.
fn seeded(body: &str) -> CollaborationService {
    let service = CollaborationService::new(
        MemoryStorage::default(),
        PLANS,
        POLICY,
        key(),
        clerkenwell_store::WallClock::new(|| std::time::UNIX_EPOCH),
        "notes",
    );
    service
        .bootstrap(
            &NOTE_PLAN,
            &note(),
            &json!({ "note_id": "note-1", "body": body, "etag": "" }),
            accept,
        )
        .expect("bootstrap");
    service
}

/// Sets the note's body to `body`, as a writer's edit of the whole document,
/// which the store writes as the edits between the two bodies.
fn edit(service: &CollaborationService, body: &str) {
    let read = service
        .read_document(&NOTE_PLAN, &note())
        .expect("read")
        .expect("the note");
    let mut edited = read.document.clone();
    edited["body"] = json!(body);
    let edit = CollaborationDocumentEdit {
        document: note(),
        operation_id: format!("edit {body}"),
        edited,
        etag: read.summary.etag.clone(),
        actor: writer(),
        intent: None,
    };
    service.edit(&NOTE_PLAN, edit, accept).expect("the edit");
}

// An anchor the store makes in a document's accepted state resolves, after a
// writer's edit inserts text before its place, to the place before the same
// character in the edited text.
#[test]
fn an_anchor_the_store_makes_follows_its_character_through_an_edit() {
    let service = seeded("Rain fell.");
    let anchor = service
        .text_anchor(
            &NOTE_PLAN,
            &note(),
            "body",
            &HashMap::new(),
            5,
            TextAffinity::After,
        )
        .expect("an anchor");

    edit(&service, "The rain fell.");

    let place = service
        .resolve_text_anchor(&NOTE_PLAN, &note(), "body", &HashMap::new(), &anchor)
        .expect("the anchor resolves");
    assert_eq!(
        place,
        Some(TextPlace {
            offset: 9,
            deleted: false
        })
    );
}

// The store refuses an anchor in a document it does not hold, and an anchor
// that is no anchor, with the code a caller branches on.
#[test]
fn the_store_refuses_an_anchor_of_no_document_or_no_anchor() {
    let service = seeded("Rain fell.");
    let absent = CollaborationDocumentId::new("Note", "note-2");
    let code = |error: clerkenwell_store::StoreError| {
        error
            .data
            .and_then(|data| data["code"].as_str().map(str::to_owned))
    };

    let made = service.text_anchor(
        &NOTE_PLAN,
        &absent,
        "body",
        &HashMap::new(),
        0,
        TextAffinity::After,
    );
    let resolved =
        service.resolve_text_anchor(&NOTE_PLAN, &note(), "body", &HashMap::new(), "no anchor");

    assert_eq!(
        made.map_err(code),
        Err(Some("collaboration_document_not_found".to_owned()))
    );
    assert_eq!(
        resolved.map_err(code),
        Err(Some("invalid_text_anchor".to_owned()))
    );
}
