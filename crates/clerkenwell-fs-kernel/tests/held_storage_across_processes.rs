//! Copyright (c) Scott A Dixon
//!
//! File storage that holds its root against another process.
//!
//! These tests are a test binary of their own. A process that starts another gives the new
//! process, until the new process runs its program, a copy of every descriptor the first has
//! open, and a hold on a root lasts while any copy of its descriptor is open. No test here holds
//! a root while this process starts another.

use clerkenwell_fs_kernel::collaboration_storage::FileCollaborationStorage;
use clerkenwell_fs_kernel::durability::WriteDurability;
use clerkenwell_fs_kernel::{reason_codes, KernelError, WallClock};
use std::io::{BufRead, BufReader, Read};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::SystemTime;

/// The environment variable that names the root the holder holds.
const ROOT: &str = "CLERKENWELL_FS_HELD_STORAGE_ROOT";

/// What the holder prints, followed by a line end, once it holds the root.
const HOLDING: &str = "holding the root";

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
