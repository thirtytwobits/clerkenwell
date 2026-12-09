//! Copyright (c) Scott A Dixon
//!
//! What a database holds after the process writing to it is stopped during a write.

use clerkenwell_fs_kernel::durability::WriteDurability;
use clerkenwell_sqlite::{Database, SqliteCollaborationStorage};
use clerkenwell_store::{CollaborationDocumentId, CollaborationStoragePort, JournalPosition};
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Command, Stdio};

/// The environment variable that names the database the writer writes to.
const DATABASE: &str = "CLERKENWELL_SQLITE_STOPPED_WRITE_DATABASE";

/// What the writer prints before each write, followed by the write's turn and a line end.
const WRITING: &str = "writing turn ";

/// How many bytes an envelope holds, which a write spreads over some hundreds of pages.
const SIZE: usize = 1 << 20;

fn document() -> CollaborationDocumentId {
    CollaborationDocumentId::new("note", "a")
}

fn open(path: &Path) -> SqliteCollaborationStorage {
    SqliteCollaborationStorage::new(Database::open(path, WriteDurability::System).unwrap())
}

/// The envelope a writer keeps on its `turn`: the turn, repeated.
fn envelope(turn: u64) -> Vec<u8> {
    turn.to_le_bytes().repeat(SIZE / 8)
}

/// The change a writer logs with the envelope of its `turn`: the turn, as a generation.
fn change(turn: u64) -> [JournalPosition; 1] {
    [JournalPosition {
        incarnation: "first".into(),
        generation: turn,
    }]
}

/// The turn the envelope `bytes` begins with.
fn turn_of(bytes: &[u8]) -> u64 {
    u64::from_le_bytes(bytes[..8].try_into().unwrap())
}

/// The writer the test below runs as a process of its own and stops. Given a database by
/// [`DATABASE`], it reads the envelope there and replaces it with the envelope of each next turn
/// in a loop that never ends, each over the version the write before gave and each logging its
/// turn, printing the turn before it writes. Run with no database named, as the test runner runs
/// it, it does nothing.
#[test]
fn the_writer_the_test_stops() {
    let Some(path) = std::env::var_os(DATABASE) else {
        return;
    };
    let storage = open(Path::new(&path));
    let stored = storage.read(&storage.source(&document())).unwrap().unwrap();
    let (mut version, mut turn) = (stored.version, turn_of(&stored.bytes));
    loop {
        turn += 1;
        println!("{WRITING}{turn}");
        version = storage
            .compare_and_swap(&document(), Some(&version), &envelope(turn), &change(turn))
            .unwrap()
            .unwrap();
    }
}

/// A database reopened after its writer was stopped during a write holds the envelope the write
/// replaced or the envelope it wrote, whole, and its change log holds the entry of each write
/// through the one whose envelope it holds, and of no other.
///
/// The test keeps an envelope and then, eight times, runs the writer above as a process of its
/// own, reads the turns the writer prints, and kills the process on reading the turn that
/// completes a count one higher each round. The writer prints a turn and at once writes a
/// megabyte, so the kill reaches it in that write or in a later one. The test then reads the
/// turns the writer printed before it died, opens the database again, and requires the envelope
/// there to be, byte for byte, that of the last turn printed or that of the turn before it. Each
/// write logs its turn, so the change log must then count from the first turn to the turn of
/// the envelope the database holds. Each round's writer writes over the version the round before
/// left, so the rounds also show that the database takes writes after a stop. The test waits on
/// nothing but the writer's output.
#[test]
fn a_write_the_process_is_stopped_during_leaves_the_envelope_it_replaced_or_the_one_it_wrote() {
    let scratch = tempfile::tempdir().unwrap();
    let path = scratch.path().join("store.sqlite");
    let storage = open(&path);
    storage
        .compare_and_swap(&document(), None, &envelope(0), &change(0))
        .unwrap()
        .unwrap();
    drop(storage);

    for round in 1..=8 {
        let mut writer = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "the_writer_the_test_stops", "--nocapture"])
            .env(DATABASE, &path)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut output = BufReader::new(writer.stdout.take().unwrap());
        let mut printed = Vec::new();
        let mut line = String::new();
        while output.read_line(&mut line).unwrap() != 0 {
            // A line the writer did not finish before it died names no turn.
            let turn = line
                .strip_suffix('\n')
                .and_then(|line| line.rsplit_once(WRITING))
                .map(|(_, turn)| turn.parse::<u64>().unwrap());
            if let Some(turn) = turn {
                printed.push(turn);
                if printed.len() == round {
                    writer.kill().unwrap();
                }
            }
            line.clear();
        }
        writer.wait().unwrap();
        assert!(
            printed.len() >= round,
            "the writer stopped by itself after printing the turns {printed:?}"
        );
        let last = *printed.last().unwrap();

        let storage = open(&path);
        let stored = storage.read(&storage.source(&document())).unwrap().unwrap();
        assert!(
            stored.bytes == envelope(last) || stored.bytes == envelope(last - 1),
            "after the write of turn {last} was stopped, the database holds {} bytes that \
             begin with turn {}",
            stored.bytes.len(),
            turn_of(&stored.bytes)
        );
        let logged: Vec<u64> = storage
            .change_log(0, usize::MAX)
            .unwrap()
            .into_iter()
            .map(|entry| entry.position.expect("a swap's entry").generation)
            .collect();
        assert_eq!(
            logged,
            (0..=turn_of(&stored.bytes)).collect::<Vec<_>>(),
            "the turns logged when the write of turn {last} was stopped"
        );
    }
}
