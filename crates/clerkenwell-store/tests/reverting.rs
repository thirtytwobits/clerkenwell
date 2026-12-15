//! The store reverses a journalled change as a new change by the principal
//! that asks: an edit by taking back what the edit changed, in the document
//! as the store holds it; a creation by deleting the document; a deletion by
//! restoring the document it removed.

mod support;

use std::num::NonZeroUsize;

use clerkenwell_events::{ActorKind, ChangeCursor, ChangeKind, Principal};
use clerkenwell_schema::{
    GeneratedCollaborationConflict, GeneratedCollaborationEntitySpec,
    GeneratedCollaborationFieldSpec, GeneratedCollaborationStorageKind, GeneratedWriterConflict,
    GeneratedWriterPolicy,
};
use clerkenwell_store::testing::MemoryStorage;
use clerkenwell_store::{
    CollaborationAuditEvent, CollaborationAuditQuery, CollaborationCandidate,
    CollaborationDocumentCreation, CollaborationDocumentDeletion, CollaborationDocumentEdit,
    CollaborationDocumentId, CollaborationRevert, CollaborationService, StoreError, StoreResult,
};
use serde_json::{json, Value};
use support::{field, key, note, operator, rewrite, writer, NOTE_PLAN, POLICY};

/// A task whose status an agent may not change, and whose status no writer
/// changes over a change it has not read.
static TASK_FIELDS: &[GeneratedCollaborationFieldSpec] = &[
    field(
        "task_id",
        GeneratedCollaborationStorageKind::Scalar,
        Some("task"),
        Some("task_id"),
        GeneratedCollaborationConflict::Immutable,
    ),
    GeneratedCollaborationFieldSpec {
        writers: &[GeneratedWriterConflict {
            kind: ActorKind::Agent,
            conflict: GeneratedWriterPolicy::Conflict(GeneratedCollaborationConflict::Immutable),
        }],
        ..field(
            "status",
            GeneratedCollaborationStorageKind::Scalar,
            Some("task"),
            Some("status"),
            GeneratedCollaborationConflict::Explicit,
        )
    },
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
static PLANS: &[GeneratedCollaborationEntitySpec] = &[NOTE_PLAN, TASK_PLAN];

fn task() -> CollaborationDocumentId {
    CollaborationDocumentId::new("Task", "task-1")
}

fn agent() -> Principal {
    Principal::new("planner", ActorKind::Agent)
}

fn plan(document: &CollaborationDocumentId) -> &'static GeneratedCollaborationEntitySpec {
    PLANS
        .iter()
        .find(|plan| plan.name == document.entity)
        .expect("a plan of the entity")
}

/// A store of notes and tasks over `storage`.
fn over(storage: &MemoryStorage) -> CollaborationService {
    CollaborationService::new(
        storage.clone(),
        PLANS,
        POLICY,
        key(),
        clerkenwell_store::WallClock::new(|| std::time::UNIX_EPOCH),
        "desk",
    )
}

fn service() -> CollaborationService {
    over(&MemoryStorage::default())
}

/// Creates `created` as `actor`, and returns the change the store journalled
/// for the creation.
fn create(
    service: &CollaborationService,
    document: &CollaborationDocumentId,
    actor: &Principal,
    created: Value,
) -> ChangeCursor {
    let creation = CollaborationDocumentCreation {
        document: document.clone(),
        operation_id: "create".to_owned(),
        created,
        actor: actor.clone(),
        intent: None,
    };
    let made: StoreResult<_> = service.create(plan(document), creation, accept);
    made.expect("a creation")
        .change
        .expect("a creation's change")
}

/// Creates the note `resource_id` holding `body`, as the writer.
fn write_note(service: &CollaborationService, resource_id: &str, body: &str) -> ChangeCursor {
    let created = json!({ "note_id": resource_id, "body": body, "etag": "" });
    create(service, &note(resource_id), &writer(), created)
}

/// Sets `member` of the document the store holds to `value`, as `actor`, and
/// returns the change the store journalled for the edit.
fn set(
    service: &CollaborationService,
    document: &CollaborationDocumentId,
    actor: &Principal,
    operation_id: &str,
    (member, value): (&str, &str),
) -> ChangeCursor {
    let read = service
        .read_document(plan(document), document)
        .expect("read")
        .expect("the document");
    let mut edited = read.document;
    edited[member] = Value::from(value);
    let edit = CollaborationDocumentEdit {
        document: document.clone(),
        operation_id: operation_id.to_owned(),
        edited,
        etag: read.summary.etag,
        actor: actor.clone(),
        intent: None,
    };
    let made: StoreResult<_> = service.edit(plan(document), edit, accept);
    made.expect("an edit").change.expect("an edit's change")
}

/// The value of `member` in the document the store holds, or `None` when
/// the store holds no such document.
fn held(
    service: &CollaborationService,
    document: &CollaborationDocumentId,
    member: &str,
) -> Option<String> {
    let read = service
        .read_document(plan(document), document)
        .expect("read")?;
    Some(read.document[member].as_str().expect("a string").to_owned())
}

fn body(service: &CollaborationService, resource_id: &str) -> Option<String> {
    held(service, &note(resource_id), "body")
}

fn accept(_: &CollaborationCandidate<'_>) -> StoreResult<()> {
    Ok(())
}

fn accept_deletion(_: &CollaborationDocumentId) -> StoreResult<()> {
    Ok(())
}

/// Reverses `change` as `actor`, accepting the document the reversal leaves
/// and the deletion the reversal of a creation makes.
fn revert(
    service: &CollaborationService,
    actor: &Principal,
    operation_id: &str,
    change: &ChangeCursor,
) -> StoreResult<Option<ChangeCursor>> {
    service.revert(
        CollaborationRevert {
            change: change.clone(),
            operation_id: operation_id.to_owned(),
            actor: actor.clone(),
            intent: None,
        },
        accept,
        accept_deletion,
    )
}

/// The change the store journalled for a reversal it made.
fn reversed_by(reversal: StoreResult<Option<ChangeCursor>>) -> ChangeCursor {
    reversal
        .expect("a reversal the store made")
        .expect("a journalled change")
}

fn refusal_code(error: &StoreError) -> Option<&str> {
    error.data.as_ref().and_then(|data| data["code"].as_str())
}

/// How many changes the journal of `document` holds.
fn journalled(service: &CollaborationService, document: &CollaborationDocumentId) -> usize {
    let mut count = 0;
    let mut after = None;
    loop {
        let page = service
            .history(document, after.as_ref(), None, NonZeroUsize::MAX)
            .expect("history");
        count += page.records.len();
        if !page.more {
            return count;
        }
        after = Some(page.through);
    }
}

// A reversal of an edit is journalled as a change by the principal that asked
// for it, and leaves the document as it stood before the edit. The reversal
// is asked for by a principal other than the one that made the edit.
#[test]
fn a_reversal_of_an_edit_leaves_the_document_as_it_stood_and_is_its_principals_change() {
    let service = service();
    write_note(&service, "a", "First.");
    let edit = set(&service, &note("a"), &writer(), "edit", ("body", "Second."));

    let reversal = reversed_by(revert(&service, &operator(), "undo", &edit));

    assert_eq!(body(&service, "a").as_deref(), Some("First."));
    let journalled = service.change(&reversal).expect("the reversal's change");
    assert_eq!(journalled.kind, ChangeKind::Committed);
    assert_eq!(journalled.actorid, operator().id);
    assert_ne!(reversal, edit);
}

// A reversal removes what its edit wrote and keeps what another principal
// wrote after the edit: the operator's sentence follows the writer's, and the
// reversal of the writer's edit leaves the operator's sentence in the note.
#[test]
fn a_reversal_of_an_edit_keeps_what_was_written_since() {
    let service = service();
    write_note(&service, "a", "Seeded.");
    let first = set(
        &service,
        &note("a"),
        &writer(),
        "first",
        ("body", "Seeded. First."),
    );
    set(
        &service,
        &note("a"),
        &operator(),
        "second",
        ("body", "Seeded. First. Second."),
    );

    reversed_by(revert(&service, &writer(), "undo", &first));

    assert_eq!(body(&service, "a").as_deref(), Some("Seeded. Second."));
}

// The change a reversal is journalled as is itself reversed, which leaves
// the document as the first edit left it.
#[test]
fn a_reversal_of_a_reversal_leaves_the_document_as_the_edit_left_it() {
    let service = service();
    write_note(&service, "a", "First.");
    let edit = set(&service, &note("a"), &writer(), "edit", ("body", "Second."));
    let undone = reversed_by(revert(&service, &writer(), "undo", &edit));

    reversed_by(revert(&service, &writer(), "redo", &undone));

    assert_eq!(body(&service, "a").as_deref(), Some("Second."));
}

// A reversal of a creation deletes the document, and the deletion is
// journalled as the principal's.
#[test]
fn a_reversal_of_a_creation_deletes_the_document() {
    let service = service();
    let creation = write_note(&service, "a", "First.");

    let reversal = reversed_by(revert(&service, &operator(), "undo", &creation));

    assert_eq!(body(&service, "a"), None);
    let journalled = service.change(&reversal).expect("the reversal's change");
    assert_eq!(journalled.kind, ChangeKind::Deleted);
    assert_eq!(journalled.actorid, operator().id);
}

// The deletion's validator judges the deletion the reversal of a creation
// makes, naming the document. A deletion the validator refuses leaves the
// document as the store holds it and journals nothing.
#[test]
fn the_deletion_validator_judges_the_reversal_of_a_creation() {
    let service = service();
    let creation = write_note(&service, "a", "First.");
    let length = journalled(&service, &note("a"));

    let refusal = service
        .revert(
            CollaborationRevert {
                change: creation,
                operation_id: "undo".to_owned(),
                actor: writer(),
                intent: None,
            },
            accept,
            |document| {
                Err::<(), _>(StoreError::invalid_request(format!(
                    "{} {}",
                    document.entity, document.resource_id
                )))
            },
        )
        .expect_err("a refusal");

    assert_eq!(refusal.message, format!("{} a", note("a").entity));
    assert_eq!(body(&service, "a").as_deref(), Some("First."));
    assert_eq!(journalled(&service, &note("a")), length);
}

// A reversal of a deletion restores the document the deletion removed: the
// document read after the restoration is the document read before the
// deletion, and each of its peers is bound to the principal it was bound to.
// The restoration is journalled as the principal's commit.
#[test]
fn a_reversal_of_a_deletion_restores_the_document_it_removed() {
    let service = service();
    write_note(&service, "a", "First.");
    set(
        &service,
        &note("a"),
        &operator(),
        "edit",
        ("body", "Second."),
    );
    let read = |service: &CollaborationService| {
        let read = service.read_document(&NOTE_PLAN, &note("a")).expect("read");
        read.expect("the note").document
    };
    let peers = |service: &CollaborationService| {
        let attribution = service.attribution(&note("a")).expect("attribution");
        attribution.expect("the note's attribution").peers
    };
    let (removed, bound) = (read(&service), peers(&service));
    let deleted = service.delete(&operator(), &note("a")).expect("delete");
    let deletion = deleted.expect("a removal").change.expect("its change");

    let reversal = reversed_by(revert(&service, &writer(), "undo", &deletion));

    assert_eq!(read(&service), removed);
    assert_eq!(peers(&service), bound);
    let journalled = service.change(&reversal).expect("the reversal's change");
    assert_eq!(journalled.kind, ChangeKind::Committed);
    assert_eq!(journalled.actorid, writer().id);
}

/// The deletion of the note `resource_id` by the writer, as the operation
/// `operation_id`, for the reason `intent`.
fn deletion(resource_id: &str, operation_id: &str, intent: &str) -> CollaborationDocumentDeletion {
    CollaborationDocumentDeletion {
        document: note(resource_id),
        operation_id: operation_id.to_owned(),
        actor: writer(),
        intent: Some(intent.to_owned()),
    }
}

// A deletion that names its operation is journalled as that operation, by its
// principal and with its intent, and the reversal of its change restores the
// document.
#[test]
fn a_deletion_is_journalled_as_the_operation_it_names() {
    let service = service();
    write_note(&service, "a", "First.");

    let deleted = service
        .delete_document(deletion("a", "remove", "tidy up"))
        .expect("delete")
        .expect("a removal");

    assert!(!deleted.duplicate);
    let change = deleted.change.expect("its change");
    let journalled = service.change(&change).expect("the deletion's change");
    assert_eq!(journalled.kind, ChangeKind::Deleted);
    assert_eq!(journalled.actorid, writer().id);
    assert_eq!(journalled.intent.as_deref(), Some("tidy up"));
    assert_eq!(journalled.data.operation_id.as_deref(), Some("remove"));
    assert_eq!(body(&service, "a"), None);
    reversed_by(revert(&service, &writer(), "undo", &change));
    assert_eq!(body(&service, "a").as_deref(), Some("First."));
}

// A retry of a deletion is answered as a duplicate, with the change the
// deletion journalled, and journals nothing more. A deletion under another
// operation finds no document to delete.
#[test]
fn a_retried_deletion_is_answered_as_a_duplicate() {
    let service = service();
    write_note(&service, "a", "First.");
    let first = service
        .delete_document(deletion("a", "remove", "tidy up"))
        .expect("delete")
        .expect("a removal");
    let changes = journalled(&service, &note("a"));

    let retried = service
        .delete_document(deletion("a", "remove", "tidy up"))
        .expect("retry")
        .expect("the first deletion");
    let other = service
        .delete_document(deletion("a", "remove-again", "tidy up"))
        .expect("another deletion");

    assert!(retried.duplicate);
    assert_eq!(retried.change, first.change);
    assert_eq!(other, None);
    assert_eq!(journalled(&service, &note("a")), changes);
}

// A deletion under a blank operation id is refused, and the document stays.
#[test]
fn a_deletion_under_a_blank_operation_id_is_refused() {
    let service = service();
    write_note(&service, "a", "First.");

    let refused = service
        .delete_document(deletion("a", " ", "tidy up"))
        .expect_err("refused");

    assert_eq!(
        refusal_code(&refused),
        Some("invalid_collaboration_operation_id")
    );
    assert_eq!(body(&service, "a").as_deref(), Some("First."));
}

// A deletion and its reversals alternate: the reversal of a restoration
// deletes the document again, and the reversal of that deletion restores it.
#[test]
fn a_restoration_is_reversed_and_restored_again() {
    let service = service();
    write_note(&service, "a", "First.");
    let deleted = service.delete(&writer(), &note("a")).expect("delete");
    let deletion = deleted.expect("a removal").change.expect("its change");
    let restoration = reversed_by(revert(&service, &writer(), "undo", &deletion));

    let again = reversed_by(revert(&service, &writer(), "redo", &restoration));
    assert_eq!(body(&service, "a"), None);

    reversed_by(revert(&service, &writer(), "undo-again", &again));
    assert_eq!(body(&service, "a").as_deref(), Some("First."));
}

// A restored document holds the history the deletion removed: an edit made
// before the deletion is reversed after the restoration.
#[test]
fn an_edit_made_before_a_deletion_is_reversed_after_the_restoration() {
    let service = service();
    write_note(&service, "a", "First.");
    let edit = set(&service, &note("a"), &writer(), "edit", ("body", "Second."));
    let deleted = service.delete(&writer(), &note("a")).expect("delete");
    let deletion = deleted.expect("a removal").change.expect("its change");
    reversed_by(revert(&service, &writer(), "restore", &deletion));

    reversed_by(revert(&service, &writer(), "undo", &edit));

    assert_eq!(body(&service, "a").as_deref(), Some("First."));
}

// Two successive edits of one note's body are reversed newest first, each
// by a reversal of its own. The note then reads as it did before the first
// of the two edits.
#[test]
fn reversals_of_successive_edits_of_one_document_leave_it_as_it_first_stood() {
    let service = service();
    write_note(&service, "a", "First.");
    let second = set(
        &service,
        &note("a"),
        &writer(),
        "second",
        ("body", "Second."),
    );
    let third = set(&service, &note("a"), &writer(), "third", ("body", "Third."));

    reversed_by(revert(&service, &writer(), "undo-third", &third));
    reversed_by(revert(&service, &writer(), "undo-second", &second));

    assert_eq!(body(&service, "a").as_deref(), Some("First."));
}

// A note's creation and an edit of the note are reversed newest first: the
// edit while the note is stored, then the creation, which deletes the note.
#[test]
fn a_creation_is_reversed_after_the_reversal_of_an_edit_it_preceded() {
    let service = service();
    let creation = write_note(&service, "a", "First.");
    let edit = set(&service, &note("a"), &writer(), "edit", ("body", "Second."));

    reversed_by(revert(&service, &writer(), "undo-edit", &edit));
    reversed_by(revert(&service, &writer(), "undo-creation", &creation));

    assert_eq!(body(&service, "a"), None);
}

// A reversal the store refuses changes nothing and is audited under the
// principal that asked. The deletion of a note cannot be reversed once
// another note is created under its id.
#[test]
fn a_refused_reversal_changes_nothing_and_is_audited() {
    let service = service();
    write_note(&service, "b", "Other.");
    let deleted = service.delete(&writer(), &note("b")).expect("delete");
    let deletion = deleted.expect("a removal").change.expect("its change");
    write_note(&service, "b", "Another note.");

    let refusal = revert(&service, &operator(), "undo", &deletion).expect_err("a refusal");

    assert_eq!(
        refusal_code(&refusal),
        Some("collaboration_change_irreversible")
    );
    assert_eq!(body(&service, "b").as_deref(), Some("Another note."));
    let audit = service
        .audit(&CollaborationAuditQuery {
            document: Some(note("b")),
            ..CollaborationAuditQuery::default()
        })
        .expect("audit");
    let refusals: Vec<_> = audit
        .iter()
        .filter_map(|record| match &record.event {
            CollaborationAuditEvent::Refusal { code, .. } => Some((&record.actor, code.as_str())),
            _ => None,
        })
        .collect();
    assert_eq!(
        refusals,
        [(&operator(), "collaboration_change_irreversible")]
    );
}

// A reversal is judged by field policy as a change by the principal that
// asks for it: an agent may not change a task's status, so its reversal of a
// person's change of the status is refused, and the status stays.
#[test]
fn a_reversal_is_judged_by_the_policy_of_the_principal_that_asks() {
    let service = service();
    let created = json!({ "task_id": "task-1", "status": "open", "etag": "" });
    create(&service, &task(), &writer(), created);
    let closed = set(&service, &task(), &writer(), "close", ("status", "done"));

    let refusal = revert(&service, &agent(), "undo", &closed).expect_err("a refusal");

    assert_eq!(
        refusal.data.as_ref().unwrap()["conflict_paths"],
        json!(["status"])
    );
    assert_eq!(held(&service, &task(), "status").as_deref(), Some("done"));
}

// A reversal is judged against the changes accepted since the change it
// reverses: a task's status takes no change over a change its writer has not
// read, so the reversal of the first change of the status is refused once
// another principal has changed the status again.
#[test]
fn a_reversal_over_a_later_change_is_judged_by_the_fields_conflict_policy() {
    let service = service();
    let created = json!({ "task_id": "task-1", "status": "open", "etag": "" });
    create(&service, &task(), &writer(), created);
    let started = set(&service, &task(), &writer(), "start", ("status", "started"));
    set(&service, &task(), &operator(), "close", ("status", "done"));

    let refusal = revert(&service, &writer(), "undo", &started).expect_err("a refusal");

    assert_eq!(
        refusal.data.as_ref().unwrap()["conflict_paths"],
        json!(["status"])
    );
    assert_eq!(held(&service, &task(), "status").as_deref(), Some("done"));
}

// The validator judges the document a reversal would leave, with the
// document the store holds. A document the validator refuses is not
// committed.
#[test]
fn the_validator_judges_the_document_a_reversal_would_leave() {
    let service = service();
    write_note(&service, "a", "First.");
    let edit = set(&service, &note("a"), &writer(), "edit", ("body", "Second."));

    let refusal = service
        .revert(
            CollaborationRevert {
                change: edit,
                operation_id: "undo".to_owned(),
                actor: writer(),
                intent: None,
            },
            |candidate| {
                let judged = (
                    candidate.accepted.map(|held| held["body"].clone()),
                    candidate.document["body"].clone(),
                );
                Err::<(), _>(StoreError::invalid_request(format!("{judged:?}")))
            },
            accept_deletion,
        )
        .expect_err("a refusal");

    let judged = (Some(json!("Second.")), json!("First."));
    assert_eq!(refusal.message, format!("{judged:?}"));
    assert_eq!(body(&service, "a").as_deref(), Some("Second."));
}

// A reversal sent again under its operation id is answered with the change
// the first was journalled as, and journals nothing more: for an edit, a
// creation and a deletion.
#[test]
fn a_retried_reversal_is_answered_with_the_change_the_first_made() {
    let service = service();
    write_note(&service, "a", "First.");
    let creation = write_note(&service, "b", "Other.");
    write_note(&service, "c", "Third.");
    let edit = set(&service, &note("a"), &writer(), "edit", ("body", "Second."));
    let deleted = service.delete(&writer(), &note("c")).expect("delete");
    let deletion = deleted.expect("a removal").change.expect("its change");
    let changes = [&edit, &creation, &deletion];
    let notes = [note("a"), note("b"), note("c")];
    let lengths = |service: &CollaborationService| notes.clone().map(|n| journalled(service, &n));
    let reverse = |service: &CollaborationService| {
        changes.map(|change| revert(service, &writer(), "undo", change).expect("a reversal"))
    };

    let first = reverse(&service);
    let journal = lengths(&service);
    let retried = reverse(&service);

    assert!(first.iter().all(Option::is_some));
    assert_eq!(retried, first);
    assert_eq!(lengths(&service), journal);
}

// A reversal of a deletion another reversal has already reversed changes
// nothing, and names no change.
#[test]
fn a_reversal_of_a_deletion_already_reversed_changes_nothing() {
    let service = service();
    write_note(&service, "a", "First.");
    let deleted = service.delete(&writer(), &note("a")).expect("delete");
    let deletion = deleted.expect("a removal").change.expect("its change");
    reversed_by(revert(&service, &writer(), "undo", &deletion));
    let journal = journalled(&service, &note("a"));

    let reversal = revert(&service, &operator(), "undo-too", &deletion);

    assert!(matches!(reversal, Ok(None)));
    assert_eq!(journalled(&service, &note("a")), journal);
}

// A reversal of a creation whose document is already deleted changes
// nothing, and names no change.
#[test]
fn a_reversal_of_a_creation_already_deleted_changes_nothing() {
    let service = service();
    let creation = write_note(&service, "a", "First.");
    service.delete(&operator(), &note("a")).expect("delete");

    let reversal = revert(&service, &writer(), "undo", &creation);

    assert!(matches!(reversal, Ok(None)));
}

// A tombstone that keeps nothing of the document its deletion removed, as a
// store wrote one before deletions kept their documents, is read, and its
// deletion is not reversed. The test removes what the tombstone keeps, as a
// writer outside the service would.
#[test]
fn a_deletion_that_kept_nothing_of_its_document_is_not_reversed() {
    let storage = MemoryStorage::default();
    let service = over(&storage);
    write_note(&service, "a", "First.");
    let deleted = service.delete(&writer(), &note("a")).expect("delete");
    let deletion = deleted.expect("a removal").change.expect("its change");
    rewrite(&storage, "a", |bytes| {
        let mut tombstone: Value = serde_json::from_slice(bytes).expect("a tombstone");
        let kept = tombstone
            .as_object_mut()
            .expect("an object")
            .remove("removed");
        assert!(
            kept.is_some(),
            "the tombstone keeps what its deletion removed"
        );
        serde_json::to_vec(&tombstone).expect("a tombstone")
    });

    let refusal = revert(&over(&storage), &writer(), "undo", &deletion).expect_err("a refusal");

    assert_eq!(
        refusal_code(&refusal),
        Some("collaboration_change_irreversible")
    );
    assert_eq!(body(&service, "a"), None);
}

// A reversal names its own store's changes: a cursor of another store is
// refused.
#[test]
fn a_change_of_another_store_is_not_reversed() {
    let service = service();
    write_note(&service, "a", "First.");
    let edit = set(&service, &note("a"), &writer(), "edit", ("body", "Second."));
    let elsewhere = ChangeCursor {
        store: "another".to_owned(),
        ..edit
    };

    let reversal = revert(&service, &writer(), "undo", &elsewhere);

    assert!(reversal.is_err());
    assert_eq!(body(&service, "a").as_deref(), Some("Second."));
}
