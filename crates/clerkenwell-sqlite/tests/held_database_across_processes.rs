//! Copyright (c) Scott A Dixon
//!
//! A database held against another process.
//!
//! These tests are a test binary of their own. A test here does not hold a database while this
//! process starts another.

use clerkenwell_sqlite::{reason_codes, Database, Durability, SqliteCollaborationStorage};
use clerkenwell_store::{CollaborationDocumentId, CollaborationStoragePort, StoreError};
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// The environment variable that names the directory the holder keeps its database in.
const PLACE: &str = "CLERKENWELL_SQLITE_HELD_DATABASE_PLACE";

/// What the holder prints, followed by a line end, once it holds its database.
const HOLDING: &str = "holding the database";

/// The envelope the holder keeps.
const KEPT: &[u8] = b"kept by the holder";

fn database_at(place: &Path) -> PathBuf {
    place.join("notes.sqlite")
}

fn note() -> CollaborationDocumentId {
    CollaborationDocumentId::new("note", "a")
}

fn is_held(error: &StoreError) -> bool {
    error.data.as_ref().and_then(|data| data["code"].as_str()) == Some(reason_codes::DATABASE_HELD)
}

/// The holder the test below runs as a process of its own. Given a place by [`PLACE`], it opens
/// a database there, keeps [`KEPT`] as the envelope of [`note`], prints [`HOLDING`], and waits
/// for its standard input to end. When [`PLACE`] is not set, as when the test runner runs it, it
/// returns at once.
#[test]
fn the_holder_the_test_runs() {
    let Some(place) = std::env::var_os(PLACE) else {
        return;
    };
    let database = Database::open(&database_at(Path::new(&place)), Durability::System).unwrap();
    let storage = SqliteCollaborationStorage::new(database);
    storage
        .compare_and_swap(&note(), None, KEPT, &[])
        .unwrap()
        .unwrap();
    println!("{HOLDING}");
    std::io::stdin().read_to_end(&mut Vec::new()).unwrap();
}

/// While one process holds a database, a second process fails to open it, as `database_held`.
/// Once the first process has exited, killed or returned, the second opens the database and
/// reads the envelope the first kept.
///
/// The test runs the holder above as a process of its own, once for each way of ending it. It
/// reads the holder's output up to the line the holder prints once it holds the database,
/// requires its own open of the database to fail, ends the holder, by killing it or by closing
/// its standard input, waits for the process to exit, and opens the database. The test waits on
/// the holder's output and on its exit alone.
#[test]
fn a_database_one_process_holds_is_refused_to_another_until_the_first_exits() {
    for killed in [true, false] {
        let scratch = tempfile::tempdir().unwrap();
        let place = scratch.path();
        let mut holder = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "the_holder_the_test_runs", "--nocapture"])
            .env(PLACE, place)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut output = BufReader::new(holder.stdout.take().unwrap());
        let mut line = String::new();
        while !line.trim_end().ends_with(HOLDING) {
            line.clear();
            let read = output.read_line(&mut line).unwrap();
            assert_ne!(read, 0, "the holder exited before it held the database");
        }

        let refused = Database::open(&database_at(place), Durability::System)
            .expect_err("a database another process holds");
        assert!(is_held(&refused), "killed: {killed}: {refused:?}");

        if killed {
            holder.kill().unwrap();
        } else {
            drop(holder.stdin.take());
        }
        holder.wait().unwrap();

        let database = Database::open(&database_at(place), Durability::System)
            .unwrap_or_else(|error| panic!("after the holder exited, killed: {killed}: {error:?}"));
        let storage = SqliteCollaborationStorage::new(database);
        let read = storage.read(&storage.source(&note())).unwrap();
        assert_eq!(
            read.map(|stored| stored.bytes).as_deref(),
            Some(KEPT),
            "killed: {killed}"
        );
    }
}
