//! Copyright (c) Scott A Dixon
//!
//! A portable store of notes, edited in a SQLite database and copied into a held directory, and
//! opened again from the directory on the same machine and on another.

use clerkenwell_fs_kernel::clock::Moment;
use clerkenwell_fs_kernel::collaboration_storage::FileCollaborationStorage;
use clerkenwell_fs_kernel::durability::WriteDurability;
use clerkenwell_fs_kernel::leases::{LeaseHolder, Leases, MemoryLeases};
use clerkenwell_fs_kernel::local_store::MemoryLocalStore;
use clerkenwell_fs_kernel::DocumentId;
use clerkenwell_fs_logs::{
    BlobKind, BlobKinds, BlobRef, BlobStore, DocumentLayout, FileBlobStore, FileLogConfig,
    FileLogStore, LogCommit, LogFiles, LogImage, LogStore, MemoryBlobStore, MemoryLogStore,
    NewRecord, Position, WriteId,
};
use clerkenwell_notebook::{GENERATED_COLLABORATION_SPECS, NOTE_COLLABORATION_SPEC as NOTE};
use clerkenwell_portable::Working;
use clerkenwell_portable::{
    FileSeals, PortableAgreement, PortableFiles, PortableRefusal, PortableWorkspace,
};
use clerkenwell_sqlite::{Database, SqliteCollaborationStorage, SqliteWorking};
use clerkenwell_store::{
    CollaborationCandidate, CollaborationDocumentEdit, CollaborationDocumentId,
    CollaborationService, CollaborationStores, CommitPolicy, PeerKey, ProposalPolicy, StoreError,
    StoreResult, WallClock,
};
use serde_json::Value;
use std::collections::BTreeMap;
use std::num::NonZeroU32;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, UNIX_EPOCH};

const POLICY: CommitPolicy = CommitPolicy {
    retained_operations: 8,
    attempts: NonZeroU32::new(8).unwrap(),
    backoff: Duration::from_millis(2),
    proposals: ProposalPolicy::WhenHumanPresent,
};

fn clock() -> WallClock {
    WallClock::new(|| UNIX_EPOCH)
}

fn key() -> PeerKey {
    PeerKey::new([7; 32]).unwrap()
}

fn stores() -> CollaborationStores {
    CollaborationStores::new(GENERATED_COLLABORATION_SPECS, POLICY, key(), clock())
}

fn accept(_: &CollaborationCandidate<'_>) -> StoreResult<()> {
    Ok(())
}

fn code(error: &StoreError) -> Option<&str> {
    error.data.as_ref().and_then(|data| data["code"].as_str())
}

fn note(resource_id: &str) -> CollaborationDocumentId {
    CollaborationDocumentId::new(NOTE.name, resource_id)
}

/// Leases that never lapse: their clock stands still.
fn leases() -> Arc<dyn Leases> {
    Arc::new(MemoryLeases::new(Duration::from_secs(1), || Moment::ORIGIN))
}

fn blobs(leases: &Arc<dyn Leases>) -> Arc<dyn BlobStore> {
    let kinds = BlobKinds::new([BlobKind::new("text", "txt").unwrap()]).unwrap();
    Arc::new(MemoryBlobStore::new(leases.clone(), kinds))
}

/// The log documents and blobs of the portable files, which are carried with the directory.
#[derive(Clone)]
struct Carried {
    logs: Arc<dyn LogStore>,
    blobs: Arc<dyn BlobStore>,
    leases: Arc<dyn Leases>,
}

/// Where one machine keeps a store of notes: a database, its blobs, the directory of portable
/// files with the log documents and blobs carried with it, and the records of the file storage,
/// which stay on the machine.
struct Places {
    database: PathBuf,
    /// The database once it is opened. A machine keeps one handle, because a second open of a
    /// database that is held fails.
    opened: OnceLock<Database>,
    blobs: Arc<dyn BlobStore>,
    leases: Arc<dyn Leases>,
    files: PathBuf,
    /// The log documents and blobs carried with the directory when they are kept in memory.
    /// With none, they are kept as files of the directory, which each open of the portable
    /// files reads with stores of its own, as a process does.
    carried: Option<Carried>,
    /// The data directory of this machine's file log store.
    data: PathBuf,
    records: PathBuf,
}

impl Places {
    fn under(scratch: &Path) -> Self {
        let (local, carried) = (leases(), leases());
        Self {
            database: scratch.join("notes.sqlite"),
            opened: OnceLock::new(),
            blobs: blobs(&local),
            leases: local,
            files: scratch.join("notes"),
            carried: Some(Carried {
                logs: Arc::new(MemoryLogStore::new(carried.clone(), clock())),
                blobs: blobs(&carried),
                leases: carried,
            }),
            data: scratch.join("data"),
            records: scratch.join("records"),
        }
    }

    /// As [`Self::under`], with the log documents and blobs carried as files of the directory.
    fn with_files_under(scratch: &Path) -> Self {
        Self {
            carried: None,
            ..Self::under(scratch)
        }
    }

    /// The log documents and blobs carried with the directory.
    fn carried(&self) -> Carried {
        if let Some(carried) = &self.carried {
            return carried.clone();
        }
        std::fs::create_dir_all(&self.data).unwrap();
        let leases = leases();
        let layout = Arc::new(
            DocumentLayout::open(&self.files)
                .unwrap()
                .with_entity("Session", ["head.json", "log.ndjson"])
                .unwrap(),
        );
        let (logs, _) = FileLogStore::open(FileLogConfig {
            layout: layout.clone(),
            files: BTreeMap::from([(
                "Session".to_owned(),
                LogFiles::new("head.json", "log.ndjson").unwrap(),
            )]),
            durability: WriteDurability::System,
            leases: leases.clone(),
            clock: clock(),
            local: Arc::new(MemoryLocalStore::new()),
            data_dir: self.data.clone(),
            settled: Duration::from_secs(2),
        })
        .unwrap();
        let kinds = BlobKinds::new([BlobKind::new("text", "txt").unwrap()]).unwrap();
        Carried {
            logs: Arc::new(logs),
            blobs: Arc::new(
                FileBlobStore::new(layout, WriteDurability::System, leases.clone(), kinds).unwrap(),
            ),
            leases,
        }
    }

    /// Another machine that the directory was carried to: a database, blobs and records of
    /// its own.
    fn carried_to(&self, machine: &str) -> Self {
        let scratch = self.files.parent().unwrap();
        let local = leases();
        Self {
            database: scratch.join(format!("{machine}.sqlite")),
            opened: OnceLock::new(),
            blobs: blobs(&local),
            leases: local,
            files: self.files.clone(),
            carried: self.carried.clone(),
            data: scratch.join(format!("{machine}-data")),
            records: scratch.join(format!("{machine}-records")),
        }
    }

    /// Creates the store "notes" in this machine's database and its held directory.
    fn created(&self) -> PortableWorkspace {
        let held = self.directory().held().unwrap();
        PortableWorkspace::create(&stores(), "notes", self.working(), self.portable(held)).unwrap()
    }

    /// Opens the store "notes" from the held directory with this machine's database.
    fn opened(&self) -> Result<PortableWorkspace, PortableRefusal> {
        let held = self.directory().held_existing().unwrap();
        PortableWorkspace::open(&stores(), "notes", self.working(), self.portable(held))
    }

    /// This machine's database, opened at the first call and held from then.
    fn database(&self) -> Database {
        self.opened
            .get_or_init(|| Database::open(&self.database, WriteDurability::System).unwrap())
            .clone()
    }

    fn working(&self) -> SqliteWorking {
        SqliteWorking::new(
            self.database(),
            self.blobs.clone(),
            self.leases.clone(),
            clock(),
        )
    }

    /// The portable files of the directory: `documents`, the seal and the mark of the
    /// directory, and the log documents and blobs carried with it.
    fn portable(&self, documents: FileCollaborationStorage) -> PortableFiles {
        let carried = self.carried();
        PortableFiles::new(
            documents,
            FileSeals::new(&self.files, WriteDurability::System),
            carried.logs,
            carried.blobs,
            carried.leases,
        )
    }

    /// The file storage of the directory's documents, without the hold.
    fn directory(&self) -> FileCollaborationStorage {
        FileCollaborationStorage::new(
            &self.files.join("documents"),
            WriteDurability::System,
            clock(),
        )
        .unwrap()
        .with_records_at(&self.records)
        .unwrap()
    }

    /// A service that reads the directory alone, as the store `name`.
    fn served_from_files(&self, name: &str) -> CollaborationService {
        CollaborationService::new(
            self.directory(),
            GENERATED_COLLABORATION_SPECS,
            POLICY,
            key(),
            clock(),
            name,
        )
    }

    /// Every file under the directory, by its path from the directory.
    fn listed(&self) -> BTreeMap<PathBuf, Vec<u8>> {
        let mut files = BTreeMap::new();
        let mut directories = vec![self.files.clone()];
        while let Some(directory) = directories.pop() {
            for entry in std::fs::read_dir(&directory).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    directories.push(path);
                } else {
                    let name = path.strip_prefix(&self.files).unwrap().to_path_buf();
                    files.insert(name, std::fs::read(&path).unwrap());
                }
            }
        }
        files
    }
}

/// Creates the note `resource_id` from the notebook's fixture note.
fn create(service: &CollaborationService, resource_id: &str) {
    let fixtures: Value = serde_json::from_str(include_str!(
        "../../clerkenwell-notebook/generated/notebook.collaboration.fixtures.json"
    ))
    .unwrap();
    let seed = fixtures["entities"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entity| entity["entity"] == NOTE.name)
        .unwrap()["wireDocument"]
        .clone();
    service
        .bootstrap(&NOTE, &note(resource_id), &seed, accept)
        .unwrap();
}

/// Gives the note `resource_id` the title `title`.
fn retitle(service: &CollaborationService, resource_id: &str, title: &str) {
    let read = service
        .read_document(&NOTE, &note(resource_id))
        .unwrap()
        .expect("the note");
    let mut edited = read.document;
    edited["title"] = Value::from(title);
    service
        .edit(
            &NOTE,
            CollaborationDocumentEdit {
                document: note(resource_id),
                operation_id: format!("retitle {resource_id} {title}"),
                edited,
                etag: read.summary.etag,
                actor: clerkenwell_events::Principal::new(
                    "writer",
                    clerkenwell_events::ActorKind::Human,
                ),
                intent: None,
            },
            accept,
        )
        .unwrap();
}

/// The title of the note `resource_id` as `service` reads it.
fn title(service: &CollaborationService, resource_id: &str) -> Option<String> {
    let read = service.read_document(&NOTE, &note(resource_id)).unwrap()?;
    Some(read.document["title"].as_str().expect("a title").to_owned())
}

/// A store of notes is created in a new database and a held directory. Two notes committed as
/// one change and an edit of one of them reach the directory with a write, and the directory
/// alone then serves the store's state: a service over it reports the digest the working store
/// reports and reads the edited note. A later edit leaves the directory behind until the next
/// write.
#[test]
fn notes_edited_in_a_database_are_served_from_the_directory_after_a_write() {
    let scratch = tempfile::tempdir().unwrap();
    let places = Places::under(scratch.path());
    let stores = stores();
    let store = PortableWorkspace::create(
        &stores,
        "notes",
        places.working(),
        places.portable(places.directory().held().unwrap()),
    )
    .unwrap();
    assert_eq!(store.status().unwrap().agreement, PortableAgreement::Sealed);

    let committed: StoreResult<()> = store.service().together(|within| {
        create(within, "a");
        create(within, "b");
        Ok(())
    });
    committed.unwrap();
    retitle(store.service(), "a", "First title");
    assert_eq!(store.status().unwrap().agreement, PortableAgreement::Behind);
    store.write_files().unwrap();
    assert_eq!(
        store.status().unwrap().agreement,
        PortableAgreement::Current
    );

    let served = places.served_from_files("notes");
    assert_eq!(
        served.digest_of_storage().unwrap(),
        store.service().digest_of_storage().unwrap()
    );
    assert_eq!(title(&served, "a").as_deref(), Some("First title"));
    assert!(title(&served, "b").is_some());

    retitle(store.service(), "a", "Second title");
    assert_eq!(store.status().unwrap().agreement, PortableAgreement::Behind);
    assert_eq!(
        title(&places.served_from_files("notes"), "a").as_deref(),
        Some("First title")
    );
    store.write_files().unwrap();
    assert_eq!(
        store.status().unwrap().agreement,
        PortableAgreement::Current
    );
    assert_eq!(
        title(&places.served_from_files("notes"), "a").as_deref(),
        Some("Second title")
    );
}

/// While a portable store lives, a second hold on its directory is refused, and once the store
/// is dropped the hold is given.
#[test]
fn a_portable_store_holds_its_directory_while_it_lives() {
    let scratch = tempfile::tempdir().unwrap();
    let places = Places::under(scratch.path());
    let store = PortableWorkspace::create(
        &stores(),
        "notes",
        places.working(),
        places.portable(places.directory().held().unwrap()),
    )
    .unwrap();

    assert!(places.directory().held().is_err());
    drop(store);
    places.directory().held().unwrap();
}

/// A directory that holds a store's files is refused to the creation of another store, from a
/// new database, as `portable_storage_in_use`, and every file of the directory is left as it
/// was. The first store is dropped before the second is asked for, so the hold is free.
#[test]
fn creation_over_a_directory_that_holds_a_store_is_refused_and_leaves_its_files() {
    let scratch = tempfile::tempdir().unwrap();
    let places = Places::under(scratch.path());
    let first = PortableWorkspace::create(
        &stores(),
        "notes",
        places.working(),
        places.portable(places.directory().held().unwrap()),
    )
    .unwrap();
    create(first.service(), "a");
    first.write_files().unwrap();
    drop(first);
    let held = places.listed();
    let elsewhere = Places {
        database: scratch.path().join("another.sqlite"),
        ..Places::under(scratch.path())
    };

    let refused = PortableWorkspace::create(
        &stores(),
        "notes",
        elsewhere.working(),
        elsewhere.portable(elsewhere.directory().held().unwrap()),
    )
    .expect_err("a directory in use");

    assert_eq!(code(&refused), Some("portable_storage_in_use"));
    assert_eq!(places.listed(), held);
}

fn writer() -> clerkenwell_events::Principal {
    clerkenwell_events::Principal::new("writer", clerkenwell_events::ActorKind::Human)
}

/// The changes `service` journals of the note `resource_id`, oldest first.
fn history(
    service: &CollaborationService,
    resource_id: &str,
) -> Vec<clerkenwell_events::ChangeEvent> {
    service
        .history(&note(resource_id), None, None, NonZeroUsize::MAX)
        .unwrap()
        .records
}

/// A sealed directory carried to another machine rebuilds the store in a new database there:
/// the store has its name, its notes, each note's changes with their principals, and its
/// deletion, and every file of the directory is left as it was.
#[test]
fn a_sealed_directory_rebuilds_the_store_in_a_new_database() {
    let scratch = tempfile::tempdir().unwrap();
    let first = Places::under(scratch.path());
    let store = first.created();
    for resource_id in ["a", "b"] {
        create(store.service(), resource_id);
    }
    retitle(store.service(), "a", "First title");
    store.service().delete(&writer(), &note("b")).unwrap();
    let store = store.prepare_close().unwrap().resume();
    let changes = ["a", "b"].map(|resource_id| history(store.service(), resource_id));
    let digest = store.service().digest_of_storage().unwrap();
    drop(store);
    let held = first.listed();

    let second = first.carried_to("second");
    let opened = second.opened().unwrap();

    assert_eq!(first.listed(), held);
    assert_eq!(
        opened.status().unwrap().agreement,
        PortableAgreement::Sealed
    );
    assert_eq!(opened.service().digest_of_storage().unwrap(), digest);
    assert_eq!(title(opened.service(), "a").as_deref(), Some("First title"));
    assert_eq!(title(opened.service(), "b"), None);
    assert_eq!(
        ["a", "b"].map(|resource_id| history(opened.service(), resource_id)),
        changes
    );
    assert!(opened.service().verify_storage().unwrap().is_empty());

    retitle(opened.service(), "a", "Second title");
    opened.write_files().unwrap();
    assert_eq!(
        title(&second.served_from_files("notes"), "a").as_deref(),
        Some("Second title")
    );
}

/// A directory that does not exist is not held, holds no store to open, and stays absent.
#[test]
fn a_missing_directory_is_refused_and_stays_absent() {
    let scratch = tempfile::tempdir().unwrap();
    let places = Places::under(scratch.path());

    assert!(places.directory().held_existing().is_err());
    let refusal = PortableWorkspace::open(
        &stores(),
        "notes",
        places.working(),
        places.portable(places.directory()),
    )
    .expect_err("a missing directory");

    assert_eq!(code(&refusal.error), Some("portable_files_unsealed"));
    assert!(!places.files.exists());
}

/// A database that committed a change and stopped before it wrote its directory is opened as it
/// is, and its next write brings the directory to what the database holds.
#[test]
fn a_database_ahead_of_its_directory_is_opened_and_writes_the_directory() {
    let scratch = tempfile::tempdir().unwrap();
    let places = Places::under(scratch.path());
    let store = places.created();
    create(store.service(), "a");
    store.write_files().unwrap();
    retitle(store.service(), "a", "Not written");
    drop(store);

    let opened = places.opened().unwrap();

    assert_eq!(title(opened.service(), "a").as_deref(), Some("Not written"));
    assert_eq!(
        opened.status().unwrap().agreement,
        PortableAgreement::Behind
    );
    opened.write_files().unwrap();
    assert_eq!(
        title(&places.served_from_files("notes"), "a").as_deref(),
        Some("Not written")
    );
}

/// A database whose sealed directory another machine advanced takes the directory's state when
/// it holds nothing the directory lacks, and keeps its identity. When it holds a change of its
/// own, the open is refused as diverged with the note that differs, and the database and the
/// directory keep what they hold.
#[test]
fn a_directory_another_machine_advanced_replaces_or_refuses_the_database() {
    let scratch = tempfile::tempdir().unwrap();
    let first = Places::under(scratch.path());
    let store = first.created();
    create(store.service(), "a");
    store.prepare_close().unwrap().release();
    let second = first.carried_to("second");
    let advance = |title: &str| {
        let elsewhere = second.opened().unwrap();
        retitle(elsewhere.service(), "a", title);
        elsewhere.prepare_close().unwrap().release();
    };
    advance("Elsewhere");
    let identity = first.working().documents().identity().unwrap();

    let returned = first.opened().unwrap();

    assert_eq!(title(returned.service(), "a").as_deref(), Some("Elsewhere"));
    assert_eq!(first.working().documents().identity().unwrap(), identity);
    assert!(!first
        .database
        .with_file_name("notes.sqlite-replacement")
        .exists());

    retitle(returned.service(), "a", "Here, not written");
    drop(returned);
    advance("Elsewhere again");
    let held = first.listed();

    let refusal = first.opened().expect_err("changes on both sides");

    assert_eq!(code(&refusal.error), Some("portable_diverged"));
    let differing: Vec<_> = refusal
        .differences
        .iter()
        .map(|differing| differing.document.clone())
        .collect();
    assert_eq!(differing, [note("a")]);
    assert_eq!(first.listed(), held);
    let kept = CollaborationService::new(
        SqliteCollaborationStorage::new(first.database()),
        GENERATED_COLLABORATION_SPECS,
        POLICY,
        key(),
        clock(),
        "notes",
    );
    assert_eq!(title(&kept, "a").as_deref(), Some("Here, not written"));
}

/// A directory under the mark of a database that is lost is refused to a new database, and a
/// take-over rebuilds the store in it and writes the directory under its own mark.
#[test]
fn a_marked_directory_is_taken_over_by_a_new_database() {
    let scratch = tempfile::tempdir().unwrap();
    let first = Places::under(scratch.path());
    let store = first.created();
    create(store.service(), "a");
    store.write_files().unwrap();
    drop(store);
    let second = first.carried_to("second");

    let refusal = second.opened().expect_err("a marked directory");
    assert_eq!(code(&refusal.error), Some("portable_files_marked"));

    let taken = PortableWorkspace::take_over(
        &stores(),
        "notes",
        second.working(),
        second.portable(second.directory().held_existing().unwrap()),
    )
    .unwrap();
    retitle(taken.service(), "a", "Taken over");
    taken.write_files().unwrap();
    assert_eq!(
        title(&second.served_from_files("notes"), "a").as_deref(),
        Some("Taken over")
    );
}

/// A store that is prepared and released gives up its hold on the directory while a clone of
/// its service lives: the directory is held again, and the store is opened from it in the same
/// database without a take-over. The clone accepts no write.
#[test]
fn a_released_store_gives_up_its_directory_while_a_clone_of_its_service_lives() {
    let scratch = tempfile::tempdir().unwrap();
    let places = Places::under(scratch.path());
    let store = places.created();
    create(store.service(), "a");
    retitle(store.service(), "a", "Before the close");
    let clone = store.service().clone();
    assert!(places.directory().held_existing().is_err());

    store.prepare_close().unwrap().release();

    let opened = places.opened().unwrap();
    assert_eq!(
        opened.status().unwrap().agreement,
        PortableAgreement::Sealed
    );
    assert_eq!(
        title(opened.service(), "a").as_deref(),
        Some("Before the close")
    );
    let refused = clone
        .delete(&writer(), &note("a"))
        .expect_err("a released store");
    assert_eq!(code(&refused), Some("collaboration_store_released"));
    assert!(title(opened.service(), "a").is_some());
}

fn session(resource: &str) -> DocumentId {
    DocumentId::new("Session", resource)
}

/// Appends a record that holds `payload` and names `blobs` to the log document `resource` of
/// `working`, which is created when the database holds none.
fn append(working: &SqliteWorking, resource: &str, payload: &str, blobs: &[BlobRef]) {
    let document = session(resource);
    let (logs, leases) = (working.logs(), working.leases());
    let lease = leases
        .acquire(&document, &LeaseHolder::new("application"))
        .unwrap()
        .unwrap();
    let base = match logs.head(&document).unwrap() {
        Some(head) => head.revision,
        None => logs
            .create(
                &lease,
                &LogImage {
                    id: WriteId::new(format!("create {resource}")),
                    format: 1,
                    head: serde_json::json!({ "title": resource }),
                    records: Vec::new(),
                    next: Position::FIRST,
                },
            )
            .unwrap(),
    };
    logs.commit(
        &lease,
        &base,
        &LogCommit {
            id: WriteId::new(format!("append {payload}")),
            head: None,
            records: vec![NewRecord {
                author: clerkenwell_events::Principal::new(
                    "writer",
                    clerkenwell_events::ActorKind::Human,
                ),
                blobs: blobs.to_vec(),
                payload: Value::from(payload),
            }],
        },
    )
    .unwrap();
    leases.release(&lease).unwrap();
}

/// The payload of each record of the log document `resource`, or `None` when `logs` hold no
/// such document.
fn records(logs: &dyn LogStore, resource: &str) -> Option<Vec<Value>> {
    let document = session(resource);
    let head = logs.head(&document).unwrap()?;
    Some(
        logs.records(&document, &head.revision, Position::FIRST, usize::MAX)
            .unwrap()
            .into_iter()
            .map(|record| record.payload)
            .collect(),
    )
}

/// A database takes the log documents and blobs of the files with the store's documents: a
/// machine that opens sealed files holds them in its own database, a second process on that
/// machine reads them there, and a machine that returns to files sealed elsewhere has its log
/// documents replaced with the files', the ones it held and the files lack included.
#[test]
fn a_database_takes_the_log_documents_and_blobs_of_the_files() {
    let scratch = tempfile::tempdir().unwrap();
    takes_the_log_documents_and_blobs_of_the_files(Places::under(scratch.path()));
}

/// As the test before, with the log documents and blobs of the portable files kept as files of
/// the directory the seal is in.
#[test]
fn a_database_takes_the_log_documents_and_blobs_kept_as_files() {
    let scratch = tempfile::tempdir().unwrap();
    takes_the_log_documents_and_blobs_of_the_files(Places::with_files_under(scratch.path()));
}

fn takes_the_log_documents_and_blobs_of_the_files(first: Places) {
    let created = first.created();
    let working = first.working();
    let lease = working
        .leases()
        .acquire(&session("one"), &LeaseHolder::new("application"))
        .unwrap()
        .unwrap();
    let attached = working.blobs().put(&lease, "text", b"attached").unwrap();
    working.leases().release(&lease).unwrap();
    append(&working, "one", "first", std::slice::from_ref(&attached));
    append(
        &working,
        "dropped",
        "kept only until the second machine removes it",
        &[],
    );
    drop(working);
    created.prepare_close().unwrap().release();

    let second = first.carried_to("second");
    let elsewhere = second.opened().unwrap();
    assert_eq!(
        elsewhere.status().unwrap().agreement,
        PortableAgreement::Sealed
    );
    let working = second.working();
    assert_eq!(
        records(working.logs().as_ref(), "one"),
        Some(vec![Value::from("first")])
    );
    assert_eq!(
        working
            .blobs()
            .get(&session("one"), &attached)
            .unwrap()
            .as_deref(),
        Some(&b"attached"[..])
    );
    append(&working, "one", "second", &[]);
    let lease = working
        .leases()
        .acquire(&session("dropped"), &LeaseHolder::new("application"))
        .unwrap()
        .unwrap();
    let head = working.logs().head(&session("dropped")).unwrap().unwrap();
    working
        .logs()
        .remove(&lease, &head.revision, &WriteId::new("remove"))
        .unwrap();
    working.leases().release(&lease).unwrap();
    drop(working);
    elsewhere.prepare_close().unwrap().release();

    let returning = first.opened().unwrap();
    assert_eq!(
        returning.status().unwrap().agreement,
        PortableAgreement::Sealed
    );
    let working = first.working();
    assert_eq!(
        records(working.logs().as_ref(), "one"),
        Some(vec![Value::from("first"), Value::from("second")])
    );
    assert_eq!(records(working.logs().as_ref(), "dropped"), None);
}

/// Every file under `directory` whose name ends with `suffix`.
fn files_ending(directory: &Path, suffix: &str) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(directory).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            found.extend(files_ending(&path, suffix));
        } else if path.to_string_lossy().ends_with(suffix) {
            found.push(path);
        }
    }
    found
}

/// Sealed files whose blob or log document was changed on disk after the seal are refused as
/// incomplete, and the database that opens them is left holding no log document.
#[test]
fn sealed_files_with_a_blob_or_a_log_document_changed_on_disk_are_refused() {
    type Change = fn(&Path);
    let changes: [(&str, Change); 2] = [
        (".txt", |blob| std::fs::write(blob, b"other bytes").unwrap()),
        ("log.ndjson", |log| {
            let mut bytes = std::fs::read(log).unwrap();
            bytes.extend_from_slice(b"not a record\n");
            std::fs::write(log, bytes).unwrap();
        }),
    ];
    for (suffix, change) in changes {
        let scratch = tempfile::tempdir().unwrap();
        let first = Places::with_files_under(scratch.path());
        let created = first.created();
        let working = first.working();
        let lease = working
            .leases()
            .acquire(&session("one"), &LeaseHolder::new("application"))
            .unwrap()
            .unwrap();
        let attached = working.blobs().put(&lease, "text", b"attached").unwrap();
        working.leases().release(&lease).unwrap();
        append(&working, "one", "first", std::slice::from_ref(&attached));
        drop(working);
        created.prepare_close().unwrap().release();
        let [kept] = &files_ending(&first.files, suffix)[..] else {
            panic!("one file of the directory ends with {suffix}");
        };
        change(kept);

        let second = first.carried_to("second");
        let refusal = second.opened().expect_err(suffix);

        assert_eq!(
            code(&refusal.error),
            Some("portable_files_incomplete"),
            "{suffix}"
        );
        assert_eq!(
            second.working().logs().entities().unwrap(),
            Vec::<String>::new(),
            "{suffix}"
        );
    }
}
