//! Copyright (c) Scott A Dixon
//!
//! A workspace kept in agreement between a working storage and portable files.
//!
//! A [`PortableWorkspace`] is one store edited in a
//! [`WorkingStorage`] and copied into [`PortableFiles`]. The files hold a
//! seal, which names a verified state of the workspace and the seal before
//! it, and, while a working storage writes changes after that state, a mark,
//! which names the working storage and the seal it started from. The working
//! storage holds a record of the seal it last agreed with the files and of
//! the position in its change log the files have reached. The seal and the
//! mark are kept in a [`SealStorage`] at the root of the files, apart from
//! every document, so no digest of the workspace's state covers them.

#[cfg(any(test, feature = "conformance"))]
pub mod conformance;
mod seals;
#[cfg(feature = "testing")]
pub mod testing;

pub use seals::{FileSeals, SealStorage};

use clerkenwell_fs_kernel::hashing::sha256_hex;
use clerkenwell_store::{
    CollaborationService, CollaborationStoragePort, CollaborationStores, DifferingDocument,
    DocumentDifference, NewerChanges, StoreError, StoreResult, WorkingStorage,
};
use serde::{Deserialize, Serialize};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

/// The format of the seal, the mark and the record this release writes and
/// reads.
const FORMAT: u32 = 1;

/// The portable files of a workspace: the storage its store's documents are
/// copied into, and the storage of its seal and mark.
#[derive(Debug, Clone)]
pub struct PortableFiles {
    /// The storage the store's documents are copied into.
    pub documents: Arc<dyn CollaborationStoragePort>,
    /// The storage of the workspace's seal and mark.
    pub seals: Arc<dyn SealStorage>,
}

impl PortableFiles {
    /// The files whose documents `documents` keeps and whose seal and mark
    /// `seals` keeps.
    pub fn new(
        documents: impl CollaborationStoragePort + 'static,
        seals: impl SealStorage + 'static,
    ) -> Self {
        Self {
            documents: Arc::new(documents),
            seals: Arc::new(seals),
        }
    }
}

/// A verified state of a store, and the seal before it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Seal {
    format: u32,
    /// The name the store is registered under.
    store: String,
    /// The identity the store was given when it was created.
    identity: String,
    /// The digest of the sealed state, as
    /// [`CollaborationService::digest_of_storage`] computes it.
    digest: String,
    /// The seal this seal follows, by the SHA-256 of its bytes.
    predecessor: Option<String>,
}

/// The working storage that writes changes after a seal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Mark {
    format: u32,
    /// The identity of the working storage.
    database: String,
    /// The seal the working storage started from, by the SHA-256 of its
    /// bytes.
    seal: String,
}

/// What a working storage records of its portable files.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    format: u32,
    /// The seal last agreed with the portable files, by the SHA-256 of its
    /// bytes.
    seal: String,
    /// The identity of the store the seal names.
    identity: String,
    /// The position in the working storage's change log the portable files
    /// have reached, or `None` when the next write of the files compares
    /// every document.
    cursor: Option<u64>,
    /// Whether the portable files hold this working storage's mark.
    marked: bool,
}

fn encoded(value: &impl Serialize) -> StoreResult<Vec<u8>> {
    serde_json::to_vec(value).map_err(|error| {
        StoreError::internal(format!(
            "Could not encode portable workspace metadata: {error}"
        ))
    })
}

/// Why a [`PortableWorkspace`] refuses: `code` is the `code` of the error's data.
fn refused(code: &str, message: String) -> StoreError {
    StoreError::conflict(message).with_data(serde_json::json!({ "code": code }))
}

fn in_use(what: &str) -> StoreError {
    refused(
        "portable_storage_in_use",
        format!("A portable workspace is created in unused storage, and {what}."),
    )
}

/// The code of a refusal of files another writer changed.
const FILES_CHANGED: &str = "portable_files_changed";

fn changed(what: &str) -> StoreError {
    refused(
        FILES_CHANGED,
        format!("Another writer changed the portable files: {what}."),
    )
}

fn incomplete(what: &str) -> StoreError {
    refused(
        "portable_files_incomplete",
        format!("The portable files are not whole: {what}."),
    )
}

/// The format a piece of metadata declares.
#[derive(Deserialize)]
struct Declared {
    format: u32,
}

/// The seal, the mark or the record `bytes` hold, refused when the bytes
/// declare another format than this release reads or are no such metadata.
fn metadata<T: serde::de::DeserializeOwned>(what: &str, bytes: &[u8]) -> StoreResult<T> {
    let corrupt = |error: serde_json::Error| {
        refused(
            "portable_metadata_corrupt",
            format!("The portable workspace's {what} cannot be read: {error}."),
        )
    };
    let declared: Declared = serde_json::from_slice(bytes).map_err(corrupt)?;
    if declared.format != FORMAT {
        return Err(refused(
            "portable_format_unsupported",
            format!(
                "The portable workspace's {what} is in format {}, and this release reads format {FORMAT}.",
                declared.format
            ),
        ));
    }
    serde_json::from_slice(bytes).map_err(corrupt)
}

/// Why [`PortableWorkspace::open`] or [`PortableWorkspace::take_over`] refuses.
#[derive(Debug, Clone)]
pub struct PortableRefusal {
    /// The refusal, whose data holds its `code`, or the failure of a storage.
    pub error: StoreError,
    /// Each document that differs between the working storage, as the store
    /// of a [`CollaborationService::compare`], and the files, as its copy,
    /// when the refusal compared them.
    pub differences: Vec<DifferingDocument>,
}

impl From<StoreError> for PortableRefusal {
    fn from(error: StoreError) -> Self {
        Self {
            error,
            differences: Vec::new(),
        }
    }
}

impl std::fmt::Display for PortableRefusal {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.error.fmt(formatter)
    }
}

impl std::error::Error for PortableRefusal {}

/// Brings `local` and `files` to agree on the store `name`, as
/// [`PortableWorkspace::open`] describes, or refuses.
fn reconcile(
    stores: &CollaborationStores,
    name: &str,
    local: &Arc<dyn WorkingStorage>,
    files: &PortableFiles,
    take_over: bool,
) -> Result<(), PortableRefusal> {
    let seal_bytes = files.seals.seal()?.ok_or_else(|| {
        refused(
            "portable_files_unsealed",
            "The portable files hold no seal, so they hold no portable workspace.".to_string(),
        )
    })?;
    let seal: Seal = metadata("seal", &seal_bytes)?;
    let replaced = |held: &str| {
        refused(
            "portable_files_replaced",
            format!("The portable files hold {held}, not the store that is opened."),
        )
    };
    if seal.store != name {
        return Err(replaced(&format!("the store \"{}\"", seal.store)).into());
    }
    let sealed = sha256_hex(&seal_bytes);
    let mark_bytes = files.seals.mark()?;
    let mark: Option<Mark> = mark_bytes
        .as_deref()
        .map(|bytes| metadata("mark", bytes))
        .transpose()?;
    // A mark of the seal before the files' seal is of a writer that sealed
    // the files and stopped before it removed its mark.
    let stale = mark.as_ref().is_some_and(|mark| mark.seal != sealed);
    if stale && seal.predecessor != mark.as_ref().map(|mark| mark.seal.clone()) {
        return Err(changed("their mark names a seal their seal does not follow").into());
    }
    let identity = local.identity()?;
    let marker = mark.as_ref().filter(|_| !stale).map(|mark| &mark.database);
    let ours = marker == Some(&identity);
    let other = marker.is_some() && !ours;

    let files_service = stores.unregistered(name, files.documents.clone());
    if !files_service.verify_storage()?.is_empty() {
        return Err(incomplete("a document they hold is not whole").into());
    }
    let files_digest = files_service.digest_of_storage()?;
    if marker.is_none() && files_digest != seal.digest {
        return Err(incomplete("they do not hold the state their seal names").into());
    }

    let record_bytes = local.record()?;
    // Where the working storage's change log ends before the working
    // storage is read. A change kept after this point follows the cursor
    // that is recorded, and stops an adoption.
    let local_service = stores.unregistered(name, local.clone());
    let end = local_service.log_end()?;
    let record: Option<Record> = match &record_bytes {
        Some(bytes) => Some(metadata("record", bytes)?),
        None if local.entities()?.is_empty() && local.change_log(0, 1)?.is_empty() => None,
        None => {
            return Err(refused(
                "portable_working_damaged",
                "The working storage holds documents and no record of its portable files."
                    .to_string(),
            )
            .into())
        }
    };
    if record
        .as_ref()
        .is_some_and(|record| record.identity != seal.identity)
    {
        return Err(replaced("another store of the same name").into());
    }
    let marked = |differences: Vec<DifferingDocument>| PortableRefusal {
        error: refused(
            "portable_files_marked",
            "The portable files hold the mark of another working storage.".to_string(),
        ),
        differences,
    };

    // Takes the files for this working storage: removes a mark its writer
    // left behind a seal, and replaces another working storage's mark.
    // Returns whether the files then hold this working storage's mark.
    let take = || -> StoreResult<bool> {
        match &mark_bytes {
            Some(left) if stale => {
                if !files.seals.clear_mark(left)? {
                    return Err(changed("their mark changed as they were opened"));
                }
                Ok(false)
            }
            Some(theirs) if other => {
                let mark = encoded(&Mark {
                    format: FORMAT,
                    database: identity.clone(),
                    seal: sealed.clone(),
                })?;
                if !files.seals.compare_and_mark(Some(theirs), &mark)? {
                    return Err(changed("their mark changed as they were opened"));
                }
                Ok(true)
            }
            _ => Ok(ours),
        }
    };
    // Replaces what the working storage holds with a copy of the files.
    let rebuild = || -> StoreResult<()> {
        let staging: Arc<dyn WorkingStorage> = Arc::from(local.replacement()?);
        let staged = stores.unregistered(name, staging.clone());
        files_service.copy_to(staging.as_ref(), None)?;
        if !staged.verify_storage()?.is_empty() || staged.digest_of_storage()? != files_digest {
            return Err(StoreError::internal(
                "The copy of the portable files does not hold what the files hold.",
            ));
        }
        let cursor = staged.log_end()?;
        drop(staged);
        drop(staging);
        if files.seals.seal()?.as_deref() != Some(&seal_bytes[..])
            || files.seals.mark()? != mark_bytes
            || files_service.digest_of_storage()? != files_digest
        {
            return Err(changed(
                "they changed as the working storage was built from them",
            ));
        }
        let record = encoded(&Record {
            format: FORMAT,
            seal: sealed.clone(),
            identity: seal.identity.clone(),
            cursor: Some(cursor),
            marked: take()?,
        })?;
        if !local.adopt(record_bytes.as_deref(), end, &record)? {
            return Err(refused(
                "portable_working_changed",
                "Another writer changed the working storage as it was opened.".to_string(),
            ));
        }
        Ok(())
    };

    let Some(record) = record else {
        if other && !take_over {
            return Err(marked(Vec::new()));
        }
        return Ok(rebuild()?);
    };
    let damaged = |differences: Vec<DifferingDocument>| {
        PortableRefusal {
        error: refused(
            "portable_working_damaged",
            "The working storage holds a document that is not whole, and the portable files do not hold everything the working storage holds."
                .to_string(),
        ),
        differences,
    }
    };
    // A working storage that is not whole is replaced, and only when the
    // files hold everything it holds.
    let unsound = !local_service.verify_storage()?.is_empty();
    let differences = match local_service.compare(files.documents.as_ref()) {
        Err(_) if unsound => return Err(damaged(Vec::new())),
        compared => compared?,
    };
    if other && !take_over {
        return Err(marked(differences));
    }
    // Files under the seal last agreed and no other writer's mark were
    // written by this working storage alone.
    let agreed = record.seal == sealed;
    let (mut local_ahead, mut files_ahead) = (false, false);
    for differing in &differences {
        match &differing.difference {
            DocumentDifference::Unreadable => {
                return Err(PortableRefusal {
                    error: incomplete("a document they hold cannot be compared"),
                    differences,
                })
            }
            DocumentDifference::Held { newer, .. } => match newer {
                NewerChanges::Store => local_ahead = true,
                NewerChanges::Copy => {
                    files_ahead = true;
                    // The journal does not order proposals.
                    local_ahead |= local_service
                        .proposals_ahead_of(files.documents.as_ref(), &differing.document)?;
                }
                NewerChanges::Neither if agreed && !other => local_ahead = true,
                NewerChanges::Both | NewerChanges::Neither | NewerChanges::Unrelated => {
                    (local_ahead, files_ahead) = (true, true);
                }
            },
        }
    }
    let kept = record_bytes.as_deref();
    let keep = |record: Record| -> StoreResult<()> {
        let bytes = encoded(&record)?;
        if kept != Some(&bytes[..]) && !local.compare_and_record(kept, &bytes)? {
            return Err(record_changed());
        }
        Ok(())
    };
    match (local_ahead, files_ahead) {
        (true, _) if unsound => Err(damaged(differences)),
        (false, false) if unsound => Ok(rebuild()?),
        (true, true) => Err(PortableRefusal {
            error: refused(
                "portable_diverged",
                "The working storage and the portable files each hold changes the other lacks."
                    .to_string(),
            ),
            differences,
        }),
        (false, true) => Ok(rebuild()?),
        (false, false) => Ok(keep(Record {
            seal: sealed.clone(),
            cursor: Some(end),
            marked: take()?,
            ..record
        })?),
        (true, false) if !agreed => Err(PortableRefusal {
            error: changed(
                "they hold another seal than the one last agreed, and the working storage holds later changes",
            ),
            differences,
        }),
        (true, false) => Ok(keep(Record {
            cursor: None,
            marked: take()?,
            ..record
        })?),
    }
}

fn record_changed() -> StoreError {
    refused(
        "portable_record_changed",
        "Another writer changed the working storage's record of its portable files.".to_string(),
    )
}

/// How far a store's portable files agree with its working storage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PortableAgreement {
    /// The files hold the state a seal names, and the working storage holds
    /// no later change.
    Sealed,
    /// The files hold every change the working storage holds, under the
    /// working storage's mark and no seal of that state.
    Current,
    /// The working storage holds changes the files lack.
    Behind,
    /// Another writer changed the files: the last write of the files was
    /// refused as `portable_files_changed`, and the files are not what the
    /// working storage records of them.
    Changed,
}

/// What [`PortableWorkspace::status`] reports.
#[derive(Debug, Clone)]
pub struct PortableStatus {
    /// How far the files agree with the working storage.
    pub agreement: PortableAgreement,
    /// Why the last [`PortableWorkspace::write_files`] failed. A write that
    /// succeeds clears it.
    pub failure: Option<StoreError>,
}

/// One store, edited in a working storage and copied into portable files.
///
/// The caller chooses the store's name and both storages, and chooses when
/// [`Self::write_files`] runs. Edits go through [`Self::service`].
#[derive(Debug)]
pub struct PortableWorkspace {
    stores: CollaborationStores,
    service: CollaborationService,
    local: Arc<dyn WorkingStorage>,
    files: PortableFiles,
    /// Held by the write of the files that is running.
    writing: Mutex<()>,
    failure: Mutex<Option<StoreError>>,
}

/// Why [`PortableWorkspace::prepare_close`] sealed no files, and whether it
/// stopped after it published a seal.
struct Unsealed {
    error: StoreError,
    published: bool,
}

impl From<StoreError> for Unsealed {
    fn from(error: StoreError) -> Self {
        Self {
            error,
            published: false,
        }
    }
}

/// A store that [`PortableWorkspace::prepare_close`] did not prepare, and why.
#[derive(Debug)]
pub struct PortableCloseFailure {
    /// The store, which holds both storages as it did.
    pub store: Box<PortableWorkspace>,
    /// Why the store's files were not sealed.
    pub error: StoreError,
}

impl std::fmt::Display for PortableCloseFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.error.fmt(formatter)
    }
}

impl std::error::Error for PortableCloseFailure {}

/// A store whose files are sealed at what its working storage holds, and
/// which accepts no write. The caller releases the store or resumes it;
/// dropping this resumes the store's writes and drops the store.
#[derive(Debug)]
pub struct PreparedClose {
    /// The store, until it is resumed or released.
    store: Option<PortableWorkspace>,
}

impl PreparedClose {
    /// The store, which accepts writes again from the sealed state.
    pub fn resume(mut self) -> PortableWorkspace {
        let store = self
            .store
            .take()
            .expect("a prepared store is held until it is consumed");
        store.service.reopen_to_writes();
        store
    }

    /// Gives up the store: both storages, and the store's name in its set.
    /// No clone of the store's service accepts a write again, including
    /// after the name is opened again. Releasing writes to no storage.
    pub fn release(mut self) {
        if let Some(store) = self.store.take() {
            store.service.release();
            store.stores.forget(store.service.name());
        }
    }
}

impl Drop for PreparedClose {
    fn drop(&mut self) {
        if let Some(store) = &self.store {
            store.service.reopen_to_writes();
        }
    }
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl PortableWorkspace {
    /// Creates a store named `name` in `local` and `files`, registers `local`
    /// in `stores` under `name`, and seals the files at the store's first
    /// state.
    ///
    /// Both storages must be unused: `local` holds no envelope of any entity,
    /// no entry in its change log and no record, and `files` holds no
    /// envelope of any entity, no entry in its change log, no seal and no
    /// mark. A storage in use is refused
    /// with `portable_storage_in_use`, and so is a name `stores` holds with
    /// `collaboration_store_registered`. A refusal writes to neither
    /// storage. `stores` holds the store only once the seal and the record
    /// are written, and creations in one set run one at a time.
    pub fn create(
        stores: &CollaborationStores,
        name: &str,
        local: impl WorkingStorage + 'static,
        files: impl Into<PortableFiles>,
    ) -> StoreResult<Self> {
        let local: Arc<dyn WorkingStorage> = Arc::new(local);
        let files: PortableFiles = files.into();
        let service = stores.register_once(name, local.clone(), || {
            if !local.entities()?.is_empty() {
                return Err(in_use("the working storage holds documents"));
            }
            if !local.change_log(0, 1)?.is_empty() {
                return Err(in_use("the working storage holds a change log"));
            }
            if local.record()?.is_some() {
                return Err(in_use("the working storage holds a record of other files"));
            }
            if !files.documents.entities()?.is_empty() {
                return Err(in_use("the files hold documents"));
            }
            if !files.documents.change_log(0, 1)?.is_empty() {
                return Err(in_use("the files hold a change log"));
            }
            if files.seals.seal()?.is_some() || files.seals.mark()?.is_some() {
                return Err(in_use("the files hold another store"));
            }
            let identity = uuid::Uuid::new_v4().to_string();
            let seal = encoded(&Seal {
                format: FORMAT,
                store: name.to_string(),
                identity: identity.clone(),
                digest: stores
                    .unregistered(name, files.documents.clone())
                    .digest_of_storage()?,
                predecessor: None,
            })?;
            let record = encoded(&Record {
                format: FORMAT,
                seal: sha256_hex(&seal),
                identity,
                cursor: Some(0),
                marked: false,
            })?;
            if !files.seals.compare_and_seal(None, &seal)? {
                return Err(changed("the files gained a seal as the store was created"));
            }
            if !local.compare_and_record(None, &record)? {
                return Err(in_use("the working storage gained a record"));
            }
            Ok::<_, StoreError>(())
        })?;
        Ok(Self {
            stores: stores.clone(),
            service,
            local,
            files,
            writing: Mutex::new(()),
            failure: Mutex::new(None),
        })
    }

    /// Opens the store named `name` that `files` hold, with `local` as its
    /// working storage, and registers `local` in `stores` under `name` once
    /// the two agree.
    ///
    /// The files must hold a seal of the store `name`, in a format this
    /// release reads, and every document whole, as
    /// [`CollaborationService::verify_storage`] finds; sealed files that hold
    /// no mark must hold the state their seal names. What `open` then does
    /// depends on which side holds changes the other lacks, as
    /// [`CollaborationService::compare`] finds, and never on a time:
    ///
    /// - A working storage that is unused, or holds nothing the files lack
    ///   while the files hold later changes or while it holds a document
    ///   that is not whole, is replaced with a copy of the files. The copy is built apart from the working storage and
    ///   verified, the files are read again, and the working storage takes
    ///   the copy and its record in one step. A failure before that step
    ///   leaves the working storage as it was.
    /// - A working storage that agrees with the files records the seal the
    ///   files hold. The files' documents and seal are not rewritten.
    /// - A working storage that holds later changes is kept, when the files
    ///   hold the seal it last agreed and nothing it lacks. The next
    ///   [`Self::write_files`] compares every document.
    ///
    /// Everything else is refused, registers no store and changes neither
    /// storage's documents: files without a seal, which a missing directory
    /// is (`portable_files_unsealed`); metadata in another format
    /// (`portable_format_unsupported`) or that cannot be read
    /// (`portable_metadata_corrupt`); files of another store
    /// (`portable_files_replaced`); files that are not whole
    /// (`portable_files_incomplete`); a working storage that holds documents
    /// and no record, or a document that is not whole and changes the files
    /// lack (`portable_working_damaged`); a working storage another writer
    /// changed while it was opened (`portable_working_changed`); files under
    /// the mark of another working storage (`portable_files_marked`), which
    /// [`Self::take_over`] accepts; changes on both sides
    /// (`portable_diverged`); and files that changed while they were read
    /// (`portable_files_changed`). A refusal that compared the two sides
    /// carries each document that differs.
    pub fn open(
        stores: &CollaborationStores,
        name: &str,
        local: impl WorkingStorage + 'static,
        files: impl Into<PortableFiles>,
    ) -> Result<Self, PortableRefusal> {
        Self::opened(stores, name, Arc::new(local), files.into(), false)
    }

    /// Opens the store as [`Self::open`] does, and takes files that hold the
    /// mark of another working storage: the files take this working
    /// storage's mark in place of that mark. The other working storage, when
    /// it is opened on the files again, finds them changed, and whatever it
    /// holds that the files lack stays in it. Changes on both sides are
    /// refused as [`Self::open`] refuses them.
    pub fn take_over(
        stores: &CollaborationStores,
        name: &str,
        local: impl WorkingStorage + 'static,
        files: impl Into<PortableFiles>,
    ) -> Result<Self, PortableRefusal> {
        Self::opened(stores, name, Arc::new(local), files.into(), true)
    }

    fn opened(
        stores: &CollaborationStores,
        name: &str,
        local: Arc<dyn WorkingStorage>,
        files: PortableFiles,
        take_over: bool,
    ) -> Result<Self, PortableRefusal> {
        let service = stores.register_once(name, local.clone(), || {
            reconcile(stores, name, &local, &files, take_over)
        })?;
        Ok(Self {
            stores: stores.clone(),
            service,
            local,
            files,
            writing: Mutex::new(()),
            failure: Mutex::new(None),
        })
    }

    /// Stops the store's writes and seals its files at what the working
    /// storage holds, for the caller to release the store or resume it.
    ///
    /// Every clone of [`Self::service`] is refused a write, as
    /// `collaboration_store_closing`, from the moment this is called, and
    /// each write operation that began before then ends first. A refused
    /// operation writes nothing, and each change an operation was told is
    /// kept is in the sealed files.
    ///
    /// The files are then brought to what the working storage holds, as
    /// [`Self::write_files`] brings them, and checked: every document whole,
    /// as [`CollaborationService::verify_storage`] finds, and the digest of
    /// the working storage. Files that hold this store's mark then take a
    /// seal that names the state and follows the seal before it, lose the
    /// mark, and the working storage records the seal. Files that were
    /// sealed and hold every change keep their seal.
    ///
    /// A failure returns the store with its error, and [`Self::status`]
    /// reports the error. After a failure before the seal is published, the
    /// store accepts writes again. After a failure once the seal is
    /// published, the store refuses writes until `prepare_close` is run
    /// again and succeeds: it then records the seal the files hold, as
    /// [`Self::open`] does for a working storage that agrees with its files.
    pub fn prepare_close(self) -> Result<PreparedClose, PortableCloseFailure> {
        self.service.close_to_writes();
        let sealed = {
            let _turn = locked(&self.writing);
            self.seal()
        };
        match sealed {
            Ok(()) => {
                *locked(&self.failure) = None;
                Ok(PreparedClose { store: Some(self) })
            }
            Err(Unsealed { error, published }) => {
                *locked(&self.failure) = Some(error.clone());
                if !published {
                    self.service.reopen_to_writes();
                }
                Err(PortableCloseFailure {
                    store: Box::new(self),
                    error,
                })
            }
        }
    }

    fn seal(&self) -> Result<(), Unsealed> {
        let (_, recorded) = self.record()?;
        if self.files.seals.seal()?.as_deref().map(sha256_hex) != Some(recorded.seal) {
            // A seal this store published and did not record, or files
            // another writer changed.
            let name = self.service.name().to_string();
            reconcile(&self.stores, &name, &self.local, &self.files, false)
                .map_err(|refusal| refusal.error)?;
        }
        self.write()?;
        if !self.files_service().verify_storage()?.is_empty() {
            return Err(incomplete("a document they hold is not whole").into());
        }
        let digest = self.service.digest_of_storage()?;
        if self.files_service().digest_of_storage()? != digest {
            return Err(changed("they do not hold what the working storage holds").into());
        }
        let (kept, mut record) = self.record()?;
        if !record.marked {
            return Ok(());
        }
        let sealed = self.files.seals.seal()?;
        if sealed.as_deref().map(sha256_hex) != Some(record.seal.clone()) {
            return Err(changed("they do not hold the seal last agreed").into());
        }
        let mark = self.files.seals.mark()?;
        let ours = encoded(&Mark {
            format: FORMAT,
            database: self.local.identity()?,
            seal: record.seal.clone(),
        })?;
        if mark.as_deref() != Some(&ours[..]) {
            return Err(changed("they do not hold the mark of this writer").into());
        }
        let before: Seal = metadata("seal", sealed.as_deref().unwrap_or_default())?;
        let seal = encoded(&Seal {
            format: FORMAT,
            store: before.store,
            identity: before.identity,
            digest,
            predecessor: Some(record.seal.clone()),
        })?;
        if !self
            .files
            .seals
            .compare_and_seal(sealed.as_deref(), &seal)?
        {
            return Err(changed("their seal changed as this writer sealed them").into());
        }
        let published = |error| Unsealed {
            error,
            published: true,
        };
        if !self.files.seals.clear_mark(&ours).map_err(published)? {
            return Err(published(changed(
                "their mark changed as this writer sealed them",
            )));
        }
        record.seal = sha256_hex(&seal);
        record.marked = false;
        self.keep(&kept, &record).map_err(published)?;
        Ok(())
    }

    /// A service over the files' documents, named as the store is.
    fn files_service(&self) -> CollaborationService {
        self.stores
            .unregistered(self.service.name(), self.files.documents.clone())
    }

    /// The store's service, which reads and edits the working storage.
    pub fn service(&self) -> &CollaborationService {
        &self.service
    }

    /// Brings the files to what the working storage holds.
    ///
    /// Before it writes, checks that the files hold the seal the working
    /// storage last agreed and no mark of another working storage, and
    /// refuses with `portable_files_changed` when they do not. Sealed files
    /// must hold the state their seal names, by its digest, and take the
    /// working storage's mark before their first change. Files this working
    /// storage has marked must still hold its mark. The copy
    /// then follows the working storage's change log from the position the
    /// files reached, which is recorded only once the copy has succeeded: a
    /// write that fails is run again and skips no change.
    ///
    /// One write of a store's files runs at a time, and a second waits for
    /// it. Edits through [`Self::service`] do not wait for a write. A change
    /// committed while a write runs is copied by that write or the next.
    pub fn write_files(&self) -> StoreResult<()> {
        let _turn = locked(&self.writing);
        let written = self.write();
        *locked(&self.failure) = written.as_ref().err().cloned();
        written
    }

    fn write(&self) -> StoreResult<()> {
        let (kept, mut record) = self.record()?;
        let sealed = self.files.seals.seal()?;
        if sealed.as_deref().map(sha256_hex) != Some(record.seal.clone()) {
            return Err(changed("they do not hold the seal last agreed"));
        }
        let mark = encoded(&Mark {
            format: FORMAT,
            database: self.local.identity()?,
            seal: record.seal.clone(),
        })?;
        let held = self.files.seals.mark()?;
        if held.as_ref().is_some_and(|held| *held != mark) {
            return Err(changed("they hold the mark of another writer"));
        }
        let kept = if record.marked {
            if held.is_none() {
                return Err(changed("they lost the mark of this writer"));
            }
            kept
        } else {
            if held.is_none() && Some(self.service.log_end()?) == record.cursor {
                return Ok(());
            }
            let sealed: Seal = sealed
                .as_deref()
                .and_then(|sealed| serde_json::from_slice(sealed).ok())
                .filter(|seal: &Seal| seal.format == FORMAT)
                .ok_or_else(|| changed("their seal cannot be read"))?;
            if self.files_service().digest_of_storage()? != sealed.digest {
                return Err(changed("they do not hold the state their seal names"));
            }
            // A mark the files already hold is of a write that stopped before
            // the record said so, and is written again: the write that made
            // it may not have made it durable.
            if !self.files.seals.compare_and_mark(held.as_deref(), &mark)? {
                return Err(changed("their mark changed as this writer marked them"));
            }
            record.marked = true;
            self.keep(&kept, &record)?
        };
        let from = record.cursor.map(|cursor| self.service.log_cursor(cursor));
        let reached = self
            .service
            .copy_to(self.files.documents.as_ref(), from.as_ref())?;
        record.cursor = Some(reached.sequence);
        self.keep(&kept, &record)?;
        Ok(())
    }

    /// How far the files agree with the working storage, and why the last
    /// write of the files failed when it did. Files another writer changed
    /// are reported as [`PortableAgreement::Changed`] whatever the working
    /// storage holds, until a write of the files succeeds.
    pub fn status(&self) -> StoreResult<PortableStatus> {
        let (_, record) = self.record()?;
        let end = self.service.log_end()?;
        let failure = locked(&self.failure).clone();
        let files_changed = failure
            .as_ref()
            .and_then(|failure| failure.data.as_ref())
            .is_some_and(|data| data["code"] == FILES_CHANGED);
        let agreement = if files_changed {
            PortableAgreement::Changed
        } else if record.cursor.is_none_or(|cursor| end > cursor) {
            PortableAgreement::Behind
        } else if record.marked {
            PortableAgreement::Current
        } else {
            PortableAgreement::Sealed
        };
        Ok(PortableStatus { agreement, failure })
    }

    /// The working storage's record, as bytes and as what they say.
    fn record(&self) -> StoreResult<(Vec<u8>, Record)> {
        let corrupt = |why: String| {
            StoreError::internal(format!(
                "The working storage's record of its portable files {why}."
            ))
            .with_data(serde_json::json!({ "code": "portable_record_corrupt" }))
        };
        let kept = self
            .local
            .record()?
            .ok_or_else(|| corrupt("is missing".to_string()))?;
        let record: Record = serde_json::from_slice(&kept)
            .map_err(|error| corrupt(format!("cannot be read: {error}")))?;
        if record.format != FORMAT {
            return Err(corrupt(format!("is in format {}", record.format)));
        }
        Ok((kept, record))
    }

    /// Keeps `record` over the record `expected`, and returns its bytes.
    fn keep(&self, expected: &[u8], record: &Record) -> StoreResult<Vec<u8>> {
        let bytes = encoded(record)?;
        if !self.local.compare_and_record(Some(expected), &bytes)? {
            return Err(record_changed());
        }
        Ok(bytes)
    }
}
