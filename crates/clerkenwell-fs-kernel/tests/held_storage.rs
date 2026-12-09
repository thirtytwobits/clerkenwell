//! Copyright (c) Scott A Dixon
//!
//! File storage that holds its root to itself.

use clerkenwell_fs_kernel::collaboration_storage::FileCollaborationStorage;
use clerkenwell_fs_kernel::durability::WriteDurability;
use clerkenwell_fs_kernel::{reason_codes, KernelError, WallClock};
use clerkenwell_store::{CollaborationDocumentId, CollaborationStoragePort};
use std::io::{BufRead, BufReader, Read};
use std::path::Path;
use std::process::{Command, Stdio};

/// The environment variable that names the root the holder holds.
const ROOT: &str = "CLERKENWELL_FS_HELD_STORAGE_ROOT";

/// What the holder prints, followed by a line end, once it holds the root.
const HOLDING: &str = "holding the root";

fn storage(root: &Path) -> FileCollaborationStorage {
    FileCollaborationStorage::new(root, WriteDurability::System, WallClock::default()).unwrap()
}

fn is_held(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<KernelError>()
        .and_then(KernelError::reason_code)
        == Some(reason_codes::WORKSPACE_HELD)
}

/// The name of every file and directory under `root`, as its path from `root`, in order.
fn listed(root: &Path) -> Vec<String> {
    let mut names = Vec::new();
    let mut directories = vec![root.to_path_buf()];
    while let Some(directory) = directories.pop() {
        for entry in std::fs::read_dir(&directory).unwrap() {
            let path = entry.unwrap().path();
            names.push(path.strip_prefix(root).unwrap().display().to_string());
            if path.is_dir() {
                directories.push(path);
            }
        }
    }
    names.sort();
    names
}

/// A second hold on a root is refused as `workspace_held` while a storage that holds the root,
/// or a clone of that storage, lives, and is given once none does.
#[test]
fn a_held_root_refuses_a_second_hold_while_the_storage_or_a_clone_of_it_lives() {
    let root = tempfile::tempdir().unwrap();
    let held = storage(root.path()).held().unwrap();
    let clone = held.clone();
    for (holder, what) in [(held, "the storage"), (clone, "a clone of the storage")] {
        let refused = storage(root.path()).held().unwrap_err();
        assert!(is_held(&refused), "while {what} lives: {refused:#}");
        drop(holder);
    }
    storage(root.path()).held().unwrap();
}

/// The hold creates a root that does not exist and adds no file to it: a held root holds, after
/// a write, the files a root that is not held holds after the same write.
#[test]
fn a_hold_adds_no_file_to_the_root() {
    let scratch = tempfile::tempdir().unwrap();
    let (held_root, plain_root) = (scratch.path().join("held"), scratch.path().join("plain"));
    let held = storage(&held_root).held().unwrap();
    assert_eq!(listed(&held_root), Vec::<String>::new());

    let document = CollaborationDocumentId::new("Note", "a");
    for storage in [&held, &storage(&plain_root)] {
        storage
            .compare_and_swap(&document, None, b"kept", &[])
            .unwrap()
            .expect("a swap over no envelope is kept");
    }

    assert_eq!(listed(&held_root), listed(&plain_root));
    let read = held.read(&held.source(&document)).unwrap();
    assert_eq!(read.expect("the envelope").bytes, b"kept");
}

/// The holder the test below runs as a process of its own. Given a root by [`ROOT`], it takes
/// the hold on the root, prints [`HOLDING`], and waits for its standard input to end. Run with
/// no root named, as the test runner runs it, it does nothing.
#[test]
fn the_holder_the_test_runs() {
    let Some(root) = std::env::var_os(ROOT) else {
        return;
    };
    let _held = storage(Path::new(&root)).held().unwrap();
    println!("{HOLDING}");
    std::io::stdin().read_to_end(&mut Vec::new()).unwrap();
}

/// While one process holds a root, a second process that asks for the hold is refused as
/// `workspace_held`, and once the first process has exited the second takes the hold, whether
/// the first was killed or returned.
///
/// The test runs the holder above as a process of its own, once for each way of ending it. It
/// reads the holder's output up to the line the holder prints once it holds the root, requires
/// its own hold to be refused, ends the holder, by killing it or by closing its standard input,
/// waits for the process to exit, and takes the hold. The test waits on the holder's output and
/// on its exit alone.
#[test]
fn a_root_one_process_holds_is_refused_to_another_until_the_first_exits() {
    let scratch = tempfile::tempdir().unwrap();
    let root = scratch.path().join("store");
    for killed in [true, false] {
        let mut holder = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "the_holder_the_test_runs", "--nocapture"])
            .env(ROOT, &root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut output = BufReader::new(holder.stdout.take().unwrap());
        let mut line = String::new();
        while !line.trim_end().ends_with(HOLDING) {
            line.clear();
            let read = output.read_line(&mut line).unwrap();
            assert_ne!(read, 0, "the holder exited before it held the root");
        }

        let refused = storage(&root).held().unwrap_err();
        assert!(is_held(&refused), "{refused:#}");

        if killed {
            holder.kill().unwrap();
        } else {
            drop(holder.stdin.take());
        }
        holder.wait().unwrap();
        let held = storage(&root).held();
        held.unwrap_or_else(|error| panic!("after the holder exited, killed: {killed}: {error:#}"));
    }
}
