//! Copyright (c) Scott A Dixon
//!
//! A portable workspace's database and the directories of its blobs, held against another
//! process.
//!
//! These tests are a test binary of their own. A test here does not hold a database or a
//! directory while this process starts another.

use clerkenwell_fs_kernel::collaboration_storage::FileCollaborationStorage;
use clerkenwell_fs_kernel::durability::WriteDurability;
use clerkenwell_fs_kernel::leases::{FileLeases, LeaseHolder, Leases};
use clerkenwell_fs_kernel::DocumentId;
use clerkenwell_fs_logs::{
    BlobKind, BlobKinds, BlobStore, DocumentLayout, FileBlobStore, MemoryLogStore,
};
use clerkenwell_notebook::{GENERATED_COLLABORATION_SPECS, NOTE_COLLABORATION_SPEC as NOTE};
use clerkenwell_portable::{FileSeals, PortableFiles, PortableWorkspace, Working};
use clerkenwell_sqlite::{reason_codes, Database, SqliteWorking};
use clerkenwell_store::{
    CollaborationCandidate, CollaborationDocumentId, CollaborationStores, CommitPolicy, PeerKey,
    ProposalPolicy, StoreResult, WallClock,
};
use serde_json::Value;
use std::io::{BufRead, BufReader, Read};
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

/// The environment variable that names the directory the holder keeps its workspace under.
const PLACE: &str = "CLERKENWELL_SQLITE_HELD_DATABASE_PLACE";

/// The environment variable that is set when the holder prepares its workspace for close.
const PREPARED: &str = "CLERKENWELL_SQLITE_HELD_DATABASE_PREPARED";

/// What the holder prints, followed by a line end, once it holds its workspace.
const HOLDING: &str = "holding the workspace";

const POLICY: CommitPolicy = CommitPolicy {
    retained_operations: 8,
    attempts: NonZeroU32::new(8).unwrap(),
    backoff: Duration::from_millis(2),
    proposals: ProposalPolicy::WhenHumanPresent,
};

fn clock() -> WallClock {
    WallClock::new(|| UNIX_EPOCH)
}

fn stores() -> CollaborationStores {
    CollaborationStores::new(
        GENERATED_COLLABORATION_SPECS,
        POLICY,
        PeerKey::new([7; 32]).unwrap(),
        clock(),
    )
}

fn accept(_: &CollaborationCandidate<'_>) -> StoreResult<()> {
    Ok(())
}

fn note() -> CollaborationDocumentId {
    CollaborationDocumentId::new(NOTE.name, "a")
}

/// The log document the holder keeps a blob for.
fn session() -> DocumentId {
    DocumentId::new("Session", "one")
}

/// The directory under `place` that the working side keeps its blobs in.
fn working_blobs(place: &Path) -> PathBuf {
    place.join("working")
}

/// A blob store that keeps its blobs as files under `root`, created when absent, and the file
/// leases that fence its writes and hold `root` against another process.
fn file_blobs(root: &Path) -> (Arc<dyn BlobStore>, Arc<dyn Leases>) {
    std::fs::create_dir_all(root).unwrap();
    let leases: Arc<dyn Leases> = Arc::new(FileLeases::open(root).unwrap());
    let layout = Arc::new(
        DocumentLayout::open(root)
            .unwrap()
            .with_entity("Session", ["head.json", "log.ndjson"])
            .unwrap(),
    );
    let kinds = BlobKinds::new([BlobKind::new("text", "txt").unwrap()]).unwrap();
    let blobs = FileBlobStore::new(layout, WriteDurability::System, leases.clone(), kinds).unwrap();
    (Arc::new(blobs), leases)
}

fn database_at(place: &Path) -> PathBuf {
    place.join("notes.sqlite")
}

/// The working side over `database`, with blobs kept as files under `place`.
fn working(place: &Path, database: Database) -> SqliteWorking {
    let (blobs, leases) = file_blobs(&working_blobs(place));
    SqliteWorking::new(database, blobs, leases, clock())
}

/// The file storage of the documents under `place`, before its hold is taken.
fn directory(place: &Path) -> FileCollaborationStorage {
    FileCollaborationStorage::new(
        &place.join("notes").join("documents"),
        WriteDurability::System,
        clock(),
    )
    .unwrap()
    .with_records_at(&place.join("records"))
    .unwrap()
}

/// The portable files under `place`: `documents`, the seal and the mark of the directory, blobs
/// kept as files of the directory, and log documents kept in memory, which are empty in each
/// process.
fn portable(place: &Path, documents: FileCollaborationStorage) -> PortableFiles {
    let (blobs, leases) = file_blobs(&place.join("notes"));
    PortableFiles::new(
        documents,
        FileSeals::new(place.join("notes"), WriteDurability::System),
        Arc::new(MemoryLogStore::new(leases.clone(), clock())),
        blobs,
        leases,
    )
}

fn is_held(error: &clerkenwell_fs_kernel::KernelError) -> bool {
    error.reason_code() == Some(reason_codes::DATABASE_HELD)
}

/// The holder the test below runs as a process of its own. Given a place by [`PLACE`], it
/// creates a workspace of notes there, commits a note, keeps a blob, writes the files, prepares
/// the workspace
/// for close when [`PREPARED`] is set, prints [`HOLDING`], and waits for its standard input to
/// end. When [`PLACE`] is not set, as when the test runner runs it, it returns at once.
#[test]
fn the_holder_the_test_runs() {
    let Some(place) = std::env::var_os(PLACE) else {
        return;
    };
    let place = Path::new(&place);
    let database = Database::open(&database_at(place), WriteDurability::System).unwrap();
    let held = directory(place).held().unwrap();
    let working = working(place, database);
    let (blobs, leases) = (working.blobs(), working.leases());
    let workspace =
        PortableWorkspace::create(&stores(), "notes", working, portable(place, held)).unwrap();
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
    workspace
        .service()
        .bootstrap(&NOTE, &note(), &seed, accept)
        .unwrap();
    let lease = leases
        .acquire(&session(), &LeaseHolder::new("application"))
        .unwrap()
        .expect("a document that is not held");
    blobs.put(&lease, "text", b"held").unwrap();
    leases.release(&lease).unwrap();
    workspace.write_files().unwrap();
    let wait = || {
        println!("{HOLDING}");
        std::io::stdin().read_to_end(&mut Vec::new()).unwrap();
    };
    if std::env::var_os(PREPARED).is_some() {
        let _prepared = workspace.prepare_close().unwrap();
        wait();
    } else {
        wait();
    }
}

/// While one process holds a workspace over a database, a second process fails to open the
/// database, as `database_held`, and fails to obtain the file leases of the working side's
/// blobs, as `workspace_held`, whether the workspace is open or prepared for close. Once the
/// first process has exited, killed or returned, the second opens the database and the
/// workspace, reads the note the first committed, and finds the blob the first kept on both
/// sides.
///
/// The test runs the holder above as a process of its own, once for each state of the
/// workspace and each way of ending the holder. It reads the holder's output up to the line the
/// holder prints once it holds the workspace, requires its own open of the database and its own
/// file leases to fail,
/// ends the holder, by killing it or by closing its standard input, waits for the process to
/// exit, and opens the workspace. The test waits on the holder's output and on its exit alone.
#[test]
fn a_database_one_process_holds_a_workspace_over_is_refused_to_another_until_the_first_exits() {
    for prepared in [false, true] {
        for killed in [true, false] {
            let scratch = tempfile::tempdir().unwrap();
            let place = scratch.path();
            let mut command = Command::new(std::env::current_exe().unwrap());
            command
                .args(["--exact", "the_holder_the_test_runs", "--nocapture"])
                .env(PLACE, place)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped());
            if prepared {
                command.env(PREPARED, "1");
            }
            let mut holder = command.spawn().unwrap();
            let mut output = BufReader::new(holder.stdout.take().unwrap());
            let mut line = String::new();
            while !line.trim_end().ends_with(HOLDING) {
                line.clear();
                let read = output.read_line(&mut line).unwrap();
                assert_ne!(read, 0, "the holder exited before it held the workspace");
            }

            let refused = Database::open(&database_at(place), WriteDurability::System)
                .expect_err("a database another process holds");
            assert!(is_held(&refused), "prepared: {prepared}: {refused:?}");
            let refused =
                FileLeases::open(&working_blobs(place)).expect_err("leases another process holds");
            let reason = refused
                .downcast_ref::<clerkenwell_fs_kernel::KernelError>()
                .and_then(clerkenwell_fs_kernel::KernelError::reason_code);
            assert_eq!(
                reason,
                Some(clerkenwell_fs_kernel::reason_codes::WORKSPACE_HELD),
                "prepared: {prepared}: {refused:#}"
            );

            if killed {
                holder.kill().unwrap();
            } else {
                drop(holder.stdin.take());
            }
            holder.wait().unwrap();

            let state = format!("prepared: {prepared}, killed: {killed}");
            let database = Database::open(&database_at(place), WriteDurability::System)
                .unwrap_or_else(|error| panic!("after the holder exited, {state}: {error:?}"));
            let held = directory(place).held_existing().unwrap();
            let working = working(place, database);
            let kept = working.blobs();
            let files = portable(place, held);
            let carried = files.blobs.clone();
            let workspace = PortableWorkspace::open(&stores(), "notes", working, files)
                .unwrap_or_else(|refusal| panic!("after the holder exited, {state}: {refusal}"));
            let read = workspace.service().read_document(&NOTE, &note()).unwrap();
            assert!(read.is_some(), "{state}");
            for blobs in [kept, carried] {
                assert_eq!(blobs.documents(None, 2).unwrap(), [session()], "{state}");
            }
        }
    }
}
