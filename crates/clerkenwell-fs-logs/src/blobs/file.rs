//! Copyright (c) Scott A Dixon
//!
//! Blobs kept as files people can open: each at
//! `<document directory>/<kind>/<sha256>.<extension>`, reached through the layout's `cap-std`
//! root.

use super::{copy_named, name, require_limit, BlobKinds, BlobReader, BlobStore, CHUNK};
use crate::fault::BlobFault;
use crate::layout::{internal, resource_of, DocumentDir, DocumentLayout};
use crate::types::{BlobKind, BlobRef};
use cap_std::fs::{Dir, Metadata, OpenOptions};
use clerkenwell_fs_kernel::durability::{staged_by_write, WriteDurability};
use clerkenwell_fs_kernel::hashing::Sha256Stream;
use clerkenwell_fs_kernel::leases::{Lease, Leases};
use clerkenwell_fs_kernel::{DocumentId, KernelError, KernelResult};
use std::collections::BTreeSet;
use std::fmt;
use std::fs::File;
use std::io::{self, Read, Seek, Write};
use std::path::PathBuf;
use std::sync::Arc;

/// Blobs kept as files under a document layout, written as durably as the store is told and
/// under the leases it is given.
pub struct FileBlobStore {
    layout: Arc<DocumentLayout>,
    durability: WriteDurability,
    leases: Arc<dyn Leases>,
    kinds: BlobKinds,
}

impl fmt::Debug for FileBlobStore {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("FileBlobStore")
            .field("root", &self.layout.root())
            .field("durability", &self.durability)
            .field("kinds", &self.kinds)
            .finish_non_exhaustive()
    }
}

/// The name of the file holding the blob of `kind` whose digest is `sha256`.
fn file_name(kind: &BlobKind, sha256: &str) -> String {
    format!("{sha256}.{}", kind.extension())
}

/// The digest of the bytes `file` holds from where it is read, read a chunk at a time.
fn file_digest(file: &mut File) -> io::Result<String> {
    let mut digest = Sha256Stream::new();
    let mut buffer = vec![0; CHUNK];
    loop {
        match file.read(&mut buffer) {
            Ok(0) => return Ok(digest.finish()),
            Ok(read) => digest.update(&buffer[..read]),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
}

/// The digest the name of a blob file of `kind` named `file` gives, or `None` when the name is not
/// one this store writes.
fn digest_in_name(kind: &BlobKind, file: &str) -> Option<String> {
    let digest = file.strip_suffix(kind.extension())?.strip_suffix('.')?;
    BlobRef::new(kind.name(), digest)
        .ok()
        .map(|blob| blob.sha256().to_owned())
}

/// A kind's directory within a document, open, and where it lies under the root.
struct KindDir {
    dir: Dir,
    relative: PathBuf,
}

impl FileBlobStore {
    /// Blobs of `kinds` under `layout`, written as durably as `durability` asks and under
    /// `leases`. A kind whose name matches a file the log store names in a document, compared
    /// case-folded, is refused as an invalid request.
    pub fn new(
        layout: Arc<DocumentLayout>,
        durability: WriteDurability,
        leases: Arc<dyn Leases>,
        kinds: BlobKinds,
    ) -> KernelResult<Self> {
        for kind in kinds.iter() {
            if let Some(file) = layout
                .files()
                .find(|file| file.to_lowercase() == kind.name())
            {
                return Err(KernelError::invalid_request(format!(
                    "The blob kind {:?} matches the file {file:?} a log document holds, compared \
                     case-folded.",
                    kind.name()
                )));
            }
        }
        Ok(Self {
            layout,
            durability,
            leases,
            kinds,
        })
    }

    /// The directory of `kind`'s blobs in `document`, resolved through the layout's root as every
    /// directory is, or `None` when it does not exist.
    fn kind_dir(&self, document: &DocumentDir, kind: &BlobKind) -> KernelResult<Option<KindDir>> {
        let relative = document.relative.join(kind.name());
        Ok(self
            .layout
            .open_dir(&relative)?
            .map(|dir| KindDir { dir, relative }))
    }

    /// The metadata of the regular file `file` in `dir`, or `None` when there is none. Anything
    /// else there, a link included, is refused and not followed.
    fn regular(&self, dir: &KindDir, file: &str) -> KernelResult<Option<Metadata>> {
        let path = || self.layout.root().join(&dir.relative).join(file);
        match dir.dir.symlink_metadata(file) {
            Ok(metadata) if metadata.is_file() => Ok(Some(metadata)),
            Ok(_) => Err(internal(
                &path(),
                "a blob is a regular file; this is not followed or opened",
            )),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(internal(&path(), error)),
        }
    }

    /// The regular file `file` in `dir`, open for reading, or `None` when there is none.
    /// Anything else there, a link included, is refused unopened.
    fn open_file(&self, dir: &KindDir, file: &str) -> KernelResult<Option<File>> {
        if self.regular(dir, file)?.is_none() {
            return Ok(None);
        }
        let path = self.layout.root().join(&dir.relative).join(file);
        Ok(Some(
            dir.dir
                .open(file)
                .map_err(|error| internal(&path, error))?
                .into_std(),
        ))
    }

    /// Makes the contents of `file` in `dir` and the directory's entry for it durable, for a file
    /// the store finds holding a blob's bytes already. The file is opened for writing, which a
    /// flush needs on Windows, and nothing is written.
    fn settle_file(&self, dir: &KindDir, file: &str) -> KernelResult<()> {
        let path = self.layout.root().join(&dir.relative).join(file);
        let mut options = OpenOptions::new();
        options.read(true).write(true);
        let opened = dir
            .dir
            .open_with(file, &options)
            .map_err(|error| internal(&path, error))?
            .into_std();
        self.durability
            .sync(&opened)
            .map_err(|error| internal(&path, error))?;
        drop(opened);
        self.durability
            .sync_dir(&dir.dir)
            .map_err(|error| internal(&self.layout.root().join(&dir.relative), error))
    }

    /// Writes the `size` bytes `source` gives to the new file `staged` in `dir` a chunk at a time,
    /// synced, and returns their digest.
    fn stage(
        &self,
        dir: &KindDir,
        staged: &str,
        size: u64,
        source: &mut dyn Read,
    ) -> KernelResult<String> {
        let path = self.layout.root().join(&dir.relative).join(staged);
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        let mut opened = dir
            .dir
            .open_with(staged, &options)
            .map_err(|error| internal(&path, error))?
            .into_std();
        let sha256 = copy_named(source, size, |chunk| {
            opened
                .write_all(chunk)
                .map_err(|error| internal(&path, error))
        })?;
        self.durability
            .sync(&opened)
            .map_err(|error| internal(&path, error))?;
        Ok(sha256)
    }

    /// Puts the staged file `staged` in `dir` in place as `file`, the blob `blob`, durable as the
    /// store asks once it returns. A file present with the blob's bytes is settled and the staged
    /// file removed; any other file present is replaced.
    fn place(&self, dir: &KindDir, staged: &str, file: &str, blob: &BlobRef) -> KernelResult<()> {
        let path = |name: &str| self.layout.root().join(&dir.relative).join(name);
        let held = match self.open_file(dir, file)? {
            Some(mut held) => {
                file_digest(&mut held).map_err(|error| internal(&path(file), error))?
                    == blob.sha256()
            }
            None => false,
        };
        if held {
            // The file may be one a put renamed into place and failed to sync the entry of, or
            // one the owner put there by hand. Both are settled, so a put that succeeds has left
            // a durable blob.
            dir.dir
                .remove_file(staged)
                .map_err(|error| internal(&path(staged), error))?;
            return self.settle_file(dir, file);
        }
        dir.dir
            .rename(staged, &dir.dir, file)
            .map_err(|error| internal(&path(file), error))?;
        self.durability
            .sync_dir(&dir.dir)
            .map_err(|error| internal(&self.layout.root().join(&dir.relative), error))
    }

    /// Whether `document` holds a blob of any registered kind.
    fn holds_a_blob(&self, document: &DocumentDir) -> KernelResult<bool> {
        for kind in self.kinds.iter() {
            if !self.blobs_of(document, kind)?.is_empty() {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Every document of `entity` whose directory holds a blob. An entry of the entity's
    /// directory that is not a directory the layout names for a resource is passed over: the
    /// layout's other stores keep their own entries there.
    fn documents_of(&self, entity: &str) -> KernelResult<Vec<DocumentId>> {
        let Some((dir, relative)) = self.layout.entity_dir(entity)? else {
            return Ok(Vec::new());
        };
        let directory = self.layout.root().join(relative);
        let mut documents = Vec::new();
        for entry in dir.entries().map_err(|error| internal(&directory, error))? {
            let entry = entry.map_err(|error| internal(&directory, error))?;
            let is_dir = entry
                .file_type()
                .map_err(|error| internal(&directory, error))?
                .is_dir();
            let Some(resource) = entry
                .file_name()
                .to_str()
                .filter(|_| is_dir)
                .and_then(resource_of)
            else {
                continue;
            };
            let document = DocumentId::new(entity, resource);
            let Some(held) = self.layout.document_dir(&document)? else {
                continue;
            };
            if self.holds_a_blob(&held)? {
                documents.push(document);
            }
        }
        Ok(documents)
    }

    /// Every blob of `kind` in `document`, in digest order. An entry the store did not write is
    /// refused unopened; a file a write staged and did not finish is passed over.
    fn blobs_of(&self, document: &DocumentDir, kind: &BlobKind) -> KernelResult<Vec<BlobRef>> {
        let Some(dir) = self.kind_dir(document, kind)? else {
            return Ok(Vec::new());
        };
        let directory = self.layout.root().join(&dir.relative);
        let mut blobs = Vec::new();
        for entry in dir
            .dir
            .entries()
            .map_err(|error| internal(&directory, error))?
        {
            let entry = entry.map_err(|error| internal(&directory, error))?;
            let regular = entry
                .file_type()
                .map_err(|error| internal(&directory, error))?
                .is_file();
            let file = entry.file_name().into_string().ok().filter(|_| regular);
            let Some(file) = file else {
                return Err(internal(
                    &directory.join(entry.file_name()),
                    "this store did not write this entry",
                ));
            };
            if staged_by_write(&file) {
                continue;
            }
            let Some(digest) = digest_in_name(kind, &file) else {
                return Err(internal(
                    &directory.join(file),
                    "this store did not write this entry",
                ));
            };
            blobs.push(BlobRef::new(kind.name(), digest).expect("a kind and a digest"));
        }
        blobs.sort();
        Ok(blobs)
    }
}

impl BlobStore for FileBlobStore {
    fn put_from(
        &self,
        lease: &Lease,
        kind: &str,
        size: u64,
        source: &mut dyn Read,
    ) -> KernelResult<BlobRef> {
        let kind = self.kinds.get(kind)?.clone();
        self.leases.as_ref().fenced(lease, || {
            let document = self
                .layout
                .create_document_dir(self.durability, lease.document())?;
            let dir = KindDir {
                dir: self
                    .layout
                    .create_dir(self.durability, &document.relative, kind.name())?,
                relative: document.relative.join(kind.name()),
            };
            // The staged file is named as a write stages one, so a put that stops before the
            // rename leaves a file `list` passes over.
            let staged = format!("blob.{}.tmp", uuid::Uuid::new_v4());
            let placed = self.stage(&dir, &staged, size, source).and_then(|sha256| {
                let blob = name(&kind, sha256);
                self.place(&dir, &staged, &file_name(&kind, blob.sha256()), &blob)?;
                Ok(blob)
            });
            if placed.is_err() {
                let _ = dir.dir.remove_file(&staged);
            }
            placed
        })
    }

    fn open(&self, document: &DocumentId, blob: &BlobRef) -> KernelResult<Option<BlobReader>> {
        let kind = self.kinds.get(blob.kind())?;
        let Some(directory) = self.layout.document_dir(document)? else {
            return Ok(None);
        };
        let Some(dir) = self.kind_dir(&directory, kind)? else {
            return Ok(None);
        };
        let file = file_name(kind, blob.sha256());
        let Some(mut opened) = self.open_file(&dir, &file)? else {
            return Ok(None);
        };
        let path = || self.layout.root().join(&dir.relative).join(&file);
        if file_digest(&mut opened).map_err(|error| internal(&path(), error))? != blob.sha256() {
            return Err(BlobFault::Corrupt(blob.clone()).error(document));
        }
        opened.rewind().map_err(|error| internal(&path(), error))?;
        Ok(Some(BlobReader::new(
            document.clone(),
            blob.clone(),
            Box::new(opened),
        )))
    }

    fn size(&self, document: &DocumentId, blob: &BlobRef) -> KernelResult<Option<u64>> {
        let kind = self.kinds.get(blob.kind())?;
        let Some(directory) = self.layout.document_dir(document)? else {
            return Ok(None);
        };
        let Some(dir) = self.kind_dir(&directory, kind)? else {
            return Ok(None);
        };
        Ok(self
            .regular(&dir, &file_name(kind, blob.sha256()))?
            .map(|metadata| metadata.len()))
    }

    fn list(
        &self,
        document: &DocumentId,
        after: Option<&BlobRef>,
        limit: usize,
    ) -> KernelResult<Vec<BlobRef>> {
        require_limit(limit, "blobs")?;
        let Some(document) = self.layout.document_dir(document)? else {
            return Ok(Vec::new());
        };
        let mut blobs = Vec::new();
        for kind in self.kinds.iter() {
            blobs.extend(self.blobs_of(&document, kind)?);
        }
        Ok(blobs
            .into_iter()
            .filter(|blob| after.is_none_or(|after| blob > after))
            .take(limit)
            .collect())
    }

    fn documents(&self, after: Option<&DocumentId>, limit: usize) -> KernelResult<Vec<DocumentId>> {
        require_limit(limit, "documents")?;
        let mut documents = Vec::new();
        for entity in self.layout.entities() {
            documents.extend(self.documents_of(entity)?);
        }
        documents.sort();
        Ok(documents
            .into_iter()
            .filter(|document| after.is_none_or(|after| document > after))
            .take(limit)
            .collect())
    }

    fn settle(&self, document: &DocumentId, blob: &BlobRef) -> KernelResult<()> {
        let kind = self.kinds.get(blob.kind())?;
        let Some(directory) = self.layout.document_dir(document)? else {
            return Ok(());
        };
        let Some(dir) = self.kind_dir(&directory, kind)? else {
            return Ok(());
        };
        let file = file_name(kind, blob.sha256());
        match self.regular(&dir, &file)? {
            Some(_) => self.settle_file(&dir, &file),
            None => Ok(()),
        }
    }

    fn remove(&self, lease: &Lease, blobs: &[BlobRef]) -> KernelResult<()> {
        for blob in blobs {
            self.kinds.get(blob.kind())?;
        }
        self.leases.as_ref().fenced(lease, || {
            let Some(document) = self.layout.document_dir(lease.document())? else {
                return Ok(());
            };
            // Every named blob's directory is synced, present or not: a removal that unlinked
            // the file and failed before the sync is settled when it is repeated.
            let mut directories = BTreeSet::new();
            for blob in blobs {
                let kind = self.kinds.get(blob.kind())?;
                let Some(dir) = self.kind_dir(&document, kind)? else {
                    continue;
                };
                let file = file_name(kind, blob.sha256());
                match dir.dir.remove_file(&file) {
                    Ok(()) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(error) => {
                        return Err(internal(
                            &self.layout.root().join(&dir.relative).join(file),
                            error,
                        ))
                    }
                }
                directories.insert(dir.relative);
            }
            for directory in directories {
                self.layout.sync(self.durability, &directory)?;
            }
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::conformance::blobs::{kinds, BlobBreaker, BlobHarness, MemoryBlobHarness};
    use crate::layout::{entity_directory_name, resource_directory_name};
    use clerkenwell_fs_kernel::clock::Moment;
    use clerkenwell_fs_kernel::hashing::sha256_hex;
    use clerkenwell_fs_kernel::leases::{LeaseHolder, MemoryLeases};

    /// A store over a scratch root, which the harness holds while the test runs, whose layout
    /// registers `entity` with the log files `files`.
    struct FileHarness {
        root: tempfile::TempDir,
        entity: &'static str,
        files: &'static [&'static str],
    }

    impl FileHarness {
        /// A store of log documents.
        fn new() -> Self {
            Self {
                root: tempfile::tempdir().unwrap(),
                entity: "Log",
                files: &["head.json", "log.ndjson"],
            }
        }

        /// A store of collaborative documents' blobs, whose entity holds no log files.
        fn collaborative() -> Self {
            Self {
                entity: "Note",
                files: &[],
                ..Self::new()
            }
        }

        fn layout(&self) -> Arc<DocumentLayout> {
            Arc::new(
                DocumentLayout::open(self.root.path())
                    .unwrap()
                    .with_entity(self.entity, self.files.iter().copied())
                    .unwrap(),
            )
        }

        /// The file the suite's layout keeps `blob` of `document` in.
        fn path(&self, document: &DocumentId, blob: &BlobRef) -> PathBuf {
            let extension = match blob.kind() {
                "capture" => "png",
                "text" => "txt",
                other => panic!("the suite registers no kind {other}"),
            };
            self.root
                .path()
                .join(entity_directory_name(document.entity()).unwrap())
                .join(resource_directory_name(document.resource()).unwrap())
                .join(blob.kind())
                .join(format!("{}.{extension}", blob.sha256()))
        }
    }

    impl BlobHarness for FileHarness {
        fn store(&self, leases: Arc<dyn Leases>, kinds: BlobKinds) -> Box<dyn BlobStore> {
            Box::new(
                FileBlobStore::new(self.layout(), WriteDurability::System, leases, kinds).unwrap(),
            )
        }

        fn entity(&self) -> &str {
            self.entity
        }
    }

    impl BlobBreaker for FileHarness {
        fn corrupt(&self, document: &DocumentId, blob: &BlobRef) {
            let path = self.path(document, blob);
            let inverted: Vec<u8> = std::fs::read(&path)
                .unwrap()
                .into_iter()
                .map(|byte| !byte)
                .collect();
            std::fs::write(path, inverted).unwrap();
        }

        fn delete(&self, document: &DocumentId, blob: &BlobRef) {
            std::fs::remove_file(self.path(document, blob)).unwrap();
        }
    }

    crate::blob_store_conformance!(harness = FileHarness::new());
    crate::blob_store_conformance!(broken = FileHarness::new());

    /// The suite over collaborative documents.
    mod collaborative {
        use super::*;

        crate::blob_store_conformance!(harness = FileHarness::collaborative());
        crate::blob_store_conformance!(broken = FileHarness::collaborative());
    }

    /// The copy rules from files to memory.
    mod copied_to_memory {
        use super::*;

        crate::blob_copy_conformance!(
            from = FileHarness::new(),
            to = MemoryBlobHarness { entity: "Log" }
        );
        crate::blob_copy_conformance!(
            broken = FileHarness::new(),
            to = MemoryBlobHarness { entity: "Log" }
        );
    }

    /// The copy rules from memory to files.
    mod copied_from_memory {
        use super::*;

        crate::blob_copy_conformance!(
            from = MemoryBlobHarness { entity: "Log" },
            to = FileHarness::new()
        );
    }

    /// The copy rules from files to files, over collaborative documents.
    mod copied_to_files {
        use super::*;

        crate::blob_copy_conformance!(
            from = FileHarness::collaborative(),
            to = FileHarness::collaborative()
        );
    }

    fn document(resource: &str) -> DocumentId {
        DocumentId::new("Log", resource)
    }

    /// Leases on a clock that never moves.
    fn leases() -> Arc<MemoryLeases> {
        Arc::new(MemoryLeases::new(
            std::time::Duration::from_secs(60),
            || Moment::ORIGIN,
        ))
    }

    /// A store and a lease over `document`.
    fn open(harness: &FileHarness, document: &DocumentId) -> (Box<dyn BlobStore>, Lease) {
        let leases = leases();
        let lease = leases
            .acquire(document, &LeaseHolder::new("test"))
            .unwrap()
            .unwrap();
        (harness.store(leases, kinds()), lease)
    }

    #[test]
    fn a_blob_is_a_file_people_can_open_under_the_encoded_resource() {
        let harness = FileHarness::new();
        let document = document("Turn 1");
        let (store, lease) = open(&harness, &document);
        let blob = store.put(&lease, "capture", b"pixels").unwrap();
        let path = harness.path(&document, &blob);
        assert_eq!(std::fs::read(&path).unwrap(), b"pixels");
        assert!(path.ends_with(format!(
            "log/%54urn%201/capture/{}.png",
            sha256_hex(b"pixels")
        )));
    }

    #[test]
    fn a_kind_matching_a_file_the_log_store_names_is_refused() {
        let root = tempfile::tempdir().unwrap();
        let layout = Arc::new(
            DocumentLayout::open(root.path())
                .unwrap()
                .with_entity("Log", ["Capture"])
                .unwrap(),
        );
        assert!(FileBlobStore::new(layout, WriteDurability::System, leases(), kinds()).is_err());
    }

    #[test]
    fn two_spellings_of_a_resource_are_two_documents() {
        let harness = FileHarness::new();
        let (upper, lower) = (document("Turn"), document("turn"));
        let leases = leases();
        let store = harness.store(leases.clone(), kinds());
        let lease = |document| {
            leases
                .acquire(document, &LeaseHolder::new("test"))
                .unwrap()
                .unwrap()
        };
        let blob = store.put(&lease(&upper), "capture", b"one").unwrap();
        assert_eq!(store.list(&lower, None, usize::MAX).unwrap(), []);
        assert_eq!(store.get(&lower, &blob).unwrap(), None);
        store
            .remove(&lease(&lower), std::slice::from_ref(&blob))
            .unwrap();
        assert_eq!(
            store.list(&upper, None, usize::MAX).unwrap(),
            std::slice::from_ref(&blob)
        );
    }

    #[test]
    fn an_entry_the_store_did_not_write_is_refused_and_a_staged_file_is_passed_over() {
        let harness = FileHarness::new();
        let document = document("turn-1");
        let (store, lease) = open(&harness, &document);
        let blob = store.put(&lease, "capture", b"one").unwrap();
        let directory = harness.path(&document, &blob);
        let directory = directory.parent().unwrap();
        let staged = directory.join(format!("{}.{}.tmp", blob.sha256(), uuid::Uuid::new_v4()));
        std::fs::write(&staged, b"half").unwrap();
        assert_eq!(
            store.list(&document, None, usize::MAX).unwrap(),
            std::slice::from_ref(&blob)
        );
        std::fs::write(directory.join("notes.png"), b"stray").unwrap();
        assert!(store.list(&document, None, usize::MAX).is_err());
        assert_eq!(
            store.get(&document, &blob).unwrap().as_deref(),
            Some(&b"one"[..])
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_link_where_a_blob_should_be_is_refused_unopened() {
        let harness = FileHarness::new();
        let document = document("turn-1");
        let (store, lease) = open(&harness, &document);
        let blob = store.put(&lease, "capture", b"one").unwrap();
        let other = BlobRef::new("capture", sha256_hex(b"two")).unwrap();
        // A link beside the blob, to the blob itself. Its target is a regular file within the
        // root, and it is still refused, as `list` refuses it.
        std::os::unix::fs::symlink(
            harness.path(&document, &blob),
            harness.path(&document, &other),
        )
        .unwrap();
        assert!(store.get(&document, &other).is_err());
        assert!(store.size(&document, &other).is_err());
        assert!(store
            .check(&document, std::slice::from_ref(&other))
            .is_err());
        assert!(store.list(&document, None, usize::MAX).is_err());
        assert!(store.put(&lease, "capture", b"two").is_err());
        assert_eq!(
            store.get(&document, &blob).unwrap().as_deref(),
            Some(&b"one"[..])
        );
    }

    // A log document whose directory holds the log store's files and no blob is not among the
    // store's documents. The test writes a head into a document's directory as the log store
    // would, beside a document that holds a blob.
    #[test]
    fn a_log_document_that_holds_no_blob_is_not_listed() {
        let harness = FileHarness::new();
        let held = document("held");
        let (store, lease) = open(&harness, &held);
        let blob = store.put(&lease, "capture", b"one").unwrap();
        let entity = harness.path(&held, &blob);
        let entity = entity.ancestors().nth(3).unwrap();
        let records = entity.join(resource_directory_name("records").unwrap());
        std::fs::create_dir(&records).unwrap();
        std::fs::write(records.join("head.json"), b"{}").unwrap();
        assert_eq!(store.documents(None, usize::MAX).unwrap(), [held]);
    }

    // An entry of an entity's directory that the layout did not write for a resource is passed
    // over: a file, a directory whose name no resource encodes to, and, on Unix, a link to a
    // document's directory. The test makes each beside a document that holds a blob.
    #[test]
    fn entries_the_layout_did_not_write_are_not_documents() {
        let harness = FileHarness::new();
        let held = document("held");
        let (store, lease) = open(&harness, &held);
        let blob = store.put(&lease, "capture", b"one").unwrap();
        let path = harness.path(&held, &blob);
        let entity = path.ancestors().nth(3).unwrap();
        std::fs::write(entity.join(resource_directory_name("file").unwrap()), b"x").unwrap();
        std::fs::create_dir(entity.join("Not Encoded")).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(
            path.ancestors().nth(2).unwrap(),
            entity.join(resource_directory_name("link").unwrap()),
        )
        .unwrap();
        assert_eq!(store.documents(None, usize::MAX).unwrap(), [held]);
    }

    #[cfg(unix)]
    #[test]
    fn a_link_leaving_the_root_is_not_followed() {
        let harness = FileHarness::new();
        let document = document("turn-1");
        let (store, lease) = open(&harness, &document);
        store.put(&lease, "capture", b"one").unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        let outside = elsewhere.path().join("elsewhere.png");
        std::fs::write(&outside, b"elsewhere").unwrap();
        let linked = BlobRef::new("capture", sha256_hex(b"elsewhere")).unwrap();
        std::os::unix::fs::symlink(&outside, harness.path(&document, &linked)).unwrap();
        assert!(store.get(&document, &linked).is_err());
        assert!(store.size(&document, &linked).is_err());
        assert!(store
            .check(&document, std::slice::from_ref(&linked))
            .is_err());
        assert!(store.list(&document, None, usize::MAX).is_err());
        assert!(store.put(&lease, "capture", b"elsewhere").is_err());
        assert_eq!(std::fs::read(&outside).unwrap(), b"elsewhere");

        let text = harness
            .path(&document, &linked)
            .parent()
            .unwrap()
            .with_file_name("text");
        std::os::unix::fs::symlink(elsewhere.path(), &text).unwrap();
        assert!(store.put(&lease, "text", b"one").is_err());
        assert!(store
            .get(
                &document,
                &BlobRef::new("text", sha256_hex(b"one")).unwrap()
            )
            .is_err());
    }

    /// The names of the entries in the directory of `kind` in `document`, sorted.
    fn entries(harness: &FileHarness, document: &DocumentId, kind: &str) -> Vec<String> {
        let blob = BlobRef::new(kind, sha256_hex(b"")).unwrap();
        let path = harness.path(document, &blob);
        let mut names: Vec<String> = std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    /// A source of `bytes` that panics once it has given them, as a process stops partway through
    /// a put.
    struct Stopping<'a>(&'a [u8]);

    impl Read for Stopping<'_> {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            if self.0.is_empty() {
                panic!("the process stops");
            }
            self.0.read(buffer)
        }
    }

    // A put from a reader and a put of the same bytes whole leave one file in the kind's
    // directory: the blob's.
    #[test]
    fn a_put_from_a_reader_and_a_put_whole_leave_one_file() {
        let harness = FileHarness::new();
        let document = document("turn-1");
        let (store, lease) = open(&harness, &document);
        let blob = store
            .put_from(&lease, "capture", 6, &mut &b"pixels"[..])
            .unwrap();
        assert_eq!(store.put(&lease, "capture", b"pixels").unwrap(), blob);
        assert_eq!(
            entries(&harness, &document, "capture"),
            [format!("{}.png", blob.sha256())]
        );
    }

    // A put whose source fails removes the file it staged.
    #[test]
    fn a_put_whose_source_fails_leaves_no_file() {
        struct Failing;
        impl Read for Failing {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                Err(io::Error::other("the source failed"))
            }
        }
        let harness = FileHarness::new();
        let document = document("turn-1");
        let (store, lease) = open(&harness, &document);
        assert!(store.put_from(&lease, "capture", 6, &mut Failing).is_err());
        assert_eq!(
            entries(&harness, &document, "capture"),
            Vec::<String>::new()
        );
    }

    // A put that stops partway leaves no blob: a store opened afresh over the same root lists
    // none, and the blob of the bytes is absent. The source panics after giving more than a
    // chunk, which unwinds through the put before it names the file; the staged file left in the
    // kind's directory shows the put stopped partway.
    #[test]
    fn a_put_stopped_partway_leaves_no_blob() {
        let harness = FileHarness::new();
        let document = document("turn-1");
        let bytes = vec![7; CHUNK + 1];
        let size = u64::try_from(bytes.len() * 2).unwrap();
        let (store, lease) = open(&harness, &document);
        let stopped = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            store.put_from(&lease, "capture", size, &mut Stopping(&bytes))
        }));
        assert!(stopped.is_err());
        let staged = entries(&harness, &document, "capture");
        assert!(
            staged.len() == 1 && staged_by_write(&staged[0]),
            "{staged:?}"
        );
        let (reopened, _) = open(&harness, &document);
        assert_eq!(reopened.list(&document, None, usize::MAX).unwrap(), []);
        assert_eq!(
            reopened
                .get(
                    &document,
                    &BlobRef::new("capture", sha256_hex(&bytes)).unwrap()
                )
                .unwrap(),
            None
        );
    }
}
