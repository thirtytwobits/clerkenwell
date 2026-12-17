//! Copyright (c) Scott A Dixon
//!
//! File storage that holds its root to itself.

use clerkenwell_fs_kernel::collaboration_storage::FileCollaborationStorage;
use clerkenwell_fs_kernel::durability::WriteDurability;
use clerkenwell_fs_kernel::{reason_codes, KernelError, WallClock};
use clerkenwell_store::{CollaborationDocumentId, CollaborationStoragePort};
use std::path::Path;
use std::time::SystemTime;

fn storage(root: &Path) -> FileCollaborationStorage {
    let clock = WallClock::new(|| SystemTime::UNIX_EPOCH);
    FileCollaborationStorage::new(root, WriteDurability::System, clock).unwrap()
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

/// A hold that takes only a root that exists refuses a root that does not exist and leaves it
/// absent, and holds a root that exists against a second hold.
#[test]
fn a_hold_of_an_existing_root_does_not_make_the_root() {
    let scratch = tempfile::tempdir().unwrap();
    let root = scratch.path().join("store");

    assert!(storage(&root).held_existing().is_err());
    assert!(!root.exists());

    std::fs::create_dir(&root).unwrap();
    let held = storage(&root).held_existing().unwrap();
    let refused = storage(&root).held().unwrap_err();
    assert!(is_held(&refused), "{refused:#}");
    drop(held);
}
