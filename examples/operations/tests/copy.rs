//! A store kept on one adapter is copied into storage on another. Among memory, files and a
//! SQLite database, a copy holds what the store holds and reports the store's digest.
use clerkenwell_events::{ActorKind, ChangeEvent, Principal};
use clerkenwell_example_operations::{
    model::GENERATED_COLLABORATION_SPECS, peer_key, task, validate, COMMIT_POLICY, TASK,
    TASKS_STORE,
};
use clerkenwell_fs_kernel::{
    collaboration_storage::FileCollaborationStorage, durability::WriteDurability, WallClock,
};
use clerkenwell_sqlite::{Database, SqliteCollaborationStorage};
use clerkenwell_store::testing::MemoryStorage;
use clerkenwell_store::{
    CollaborationAttribution, CollaborationDocumentEdit, CollaborationDocumentRead,
    CollaborationService, CollaborationStoragePort, Proposal, ProposalDraft,
};
use serde_json::{json, Value};
use std::num::NonZeroUsize;
use std::path::Path;

const ALL: NonZeroUsize = NonZeroUsize::MAX;

/// The tasks the tests below write.
const TASKS: [&str; 5] = ["a", "b", "c", "d", "e"];

#[derive(Debug, Clone, Copy)]
enum Adapter {
    Memory,
    Files,
    Sqlite,
}

/// A store on one adapter: its storage, and a service over the storage.
struct Store {
    storage: Box<dyn CollaborationStoragePort>,
    service: CollaborationService,
}

impl Store {
    /// A store on `adapter`, which keeps what it keeps in files under `at`.
    fn open(adapter: Adapter, at: &Path) -> Self {
        fn over(storage: impl CollaborationStoragePort + Clone + 'static) -> Store {
            Store {
                service: CollaborationService::new(
                    storage.clone(),
                    GENERATED_COLLABORATION_SPECS,
                    COMMIT_POLICY,
                    peer_key(),
                    clerkenwell_store::WallClock::new(|| std::time::UNIX_EPOCH),
                    TASKS_STORE,
                ),
                storage: Box::new(storage),
            }
        }
        std::fs::create_dir_all(at).unwrap();
        match adapter {
            Adapter::Memory => over(MemoryStorage::default()),
            Adapter::Files => over(
                FileCollaborationStorage::new(
                    &at.join("files"),
                    WriteDurability::System,
                    WallClock::new(|| std::time::UNIX_EPOCH),
                )
                .unwrap()
                .with_records_at(&at.join("records"))
                .unwrap(),
            ),
            Adapter::Sqlite => over(SqliteCollaborationStorage::new(
                Database::open(&at.join("store.sqlite"), WriteDurability::System).unwrap(),
            )),
        }
    }
}

fn operator() -> Principal {
    Principal::new("operator", ActorKind::Human)
}

fn create(service: &CollaborationService, id: &str) {
    let seed = json!({"task_id": id, "etag": "", "title": id, "notes": "", "status": "open"});
    service
        .bootstrap(TASK, &task(id), &seed, validate)
        .expect("a creation");
}

/// The task `id` as `service` holds it, and the task with its notes set to `notes`.
fn noted(
    service: &CollaborationService,
    id: &str,
    notes: &str,
) -> (CollaborationDocumentRead, Value) {
    let read = service
        .read_document(TASK, &task(id))
        .unwrap()
        .expect("the task");
    let mut edited = read.document.clone();
    edited["notes"] = json!(notes);
    (read, edited)
}

fn edit(service: &CollaborationService, id: &str, operation_id: &str, notes: &str) {
    let (read, edited) = noted(service, id, notes);
    let edit = CollaborationDocumentEdit {
        document: task(id),
        operation_id: operation_id.to_owned(),
        edited,
        etag: read.summary.etag,
        actor: operator(),
        intent: None,
    };
    service.edit(TASK, edit, validate).expect("an edit");
}

fn propose(service: &CollaborationService, id: &str, notes: &str) {
    let (read, edited) = noted(service, id, notes);
    let draft = ProposalDraft {
        base_frontier_base64: read.accepted_frontier_base64,
        edited,
        intent: None,
    };
    let proposer = Principal::new("assistant", ActorKind::Agent);
    service
        .propose(&task(id), &proposer, draft, validate)
        .expect("a proposal");
}

/// Four tasks, each created and then edited.
fn first_round(service: &CollaborationService) {
    for id in ["a", "b", "c", "d"] {
        create(service, id);
        edit(service, id, "first", "First round.");
    }
}

/// A task changed, one created, one deleted and created again, one deleted, and one with a
/// proposal opened on it.
fn second_round(service: &CollaborationService) {
    edit(service, "a", "second", "Second round.");
    create(service, "e");
    service.delete(&operator(), &task("b")).expect("a deletion");
    create(service, "b");
    service.delete(&operator(), &task("c")).expect("a deletion");
    propose(service, "d", "Proposed.");
}

/// What a store holds for one task: its stored envelope, and what a service reads from the
/// envelope and from the journal blocks the envelope names.
#[derive(Debug, PartialEq)]
struct Held {
    envelope: Option<Vec<u8>>,
    read: Option<CollaborationDocumentRead>,
    attribution: Option<CollaborationAttribution>,
    history: Option<Vec<ChangeEvent>>,
    proposals: Option<Vec<Proposal>>,
}

fn held(store: &Store, id: &str) -> Held {
    let (storage, service, document) = (&store.storage, &store.service, task(id));
    let envelope = storage.read(&storage.source(&document)).unwrap();
    let history = service.history(&document, None, None, ALL);
    Held {
        envelope: envelope.map(|stored| stored.bytes),
        read: service.read_document(TASK, &document).unwrap(),
        attribution: service.attribution(&document).unwrap(),
        history: history.ok().map(|page| page.records),
        proposals: service.proposals(&document).ok(),
    }
}

/// Requires `copy` to hold what `origin` holds for every task, and to report `origin`'s digest,
/// both as its service keeps the digest and as the service computes it from storage.
fn assert_same(origin: &Store, copy: &Store, what: &str) {
    for id in TASKS {
        assert_eq!(held(origin, id), held(copy, id), "{what}: {id}");
    }
    let digest = origin.service.digest_of_storage().expect("a digest");
    assert_eq!(copy.service.digest_of_storage().unwrap(), digest, "{what}");
    assert_eq!(origin.service.digest().unwrap().digest, digest, "{what}");
    assert_eq!(copy.service.digest().unwrap().digest, digest, "{what}");
}

/// A copy kept from a store on one adapter into storage on another holds, at the cursor each
/// copy reports, the envelopes and the journal of the store, and a copy made from that copy
/// into empty storage on the third adapter holds what the first store holds.
///
/// The test runs every order of memory, files and a SQLite database as the first, second and
/// third. The second is copied whole after four tasks are created and edited, and then follows
/// the first store's log over a task changed, one created, one deleted and created again, one
/// deleted, and one with a proposal opened on it. Each copy must report the position of the
/// last entry of the first store's log.
#[test]
fn a_store_on_any_adapter_is_copied_into_storage_on_any_other() {
    use Adapter::{Files, Memory, Sqlite};
    for order in [
        [Memory, Files, Sqlite],
        [Memory, Sqlite, Files],
        [Files, Memory, Sqlite],
        [Files, Sqlite, Memory],
        [Sqlite, Memory, Files],
        [Sqlite, Files, Memory],
    ] {
        let scratch = tempfile::tempdir().unwrap();
        let place = |name: &str| scratch.path().join(name);
        let [origin, copy, third] = [
            Store::open(order[0], &place("first")),
            Store::open(order[1], &place("second")),
            Store::open(order[2], &place("third")),
        ];
        let end = || {
            let log = origin.service.change_log(None, ALL).unwrap();
            log.last().expect("an entry").cursor.clone()
        };

        first_round(&origin.service);
        let reached = origin
            .service
            .copy_to(&*copy.storage, None)
            .expect("a copy");
        assert_eq!(reached, end(), "{order:?}");
        assert_same(&origin, &copy, &format!("{order:?}, the first round"));

        second_round(&origin.service);
        let reached = origin
            .service
            .copy_to(&*copy.storage, Some(&reached))
            .expect("a copy");
        assert_eq!(reached, end(), "{order:?}");
        assert_same(&origin, &copy, &format!("{order:?}, the second round"));

        copy.service
            .copy_to(&*third.storage, None)
            .expect("a copy of the copy");
        assert_same(&origin, &third, &format!("{order:?}, the third storage"));
    }
}

/// An envelope file changed on disk, by a writer that is no store, changes the digest a
/// service computes from storage.
///
/// The file is written again as the same JSON, indented, so it holds the same document.
#[test]
fn an_envelope_file_changed_on_disk_changes_the_digest_computed_from_storage() {
    let scratch = tempfile::tempdir().unwrap();
    let store = Store::open(Adapter::Files, scratch.path());
    create(&store.service, "a");
    edit(&store.service, "a", "first", "First.");
    let digest = store.service.digest_of_storage().expect("a digest");
    let read = store.service.read_document(TASK, &task("a")).unwrap();

    let file = store.storage.source(&task("a"));
    let envelope: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    std::fs::write(&file, serde_json::to_vec_pretty(&envelope).unwrap()).unwrap();

    let reopened = Store::open(Adapter::Files, scratch.path());
    assert_eq!(
        reopened.service.read_document(TASK, &task("a")).unwrap(),
        read
    );
    assert_ne!(
        reopened.service.digest_of_storage().expect("a digest"),
        digest
    );
}
