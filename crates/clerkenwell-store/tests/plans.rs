//! A service reads and writes each document under the plan of its entity,
//! and refuses a document of an entity none of its plans names.

mod support;

use clerkenwell_schema::{
    GeneratedCollaborationConflict, GeneratedCollaborationEntitySpec,
    GeneratedCollaborationFieldSpec, GeneratedCollaborationStorageKind,
};
use clerkenwell_store::testing::MemoryStorage;
use clerkenwell_store::{
    CollaborationDocumentCreation, CollaborationDocumentId, CollaborationService, StoreError,
    StoreErrorKind,
};
use serde_json::json;
use support::{accept, field, key, note, writer, NOTE_PLAN, POLICY};

static TASK_FIELDS: &[GeneratedCollaborationFieldSpec] = &[
    field(
        "task_id",
        GeneratedCollaborationStorageKind::Scalar,
        Some("task"),
        Some("task_id"),
        GeneratedCollaborationConflict::Immutable,
    ),
    field(
        "label",
        GeneratedCollaborationStorageKind::Text,
        Some("label"),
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
static TASK_PLAN: GeneratedCollaborationEntitySpec = GeneratedCollaborationEntitySpec {
    name: "Task",
    id_field: "task_id",
    schema_version: 1,
    authoring_projection: "tasks.authoringState",
    authoring_document: None,
    authoring_store_params: &[],
    import_mutation: "task.importUpdate",
    root_container: "task",
    fields: TASK_FIELDS,
};
static NOTES_AND_TASKS: &[GeneratedCollaborationEntitySpec] = &[NOTE_PLAN, TASK_PLAN];

fn open(storage: &MemoryStorage) -> CollaborationService {
    CollaborationService::new(
        storage.clone(),
        NOTES_AND_TASKS,
        POLICY,
        key(),
        clerkenwell_store::WallClock::new(|| std::time::UNIX_EPOCH),
        "desk",
    )
}

fn create(
    service: &CollaborationService,
    document: CollaborationDocumentId,
    created: serde_json::Value,
) -> Result<(), StoreError> {
    let creation = CollaborationDocumentCreation {
        document,
        operation_id: "create".to_owned(),
        created,
        actor: writer(),
        intent: None,
    };
    service.create(creation, accept).map(|_| ())
}

/// The code a refusal carries.
fn code(error: &StoreError) -> Option<&str> {
    error.data.as_ref()?["code"].as_str()
}

/// A note and a task kept by one service are each created, read and edited
/// as the plan of their own entity declares.
#[test]
fn each_document_is_kept_under_the_plan_of_its_entity() {
    let service = open(&MemoryStorage::default());
    let task = CollaborationDocumentId::new("Task", "task-1");
    create(
        &service,
        note("note-1"),
        json!({ "note_id": "note-1", "body": "Bread.", "etag": "" }),
    )
    .expect("a note");
    create(
        &service,
        task.clone(),
        json!({ "task_id": "task-1", "label": "Shop.", "etag": "" }),
    )
    .expect("a task");

    let read_note = service
        .read_document(&note("note-1"))
        .expect("a read")
        .expect("the note");
    let read_task = service
        .read_document(&task)
        .expect("a read")
        .expect("the task");

    assert_eq!(read_note.document["body"], "Bread.");
    assert_eq!(read_task.document["label"], "Shop.");
}

/// A document of an entity none of the service's plans names is refused as
/// not found, by reads and by writes, and the store keeps nothing of it.
#[test]
fn a_document_of_an_entity_no_plan_names_is_refused_as_not_found() {
    let storage = MemoryStorage::default();
    let service = open(&storage);
    let card = CollaborationDocumentId::new("Card", "card-1");

    let read = service.read_document(&card).expect_err("an unknown entity");
    let created = create(
        &service,
        card.clone(),
        json!({ "card_id": "card-1", "etag": "" }),
    )
    .expect_err("an unknown entity");

    for refused in [read, created] {
        assert_eq!(refused.kind, StoreErrorKind::NotFound);
        assert_eq!(code(&refused), Some("collaboration_document_not_found"));
    }
    assert_eq!(storage.writes(), 0);
}
