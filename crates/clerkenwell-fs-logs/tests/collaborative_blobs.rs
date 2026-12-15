//! Blobs kept for a collaborative document: a put comes before the commit
//! that names the blob, and a blob a document's store names in no state is
//! one the blob store lists and the store's report does not give.

use std::num::NonZeroU32;
use std::sync::Arc;
use std::time::Duration;

use clerkenwell_events::{ActorKind, Principal};
use clerkenwell_fs_kernel::clock::Moment;
use clerkenwell_fs_kernel::leases::{LeaseHolder, Leases, MemoryLeases};
use clerkenwell_fs_kernel::DocumentId;
use clerkenwell_fs_logs::{BlobKind, BlobKinds, BlobRef, BlobStore, MemoryBlobStore};
use clerkenwell_schema::{
    GeneratedCollaborationConflict, GeneratedCollaborationEntitySpec,
    GeneratedCollaborationFieldSpec, GeneratedCollaborationStorageKind,
    GeneratedCollaborationValueCodec,
};
use clerkenwell_store::testing::MemoryStorage;
use clerkenwell_store::{
    BlobNaming, CollaborationCandidate, CollaborationDocumentCreation, CollaborationDocumentId,
    CollaborationService, CommitPolicy, NamedBlob, PeerKey, ProposalPolicy, StoreResult,
};
use serde_json::json;

/// A scalar field of the note in the `note` container.
const fn scalar(
    path: &'static str,
    codec: GeneratedCollaborationValueCodec,
    required: bool,
) -> GeneratedCollaborationFieldSpec {
    GeneratedCollaborationFieldSpec {
        path,
        storage_kind: GeneratedCollaborationStorageKind::Scalar,
        container: Some("note"),
        container_template: None,
        key: Some(path),
        identity_path: None,
        identity_variable: None,
        order_container: None,
        item_container_template: None,
        metadata_container: None,
        metadata_container_template: None,
        metadata_key: None,
        codec,
        value_schema: None,
        rich_text: None,
        required,
        required_in_parent: required,
        conflict: GeneratedCollaborationConflict::LastWriterWins,
        writers: &[],
    }
}

/// A note whose optional `cover` names a blob.
static NOTE_FIELDS: &[GeneratedCollaborationFieldSpec] = &[
    scalar("note_id", GeneratedCollaborationValueCodec::String, true),
    scalar("cover", GeneratedCollaborationValueCodec::BlobRef, false),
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

const POLICY: CommitPolicy = CommitPolicy {
    retained_operations: 8,
    attempts: match NonZeroU32::new(8) {
        Some(attempts) => attempts,
        None => panic!("attempts are non-zero"),
    },
    backoff: Duration::from_millis(2),
    proposals: ProposalPolicy::WhenHumanPresent,
};

fn accept(_: &CollaborationCandidate<'_>) -> StoreResult<()> {
    Ok(())
}

// A blob put for a collaborative document before the commit that names it is
// kept under the document and read back there. A blob put and never named is
// in the blob store's list of the document's blobs and absent from the
// store's report, so a caller finds it by the difference of the two.
#[test]
fn a_blob_put_and_never_named_is_listed_and_absent_from_the_report() {
    let leases = Arc::new(MemoryLeases::new(Duration::from_secs(60), || {
        Moment::ORIGIN
    }));
    let blobs = MemoryBlobStore::new(
        leases.clone(),
        BlobKinds::new([BlobKind::new("picture", "png").expect("a kind")]).expect("kinds"),
    );
    let service = CollaborationService::new(
        MemoryStorage::default(),
        PLANS,
        POLICY,
        PeerKey::new([7; 32]).expect("a key of 32 bytes"),
        clerkenwell_store::WallClock::new(|| std::time::UNIX_EPOCH),
        "notes",
    );
    let blob_document = DocumentId::new("Note", "note-1");
    let lease = leases
        .acquire(&blob_document, &LeaseHolder::new("notes"))
        .expect("a lease")
        .expect("the test is the one holder");

    let cover = blobs.put(&lease, "picture", b"cover").expect("a put");
    let unnamed = blobs.put(&lease, "picture", b"draft").expect("a put");
    let creation = CollaborationDocumentCreation {
        document: CollaborationDocumentId::new("Note", "note-1"),
        operation_id: "create".to_owned(),
        created: json!({ "note_id": "note-1", "cover": cover.to_string() }),
        actor: Principal::new("writer", ActorKind::Human),
        intent: None,
    };
    let made: StoreResult<_> = service.create(&NOTE_PLAN, creation, accept);
    made.expect("a creation");

    let listed = blobs
        .list(&blob_document, None, usize::MAX)
        .expect("a list");
    let reported = service.named_blobs(None, usize::MAX).expect("a report");
    let named: Vec<&BlobRef> = reported.iter().map(|named| &named.blob).collect();

    assert_eq!(
        blobs
            .get(&blob_document, &cover)
            .expect("a read")
            .as_deref(),
        Some(&b"cover"[..])
    );
    assert!(
        listed.contains(&cover) && listed.contains(&unnamed),
        "{listed:?}"
    );
    assert_eq!(
        reported,
        [NamedBlob {
            document: CollaborationDocumentId::new("Note", "note-1"),
            blob: cover.clone(),
            naming: BlobNaming::Accepted,
        }]
    );
    assert_eq!(
        listed
            .iter()
            .filter(|blob| !named.contains(blob))
            .collect::<Vec<_>>(),
        [&unnamed]
    );
}
