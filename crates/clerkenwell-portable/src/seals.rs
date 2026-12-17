//! Copyright (c) Scott A Dixon
//!
//! The storage of a workspace's seal and mark, and its adapter over the root directory of a
//! workspace's files.

use cap_std::fs::Dir;
use clerkenwell_fs_kernel::durability::{create_dir_all_synced, write_synced_in, WriteDurability};
use clerkenwell_fs_kernel::files::open_dir;
use clerkenwell_store::{StoreError, StoreResult};
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

/// The storage of a workspace's seal and mark, which a
/// [`PortableWorkspace`](crate::PortableWorkspace) writes. The storage keeps both apart from
/// every document of the workspace.
pub trait SealStorage: Send + Sync + fmt::Debug {
    /// The seal, or `None` when none was ever kept.
    fn seal(&self) -> StoreResult<Option<Vec<u8>>>;

    /// Keeps `bytes` as the seal when the seal is `expected`, and returns whether it kept them.
    /// A seal that is not `expected` is left as it is.
    fn compare_and_seal(&self, expected: Option<&[u8]>, bytes: &[u8]) -> StoreResult<bool>;

    /// The mark, or `None` when none is kept.
    fn mark(&self) -> StoreResult<Option<Vec<u8>>>;

    /// Keeps `bytes` as the mark when the mark is `expected`, and returns whether it kept them.
    /// A mark that is not `expected` is left as it is.
    fn compare_and_mark(&self, expected: Option<&[u8]>, bytes: &[u8]) -> StoreResult<bool>;

    /// Removes the mark when the mark is `expected`, and returns whether it removed it. A mark
    /// that is not `expected` is left as it is.
    fn clear_mark(&self, expected: &[u8]) -> StoreResult<bool>;
}

const SEAL_FILE: &str = "workspace.seal";
const MARK_FILE: &str = "workspace.mark";

/// The seal and the mark of the workspace whose files lie under one root directory, kept as the
/// files `workspace.seal` and `workspace.mark` of that root.
///
/// A read of a root that does not exist finds neither and leaves the root absent; keeping a seal
/// or a mark creates it. Each file is written by a rename and made durable as the storage's
/// durability asks before the write returns. A file is read and written through the root
/// directory: a link there is not followed. Writes through one `FileSeals` run one at a time.
/// The storage does not hold the root against another process.
pub struct FileSeals {
    root: PathBuf,
    durability: WriteDurability,
    writing: Mutex<()>,
}

impl fmt::Debug for FileSeals {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("FileSeals")
            .field("root", &self.root)
            .finish_non_exhaustive()
    }
}

impl FileSeals {
    /// The seal and the mark kept in `root`, whose writes go as far as `durability` asks before
    /// they return.
    pub fn new(root: impl Into<PathBuf>, durability: WriteDurability) -> Self {
        Self {
            root: root.into(),
            durability,
            writing: Mutex::new(()),
        }
    }

    fn failed(&self, name: &str, error: impl fmt::Display) -> StoreError {
        StoreError::internal(format!("{}: {error}", self.root.join(name).display()))
    }

    /// The root directory, or `None` when it does not exist.
    fn root(&self) -> StoreResult<Option<Dir>> {
        match open_dir(&self.root) {
            Ok(root) => Ok(Some(root)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(self.failed("", error)),
        }
    }

    /// The bytes of the regular file `name` of `root`, or `None` when there is none. Anything
    /// else of that name, a link included, is refused unopened.
    fn read_in(&self, root: &Dir, name: &str) -> StoreResult<Option<Vec<u8>>> {
        match root.symlink_metadata(name) {
            Ok(metadata) if metadata.is_file() => root
                .read(name)
                .map(Some)
                .map_err(|error| self.failed(name, error)),
            Ok(_) => Err(self.failed(name, "this is not a regular file")),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(self.failed(name, error)),
        }
    }

    fn read(&self, name: &str) -> StoreResult<Option<Vec<u8>>> {
        match self.root()? {
            Some(root) => self.read_in(&root, name),
            None => Ok(None),
        }
    }

    fn compare_and_write(
        &self,
        name: &str,
        expected: Option<&[u8]>,
        bytes: &[u8],
    ) -> StoreResult<bool> {
        let _turn = self.writing.lock().unwrap_or_else(PoisonError::into_inner);
        create_dir_all_synced(self.durability, &self.root)
            .map_err(|error| self.failed("", error))?;
        let root = self
            .root()?
            .ok_or_else(|| self.failed("", "the root was removed as it was written"))?;
        if self.read_in(&root, name)?.as_deref() != expected {
            return Ok(false);
        }
        write_synced_in(self.durability, &root, Path::new(name), bytes)
            .map_err(|error| self.failed(name, error))?;
        Ok(true)
    }
}

impl SealStorage for FileSeals {
    fn seal(&self) -> StoreResult<Option<Vec<u8>>> {
        self.read(SEAL_FILE)
    }

    fn compare_and_seal(&self, expected: Option<&[u8]>, bytes: &[u8]) -> StoreResult<bool> {
        self.compare_and_write(SEAL_FILE, expected, bytes)
    }

    fn mark(&self) -> StoreResult<Option<Vec<u8>>> {
        self.read(MARK_FILE)
    }

    fn compare_and_mark(&self, expected: Option<&[u8]>, bytes: &[u8]) -> StoreResult<bool> {
        self.compare_and_write(MARK_FILE, expected, bytes)
    }

    fn clear_mark(&self, expected: &[u8]) -> StoreResult<bool> {
        let _turn = self.writing.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(root) = self.root()? else {
            return Ok(false);
        };
        if self.read_in(&root, MARK_FILE)?.as_deref() != Some(expected) {
            return Ok(false);
        }
        root.remove_file(MARK_FILE)
            .map_err(|error| self.failed(MARK_FILE, error))?;
        self.durability
            .sync_dir(&root)
            .map_err(|error| self.failed("", error))?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::conformance::SealHarness;

    /// Builds each storage over a root of its own that does not exist yet.
    struct FileHarness(tempfile::TempDir, std::sync::atomic::AtomicUsize);

    impl FileHarness {
        fn new() -> Self {
            Self(tempfile::tempdir().unwrap(), Default::default())
        }
    }

    impl SealHarness for FileHarness {
        fn seals(&self) -> Box<dyn SealStorage> {
            let next = self.1.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Box::new(FileSeals::new(
                self.0.path().join(next.to_string()),
                WriteDurability::System,
            ))
        }
    }

    crate::seal_storage_conformance!(harness = FileHarness::new());

    /// A read of a root that does not exist finds no seal and no mark and leaves the root
    /// absent, and removing a mark there removes nothing.
    #[test]
    fn a_read_of_a_missing_root_leaves_it_absent() {
        let scratch = tempfile::tempdir().unwrap();
        let root = scratch.path().join("absent");
        let seals = FileSeals::new(&root, WriteDurability::System);
        assert_eq!(seals.seal().unwrap(), None);
        assert_eq!(seals.mark().unwrap(), None);
        assert!(!seals.clear_mark(b"mark").unwrap());
        assert!(!root.exists());
    }

    /// The seal and the mark are files of the root, beside whatever else the root holds.
    #[test]
    fn the_seal_and_the_mark_are_files_of_the_root() {
        let scratch = tempfile::tempdir().unwrap();
        let seals = FileSeals::new(scratch.path(), WriteDurability::System);
        assert!(seals.compare_and_seal(None, b"seal").unwrap());
        assert!(seals.compare_and_mark(None, b"mark").unwrap());
        assert_eq!(
            std::fs::read(scratch.path().join(SEAL_FILE)).unwrap(),
            b"seal"
        );
        assert_eq!(
            std::fs::read(scratch.path().join(MARK_FILE)).unwrap(),
            b"mark"
        );
    }

    /// A link where the seal is kept is refused and not followed.
    #[cfg(unix)]
    #[test]
    fn a_link_where_the_seal_is_kept_is_refused() {
        let scratch = tempfile::tempdir().unwrap();
        let root = scratch.path().join("root");
        std::fs::create_dir(&root).unwrap();
        let elsewhere = scratch.path().join("elsewhere");
        std::fs::write(&elsewhere, b"seal").unwrap();
        std::os::unix::fs::symlink(&elsewhere, root.join(SEAL_FILE)).unwrap();
        let seals = FileSeals::new(&root, WriteDurability::System);
        assert!(seals.seal().is_err());
        assert!(seals.compare_and_seal(Some(b"seal"), b"other").is_err());
        assert_eq!(std::fs::read(&elsewhere).unwrap(), b"seal");
    }
}
