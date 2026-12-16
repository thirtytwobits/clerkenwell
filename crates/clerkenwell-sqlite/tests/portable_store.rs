//! Copyright (c) Scott A Dixon
//!
//! A portable store of notes, edited in a SQLite database and copied into a held directory.

use clerkenwell_fs_kernel::collaboration_storage::FileCollaborationStorage;
use clerkenwell_fs_kernel::durability::WriteDurability;
use clerkenwell_notebook::{GENERATED_COLLABORATION_SPECS, NOTE_COLLABORATION_SPEC as NOTE};
use clerkenwell_sqlite::{Database, SqliteCollaborationStorage};
use clerkenwell_store::{
    CollaborationCandidate, CollaborationDocumentEdit, CollaborationDocumentId,
    CollaborationService, CollaborationStores, CommitPolicy, PeerKey, PortableAgreement,
    PortableStore, ProposalPolicy, StoreError, StoreResult, WallClock,
};
use serde_json::Value;
use std::collections::BTreeMap;
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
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

/// Where one machine keeps a store of notes: a database, the directory of portable files, and
/// the records of the file storage, which stay on the machine.
struct Places {
    database: PathBuf,
    files: PathBuf,
    records: PathBuf,
}

impl Places {
    fn under(scratch: &Path) -> Self {
        Self {
            database: scratch.join("notes.sqlite"),
            files: scratch.join("notes"),
            records: scratch.join("records"),
        }
    }

    fn working(&self) -> SqliteCollaborationStorage {
        SqliteCollaborationStorage::new(
            Database::open(&self.database, WriteDurability::System).unwrap(),
        )
    }

    /// The file storage of the directory, without the hold.
    fn directory(&self) -> FileCollaborationStorage {
        FileCollaborationStorage::new(&self.files, WriteDurability::System, clock())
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
    let store = PortableStore::create(
        &stores,
        "notes",
        places.working(),
        places.directory().held().unwrap(),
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
    let store = PortableStore::create(
        &stores(),
        "notes",
        places.working(),
        places.directory().held().unwrap(),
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
    let first = PortableStore::create(
        &stores(),
        "notes",
        places.working(),
        places.directory().held().unwrap(),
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

    let refused = PortableStore::create(
        &stores(),
        "notes",
        elsewhere.working(),
        elsewhere.directory().held().unwrap(),
    )
    .expect_err("a directory in use");

    assert_eq!(code(&refused), Some("portable_storage_in_use"));
    assert_eq!(places.listed(), held);
}
