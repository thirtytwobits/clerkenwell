//! The store reports each blob its documents name in a field of the
//! `blobRef` codec, and whether a document's accepted state names it or only
//! its history does.

mod support;

use clerkenwell_schema::{
    BlobRef, GeneratedCollaborationConflict, GeneratedCollaborationEntitySpec,
    GeneratedCollaborationFieldSpec, GeneratedCollaborationStorageKind,
    GeneratedCollaborationValueCodec,
};
use clerkenwell_store::testing::MemoryStorage;
use clerkenwell_store::{
    BlobNaming, CollaborationCandidate, CollaborationDocumentCreation, CollaborationDocumentEdit,
    CollaborationDocumentId, CollaborationService, NamedBlob, StoreErrorKind, StoreResult,
};
use serde_json::{json, Value};
use support::{field, key, writer, POLICY};

/// A note whose optional `cover` names a blob.
static NOTE_FIELDS: &[GeneratedCollaborationFieldSpec] = &[
    field(
        "note_id",
        GeneratedCollaborationStorageKind::Scalar,
        Some("note"),
        Some("note_id"),
        GeneratedCollaborationConflict::Immutable,
    ),
    GeneratedCollaborationFieldSpec {
        codec: GeneratedCollaborationValueCodec::BlobRef,
        required: false,
        required_in_parent: false,
        ..field(
            "cover",
            GeneratedCollaborationStorageKind::Scalar,
            Some("note"),
            Some("cover"),
            GeneratedCollaborationConflict::LastWriterWins,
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
static NOTE_PLAN: GeneratedCollaborationEntitySpec = GeneratedCollaborationEntitySpec {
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
static PLANS: &[GeneratedCollaborationEntitySpec] = &[NOTE_PLAN];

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

fn note(resource_id: &str) -> CollaborationDocumentId {
    CollaborationDocumentId::new("Note", resource_id)
}

/// The blob of the kind `picture` whose digest is `digit` 64 times.
fn picture(digit: &str) -> BlobRef {
    BlobRef::new("picture", digit.repeat(64)).expect("a blob")
}

/// The note `resource_id`, with `cover` when it has one.
fn document(resource_id: &str, cover: Option<&BlobRef>) -> Value {
    let mut note = json!({ "note_id": resource_id, "etag": "" });
    if let Some(cover) = cover {
        note["cover"] = json!(cover.to_string());
    }
    note
}

fn accept(_: &CollaborationCandidate<'_>) -> StoreResult<()> {
    Ok(())
}

/// Creates the note `resource_id` with `cover`, as the writer.
fn create(service: &CollaborationService, resource_id: &str, cover: Option<&BlobRef>) {
    let creation = CollaborationDocumentCreation {
        document: note(resource_id),
        operation_id: format!("create-{resource_id}"),
        created: document(resource_id, cover),
        actor: writer(),
        intent: None,
    };
    let made: StoreResult<_> = service.create(&NOTE_PLAN, creation, accept);
    made.expect("a creation");
}

/// Sets the cover of the note `resource_id` the store holds, as the writer.
fn cover(service: &CollaborationService, resource_id: &str, operation_id: &str, cover: &BlobRef) {
    let read = service
        .read_document(&NOTE_PLAN, &note(resource_id))
        .expect("read")
        .expect("the note");
    let mut edited = read.document;
    edited["cover"] = json!(cover.to_string());
    let edit = CollaborationDocumentEdit {
        document: note(resource_id),
        operation_id: operation_id.to_owned(),
        edited,
        etag: read.summary.etag,
        actor: writer(),
        intent: None,
    };
    let made: StoreResult<_> = service.edit(&NOTE_PLAN, edit, accept);
    made.expect("an edit");
}

fn named(resource_id: &str, blob: &BlobRef, naming: BlobNaming) -> NamedBlob {
    NamedBlob {
        document: note(resource_id),
        blob: blob.clone(),
        naming,
    }
}

/// Every blob the store's documents name, read in one page.
fn report(service: &CollaborationService) -> Vec<NamedBlob> {
    service.named_blobs(None, usize::MAX).expect("the report")
}

// After a note's cover moves from one blob to another, the report gives both:
// the second named by the note's accepted state, the first by its history
// alone.
#[test]
fn a_blob_a_field_moved_from_is_named_by_history_alone() {
    let service = service();
    create(&service, "note-1", Some(&picture("a")));

    cover(&service, "note-1", "move", &picture("b"));

    assert_eq!(
        report(&service),
        [
            named("note-1", &picture("a"), BlobNaming::History),
            named("note-1", &picture("b"), BlobNaming::Accepted),
        ]
    );
}

// A blob a note's accepted state names is named by the accepted state, even
// when the note's history names it too.
#[test]
fn a_blob_the_accepted_state_names_is_named_by_it() {
    let service = service();
    create(&service, "note-1", Some(&picture("a")));
    cover(&service, "note-1", "away", &picture("b"));

    cover(&service, "note-1", "back", &picture("a"));

    assert_eq!(
        report(&service),
        [
            named("note-1", &picture("a"), BlobNaming::Accepted),
            named("note-1", &picture("b"), BlobNaming::History),
        ]
    );
}

// The blobs a deleted note named are named by history alone, since the store
// can restore the note.
#[test]
fn a_deleted_documents_blobs_are_named_by_history_alone() {
    let service = service();
    create(&service, "note-1", Some(&picture("a")));

    service
        .delete(&writer(), &note("note-1"))
        .expect("a deletion")
        .expect("the store held the note");

    assert_eq!(
        report(&service),
        [named("note-1", &picture("a"), BlobNaming::History)]
    );
}

// A note created again after its deletion begins a new incarnation, and the
// store holds no operations of the earlier one, so a blob only the earlier
// incarnation named is named by none.
#[test]
fn a_blob_only_an_earlier_incarnation_named_is_named_by_none() {
    let service = service();
    create(&service, "note-1", Some(&picture("a")));
    service
        .delete(&writer(), &note("note-1"))
        .expect("a deletion")
        .expect("the store held the note");

    let creation = CollaborationDocumentCreation {
        document: note("note-1"),
        operation_id: "create-again".to_owned(),
        created: document("note-1", Some(&picture("b"))),
        actor: writer(),
        intent: None,
    };
    let made: StoreResult<_> = service.create(&NOTE_PLAN, creation, accept);
    made.expect("a creation");

    assert_eq!(
        report(&service),
        [named("note-1", &picture("b"), BlobNaming::Accepted)]
    );
}

// The report pages by document, then blob, after the document and blob it is
// given, and a note that names no blob adds nothing to it.
#[test]
fn the_report_pages_by_document_then_blob() {
    let service = service();
    create(&service, "note-1", Some(&picture("a")));
    cover(&service, "note-1", "move", &picture("b"));
    create(&service, "note-2", None);
    create(&service, "note-3", Some(&picture("c")));

    let first = service.named_blobs(None, 2).expect("a page");
    let last = &first.last().expect("a blob");
    let second = service
        .named_blobs(Some((&last.document, &last.blob)), 2)
        .expect("a page");

    assert_eq!(
        first,
        [
            named("note-1", &picture("a"), BlobNaming::History),
            named("note-1", &picture("b"), BlobNaming::Accepted),
        ]
    );
    assert_eq!(
        second,
        [named("note-3", &picture("c"), BlobNaming::Accepted)]
    );
}

// A page of none is refused as an invalid request.
#[test]
fn an_empty_page_is_invalid() {
    let service = service();

    let refused = service.named_blobs(None, 0).expect_err("refused");

    assert_eq!(refused.kind, StoreErrorKind::InvalidRequest);
}
