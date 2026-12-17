//! The comparison of a store with a copy of it, and the merge of the copy
//! into the store, over storages an adapter keeps: each rule as a test an
//! adapter runs through
//! [`collaboration_merge_conformance!`](crate::collaboration_merge_conformance).
//! The store and its copy are each kept in a storage of its own.

use std::num::{NonZeroU32, NonZeroUsize};
use std::sync::Arc;
use std::time::Duration;

use clerkenwell_doc::CollaborationReplica;
use clerkenwell_events::{ActorKind, ChangeEvent, Principal};
use clerkenwell_schema::{
    CollaborationExchangeMode, GeneratedCollaborationConflict, GeneratedCollaborationEntitySpec,
    GeneratedCollaborationFieldSpec, GeneratedCollaborationStorageKind,
    GeneratedCollaborationValueCodec, GeneratedWriterConflict, GeneratedWriterPolicy,
};
use serde_json::{json, Value};

use super::Harness;
use crate::{
    CollaborationCandidate, CollaborationDocumentCreation, CollaborationDocumentEdit,
    CollaborationDocumentId, CollaborationImportRequest, CollaborationService,
    CollaborationStoragePort, CommitPolicy, DifferingDocument, DocumentDifference, HeldDocument,
    ImportFence, MergeReport, NewerChanges, PeerBlock, PeerKey, ProposalPolicy, StoreError,
    StoreResult, Unmerged,
};

const fn field(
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

/// A note whose body writers merge.
static NOTE_FIELDS: &[GeneratedCollaborationFieldSpec] = &[
    field(
        "note_id",
        GeneratedCollaborationStorageKind::Scalar,
        Some("note"),
        Some("note_id"),
        GeneratedCollaborationConflict::Immutable,
    ),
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

/// A task whose status an agent may not change over a change it has not
/// read, and any other writer may, and whose title any writer may change.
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
            conflict: GeneratedWriterPolicy::Conflict(GeneratedCollaborationConflict::Explicit),
        }],
        ..field(
            "status",
            GeneratedCollaborationStorageKind::Scalar,
            Some("task"),
            Some("status"),
            GeneratedCollaborationConflict::LastWriterWins,
        )
    },
    field(
        "title",
        GeneratedCollaborationStorageKind::Scalar,
        Some("task"),
        Some("title"),
        GeneratedCollaborationConflict::LastWriterWins,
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
static PLANS: &[GeneratedCollaborationEntitySpec] = &[NOTE_PLAN, TASK_PLAN];

/// A storage the harness built, which the rules' services and reads share.
pub(super) type Port = Arc<dyn CollaborationStoragePort>;

pub(super) fn port(harness: &dyn Harness) -> Port {
    Arc::from(harness.storage())
}

/// The commit policy the rules' stores commit under.
const POLICY: CommitPolicy = CommitPolicy {
    retained_operations: 8,
    attempts: match NonZeroU32::new(8) {
        Some(attempts) => attempts,
        None => panic!("attempts are non-zero"),
    },
    backoff: Duration::from_millis(2),
    proposals: ProposalPolicy::WhenHumanPresent,
};

/// The store of notes and tasks `port` keeps.
pub(super) fn service(port: &Port) -> CollaborationService {
    CollaborationService::within(
        port.clone(),
        PLANS,
        POLICY,
        PeerKey::new([7; 32]).expect("a key of 32 bytes"),
        crate::WallClock::new(|| std::time::UNIX_EPOCH),
        crate::Shared::default(),
        "desk".to_owned(),
    )
}

/// The principal that writes in the store.
pub(super) fn writer() -> Principal {
    Principal::new("writer", ActorKind::Human)
}

pub(super) fn note(resource_id: &str) -> CollaborationDocumentId {
    CollaborationDocumentId::new("Note", resource_id)
}

/// An import of `update`, made from `base` by `actor` under `block`.
fn request(
    document: &CollaborationDocumentId,
    actor: &Principal,
    block: &PeerBlock,
    operation_id: &str,
    base: &str,
    update: String,
) -> CollaborationImportRequest {
    CollaborationImportRequest {
        document: document.clone(),
        schema_version: TASK_PLAN.schema_version,
        operation_id: operation_id.to_owned(),
        exchange_mode: CollaborationExchangeMode::Incremental,
        base_frontier_base64: base.to_owned(),
        update_base64: update,
        fence: ImportFence::Frontier,
        actor: actor.clone(),
        peer_nonces: vec![block.nonce.clone()],
        intent: None,
    }
}

/// A store in a storage the harness built, and a copy of it in another.
struct Pair {
    store: Port,
    copy: Port,
}

impl Pair {
    /// A store holding the notes `notes`, each created by the writer, and a
    /// copy of it.
    fn of(harness: &dyn Harness, notes: &[&str]) -> Self {
        let pair = Self {
            store: port(harness),
            copy: port(harness),
        };
        let store = service(&pair.store);
        for resource_id in notes {
            write_note(&store, resource_id, "Seeded.");
        }
        pair.copied();
        pair
    }

    /// Brings the copy to what the store holds.
    fn copied(&self) {
        service(&self.store)
            .copy_to(self.copy.as_ref(), None)
            .expect("a copy");
    }

    fn compare(&self) -> Vec<DifferingDocument> {
        service(&self.store)
            .compare(self.copy.as_ref())
            .expect("a comparison")
    }

    /// Merges the copy into the store as the merger, accepting every
    /// document the merge leaves.
    fn merge(&self) -> MergeReport<StoreError> {
        service(&self.store)
            .merge(self.copy.as_ref(), &merger(), accept)
            .expect("a merge")
    }

    /// The digest of each side's storage.
    fn digests(&self) -> (String, String) {
        (
            service(&self.store).digest_of_storage().expect("a digest"),
            service(&self.copy).digest_of_storage().expect("a digest"),
        )
    }
}

/// The principal that writes in the copy.
pub(super) fn editor() -> Principal {
    Principal::new("editor", ActorKind::Human)
}

fn agent() -> Principal {
    Principal::new("planner", ActorKind::Agent)
}

/// The principal that merges.
fn merger() -> Principal {
    Principal::new("merger", ActorKind::Human)
}

fn accept(_: &CollaborationDocumentId, _: &CollaborationCandidate<'_>) -> StoreResult<()> {
    Ok(())
}

fn plan(document: &CollaborationDocumentId) -> &'static GeneratedCollaborationEntitySpec {
    PLANS
        .iter()
        .find(|plan| plan.name == document.entity)
        .expect("a plan of the entity")
}

fn task() -> CollaborationDocumentId {
    CollaborationDocumentId::new("Task", "task-1")
}

fn create(
    service: &CollaborationService,
    document: &CollaborationDocumentId,
    actor: &Principal,
    created: Value,
) {
    let creation = CollaborationDocumentCreation {
        document: document.clone(),
        operation_id: "create".to_owned(),
        created,
        actor: actor.clone(),
        intent: None,
    };
    let made: StoreResult<_> = service.create(plan(document), creation, |_| Ok(()));
    made.expect("a creation");
}

/// Creates the note `resource_id` holding `body`, as the writer.
pub(super) fn write_note(service: &CollaborationService, resource_id: &str, body: &str) {
    let created = json!({ "note_id": resource_id, "body": body, "etag": "" });
    create(service, &note(resource_id), &writer(), created);
}

/// Sets `member` of the document the store holds to `value`, as `actor`.
pub(super) fn set(
    service: &CollaborationService,
    document: &CollaborationDocumentId,
    actor: &Principal,
    operation_id: &str,
    (member, value): (&str, &str),
) {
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
    let made: StoreResult<_> = service.edit(plan(document), edit, |_| Ok(()));
    made.expect("an edit");
}

/// The value of `member` in the document the store holds, or `None` when the
/// store holds no such document.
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

/// The journal of `document`'s incarnation the store holds.
pub(super) fn history(
    service: &CollaborationService,
    document: &CollaborationDocumentId,
) -> Vec<ChangeEvent> {
    service
        .history(document, None, None, NonZeroUsize::MAX)
        .expect("a history")
        .records
}

/// The envelope `storage` keeps of `document`.
pub(super) fn kept(storage: &Port, document: &CollaborationDocumentId) -> Option<Vec<u8>> {
    let port = storage.as_ref();
    port.read(&port.source(document))
        .expect("a read")
        .map(|kept| kept.bytes)
}

/// Keeps in `copy` the envelope `elsewhere` keeps of `document`, without the
/// journal blocks it names: a sync service that has delivered the envelope
/// and not yet its journal leaves the copy so.
pub(super) fn deliver_envelope_alone(
    copy: &Port,
    elsewhere: &Port,
    document: &CollaborationDocumentId,
) {
    let bytes = kept(elsewhere, document).expect("an envelope");
    let port = copy.as_ref();
    let version = port
        .read(&port.source(document))
        .expect("a read")
        .map(|kept| kept.version);
    port.compare_and_swap(document, version.as_deref(), &bytes, &[])
        .expect("a swap")
        .expect("a swap over the version just read is kept");
}

/// The difference reported for `resource_id`'s note.
fn difference<'a>(differing: &'a [DifferingDocument], resource_id: &str) -> &'a DocumentDifference {
    &differing
        .iter()
        .find(|differing| differing.document == note(resource_id))
        .unwrap_or_else(|| panic!("{resource_id} is reported"))
        .difference
}

fn live(incarnation: &str) -> HeldDocument {
    HeldDocument::Live {
        incarnation: incarnation.to_owned(),
    }
}

/// The incarnation the store holds `document` in.
fn incarnation(service: &CollaborationService, document: &CollaborationDocumentId) -> String {
    history(service, document)
        .last()
        .expect("a change")
        .data
        .incarnation
        .clone()
}

/// A store compared with a copy that neither side has changed since the copy
/// was made reports no document.
pub fn a_store_and_an_unchanged_copy_differ_in_nothing(harness: &dyn Harness) {
    let pair = Pair::of(harness, &["a", "b"]);
    assert_eq!(pair.compare(), Vec::new());
}

/// Each document a commit changed after the copy is reported with the side
/// that holds changes the other lacks: the store for a note only the store
/// edited, the copy for a note only the copy edited, and both for a note each
/// edited.
pub fn a_changed_document_is_reported_with_the_side_that_holds_changes_the_other_lacks(
    harness: &dyn Harness,
) {
    let pair = Pair::of(harness, &["a", "b", "c", "d"]);
    let (store, copy) = (service(&pair.store), service(&pair.copy));
    set(&store, &note("a"), &writer(), "store-a", ("body", "Store."));
    set(&copy, &note("b"), &editor(), "copy-b", ("body", "Copy."));
    set(&store, &note("c"), &writer(), "store-c", ("body", "Store."));
    set(&copy, &note("c"), &editor(), "copy-c", ("body", "Copy."));

    let differing = pair.compare();

    assert_eq!(differing.len(), 3, "{differing:?}");
    for (resource_id, newer) in [
        ("a", NewerChanges::Store),
        ("b", NewerChanges::Copy),
        ("c", NewerChanges::Both),
    ] {
        let incarnation = incarnation(&store, &note(resource_id));
        let expected = DocumentDifference::Held {
            store: live(&incarnation),
            copy: live(&incarnation),
            newer,
        };
        assert_eq!(
            *difference(&differing, resource_id),
            expected,
            "{resource_id}"
        );
    }
}

/// A note created in the copy alone, one created in the store alone, one the
/// store deleted, and one the copy deleted and created again while the store
/// edited it are each reported as each side holds them. The note made again
/// is in another incarnation in the copy, and each side holds changes the
/// other lacks.
pub fn documents_created_deleted_or_made_again_on_one_side_are_reported_as_each_side_holds_them(
    harness: &dyn Harness,
) {
    let pair = Pair::of(harness, &["b", "d"]);
    let (store, copy) = (service(&pair.store), service(&pair.copy));
    write_note(&copy, "x", "Copy alone.");
    write_note(&store, "y", "Store alone.");
    let (b, d) = (
        incarnation(&store, &note("b")),
        incarnation(&store, &note("d")),
    );
    store.delete(&writer(), &note("b")).expect("a deletion");
    copy.delete(&editor(), &note("d")).expect("a deletion");
    write_note(&copy, "d", "Made again.");
    set(&store, &note("d"), &writer(), "store-d", ("body", "Store."));

    let differing = pair.compare();

    let x = incarnation(&copy, &note("x"));
    let y = incarnation(&store, &note("y"));
    let again = incarnation(&copy, &note("d"));
    assert_ne!(again, d);
    let expected = [
        (
            "b",
            HeldDocument::Deleted {
                incarnation: b.clone(),
            },
            live(&b),
            NewerChanges::Store,
        ),
        ("d", live(&d), live(&again), NewerChanges::Both),
        ("x", HeldDocument::Absent, live(&x), NewerChanges::Copy),
        ("y", live(&y), HeldDocument::Absent, NewerChanges::Store),
    ];
    assert_eq!(differing.len(), expected.len(), "{differing:?}");
    for (resource_id, store, copy, newer) in expected {
        assert_eq!(
            *difference(&differing, resource_id),
            DocumentDifference::Held { store, copy, newer },
            "{resource_id}"
        );
    }
}

/// A copy whose envelope of a note names a journal block the copy lacks, as a
/// sync service that has delivered the envelope and not its journal leaves
/// it, reports the note as one the copy cannot give whole. The envelope comes
/// from a second copy of the store, which edited the note and so staged a
/// block the first copy never received.
pub fn a_copy_missing_a_journal_block_its_envelope_names_is_reported_unreadable(
    harness: &dyn Harness,
) {
    let pair = Pair::of(harness, &["a"]);
    let elsewhere = port(harness);
    service(&pair.store)
        .copy_to(elsewhere.as_ref(), None)
        .expect("a copy");
    set(
        &service(&elsewhere),
        &note("a"),
        &editor(),
        "elsewhere",
        ("body", "Elsewhere."),
    );
    deliver_envelope_alone(&pair.copy, &elsewhere, &note("a"));

    assert_eq!(
        *difference(&pair.compare(), "a"),
        DocumentDifference::Unreadable
    );
}

/// A comparison writes to neither side: the digest of each side's storage is
/// the same after the comparison as before it. Both sides hold changes the
/// other lacks.
pub fn a_comparison_changes_neither_side(harness: &dyn Harness) {
    let pair = Pair::of(harness, &["a", "b"]);
    set(
        &service(&pair.store),
        &note("a"),
        &writer(),
        "store",
        ("body", "Store."),
    );
    set(
        &service(&pair.copy),
        &note("a"),
        &editor(),
        "copy",
        ("body", "Copy."),
    );
    write_note(&service(&pair.copy), "c", "Copy alone.");
    let before = pair.digests();

    pair.compare();

    assert_eq!(pair.digests(), before);
}

/// A note the store and the copy each edited after the copy holds both edits
/// once merged: the store's text before the seed and the copy's after it.
/// The note's history in the store names the store's writer for the store's
/// edit and the copy's editor for the copy's.
pub fn a_document_both_sides_changed_holds_both_changes_and_the_principal_of_each(
    harness: &dyn Harness,
) {
    let pair = Pair::of(harness, &["a"]);
    let (store, copy) = (service(&pair.store), service(&pair.copy));
    set(
        &store,
        &note("a"),
        &writer(),
        "store",
        ("body", "Store. Seeded."),
    );
    set(
        &copy,
        &note("a"),
        &editor(),
        "copy",
        ("body", "Seeded. Copy."),
    );

    let report = pair.merge();

    assert_eq!(report.unmerged.len(), 0, "{report:?}");
    assert_eq!(
        held(&store, &note("a"), "body").as_deref(),
        Some("Store. Seeded. Copy.")
    );
    let made_by = |operation_id: &str| {
        history(&store, &note("a"))
            .into_iter()
            .find(|event| event.data.operation_id.as_deref() == Some(operation_id))
            .map(|event| event.actorid)
    };
    assert_eq!(made_by("store").as_deref(), Some("writer"));
    assert_eq!(made_by("copy").as_deref(), Some("editor"));
}

/// A status a person changed in the store and an agent changed in the copy
/// holds, once merged, what the status's policy gives a person and an agent
/// who change it concurrently. The test finds that value in a third store, in
/// which the person's change is committed and the agent's change, made from
/// the task as it stood before the person's, is then imported: the store
/// refuses the agent's change, and the status holds the person's value. The
/// task's history in the merged store names the agent's change.
pub fn a_member_a_person_and_an_agent_changed_apart_holds_what_concurrent_writers_leave(
    harness: &dyn Harness,
) {
    let concurrent = service(&port(harness));
    let created = json!({ "task_id": "task-1", "status": "open", "title": "Task", "etag": "" });
    create(&concurrent, &task(), &writer(), created.clone());
    let base = concurrent
        .authoring_state(&TASK_PLAN, &task(), None)
        .expect("an authoring state");
    set(
        &concurrent,
        &task(),
        &writer(),
        "person",
        ("status", "done"),
    );
    let mut replica = CollaborationReplica::from_versioned_update_base64(
        &TASK_PLAN,
        base.schema_version,
        &base.update_base64,
    )
    .expect("a replica");
    let block = concurrent.allocate_peers(&agent(), &task());
    replica.set_peer(block.base).expect("an allocated peer");
    let mut edited = replica.materialized_document("agent").expect("a document");
    edited["status"] = Value::from("blocked");
    replica.replace_document(&edited).expect("an edit");
    let update = replica
        .export_incremental_update_base64(&base.accepted_frontier_base64)
        .expect("an update");
    let imported = concurrent.import(
        &TASK_PLAN,
        request(
            &task(),
            &agent(),
            &block,
            "agent",
            &base.accepted_frontier_base64,
            update,
        ),
        |_| Ok::<(), StoreError>(()),
    );
    assert!(imported.is_err(), "the agent's change is refused");
    let expected = held(&concurrent, &task(), "status");

    let pair = Pair::of(harness, &[]);
    let (store, copy) = (service(&pair.store), service(&pair.copy));
    create(&store, &task(), &writer(), created);
    pair.copied();
    set(&store, &task(), &writer(), "person", ("status", "done"));
    set(&copy, &task(), &agent(), "agent", ("status", "blocked"));

    let report = pair.merge();

    assert_eq!(report.unmerged.len(), 0, "{report:?}");
    assert_eq!(held(&store, &task(), "status"), expected);
    let actors: Vec<String> = history(&store, &task())
        .into_iter()
        .map(|event| event.actorid)
        .collect();
    assert!(actors.contains(&"planner".to_owned()), "{actors:?}");
}

/// A change of the copy's that the store would refuse from a concurrent writer
/// is journalled in the store as the copy's, and then reversed by the merger.
/// The person changes the status in the store. In the copy the agent changes
/// the title three times and then the status, so the agent's status change
/// follows more operations than the person's and is the value the two
/// concurrent changes leave until the merge reverses it.
pub fn a_change_the_store_would_refuse_is_journalled_and_then_reversed_by_the_merger(
    harness: &dyn Harness,
) {
    let pair = Pair::of(harness, &[]);
    let (store, copy) = (service(&pair.store), service(&pair.copy));
    let created = json!({ "task_id": "task-1", "status": "open", "title": "Task", "etag": "" });
    create(&store, &task(), &writer(), created);
    pair.copied();
    set(&store, &task(), &writer(), "person", ("status", "done"));
    for (operation_id, title) in [("t1", "One"), ("t2", "Two"), ("t3", "Three")] {
        set(&copy, &task(), &agent(), operation_id, ("title", title));
    }
    set(&copy, &task(), &agent(), "agent", ("status", "blocked"));

    let report = pair.merge();

    assert_eq!(report.unmerged.len(), 0, "{report:?}");
    assert_eq!(held(&store, &task(), "status").as_deref(), Some("done"));
    assert_eq!(held(&store, &task(), "title").as_deref(), Some("Three"));
    let journalled: Vec<(String, Option<String>)> = history(&store, &task())
        .into_iter()
        .map(|event| (event.actorid, event.data.operation_id))
        .collect();
    let agent_at = journalled
        .iter()
        .position(|(actor, operation)| actor == "planner" && operation.as_deref() == Some("agent"))
        .unwrap_or_else(|| panic!("{journalled:?}"));
    assert_eq!(
        journalled
            .get(agent_at + 1)
            .map(|(actor, _)| actor.as_str()),
        Some("merger"),
        "{journalled:?}"
    );
}

/// A note the copy created after the copy was made, and the store never held,
/// is held by the store after the merge, with the history the copy holds of
/// it.
pub fn a_document_the_copy_alone_holds_joins_the_store_with_its_history(harness: &dyn Harness) {
    let pair = Pair::of(harness, &["a"]);
    let (store, copy) = (service(&pair.store), service(&pair.copy));
    write_note(&copy, "x", "Copy alone.");
    set(
        &copy,
        &note("x"),
        &editor(),
        "copy",
        ("body", "Copy, edited."),
    );

    let report = pair.merge();

    assert_eq!(report.unmerged.len(), 0, "{report:?}");
    assert_eq!(
        held(&store, &note("x"), "body").as_deref(),
        Some("Copy, edited.")
    );
    assert_eq!(history(&store, &note("x")), history(&copy, &note("x")));
}

/// A note the store deleted after the copy was made, and the copy edited, is
/// held by the store after the merge, with the copy's edit.
pub fn a_document_the_store_deleted_and_the_copy_edited_is_held_with_the_edit(
    harness: &dyn Harness,
) {
    let pair = Pair::of(harness, &["a"]);
    let (store, copy) = (service(&pair.store), service(&pair.copy));
    store.delete(&writer(), &note("a")).expect("a deletion");
    set(&copy, &note("a"), &editor(), "copy", ("body", "Kept."));

    let report = pair.merge();

    assert_eq!(report.unmerged.len(), 0, "{report:?}");
    assert_eq!(held(&store, &note("a"), "body").as_deref(), Some("Kept."));
}

/// A note the copy deleted and created again while the store edited it, and
/// a note whose envelope in the copy names a journal block the copy lacks,
/// are reported, and the store keeps the envelope it held of each.
pub fn documents_the_merge_cannot_take_are_reported_and_left_as_the_store_holds_them(
    harness: &dyn Harness,
) {
    let pair = Pair::of(harness, &["a", "d"]);
    let (store, copy) = (service(&pair.store), service(&pair.copy));
    copy.delete(&editor(), &note("d")).expect("a deletion");
    write_note(&copy, "d", "Made again.");
    set(&store, &note("d"), &writer(), "store-d", ("body", "Store."));
    let elsewhere = port(harness);
    store.copy_to(elsewhere.as_ref(), None).expect("a copy");
    set(
        &service(&elsewhere),
        &note("a"),
        &editor(),
        "elsewhere",
        ("body", "Elsewhere."),
    );
    deliver_envelope_alone(&pair.copy, &elsewhere, &note("a"));
    let before = (kept(&pair.store, &note("a")), kept(&pair.store, &note("d")));

    let report = pair.merge();

    let reason = |resource_id: &str| {
        report
            .unmerged
            .iter()
            .find(|unmerged| unmerged.document == note(resource_id))
            .map(|unmerged| &unmerged.reason)
    };
    assert!(
        matches!(reason("a"), Some(Unmerged::Unreadable)),
        "{report:?}"
    );
    assert!(
        matches!(reason("d"), Some(Unmerged::Incarnation)),
        "{report:?}"
    );
    assert_eq!(report.merged.len(), 0, "{report:?}");
    assert_eq!(
        (kept(&pair.store, &note("a")), kept(&pair.store, &note("d"))),
        before
    );
}

/// A second merge of a copy already merged writes nothing to the store, and a
/// copy brought to the merged store by `copy_to` reports the store's digest.
/// The store and the copy each edited a note, and the copy created another.
pub fn a_second_merge_writes_nothing_and_a_copy_brought_to_the_merged_store_reports_its_digest(
    harness: &dyn Harness,
) {
    let pair = Pair::of(harness, &["a"]);
    let (store, copy) = (service(&pair.store), service(&pair.copy));
    set(
        &store,
        &note("a"),
        &writer(),
        "store",
        ("body", "Store. Seeded."),
    );
    set(
        &copy,
        &note("a"),
        &editor(),
        "copy",
        ("body", "Seeded. Copy."),
    );
    write_note(&copy, "x", "Copy alone.");
    pair.merge();
    let logged = store
        .change_log(None, NonZeroUsize::MAX)
        .expect("a change log")
        .len();

    let report = pair.merge();

    assert_eq!(report.merged.len(), 0, "{report:?}");
    assert_eq!(report.unmerged.len(), 0, "{report:?}");
    let after = store
        .change_log(None, NonZeroUsize::MAX)
        .expect("a change log")
        .len();
    assert_eq!(after, logged);
    pair.copied();
    let (ours, theirs) = pair.digests();
    assert_eq!(ours, theirs);
}
