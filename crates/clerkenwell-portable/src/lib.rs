//! Copyright (c) Scott A Dixon
//!
//! A workspace kept in agreement between a working storage and portable files.
//!
//! A [`PortableWorkspace`] is one store, its log documents and its blobs,
//! edited in a [`Working`] and copied into [`PortableFiles`]. The files hold a
//! seal, which names a verified state of the workspace and the seal before
//! it, and, while a working storage writes changes after that state, a mark,
//! which names the working storage and the seal it started from. The seal's
//! digest covers the store's documents, the log documents and the blobs. The working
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
use clerkenwell_fs_kernel::leases::{LeaseHolder, Leases};
use clerkenwell_fs_kernel::{KernelError, KernelResult};
use clerkenwell_fs_logs::{BlobStore, DifferingLog, LogChanged, LogCursor, LogStore};
use clerkenwell_store::{
    CollaborationService, CollaborationStoragePort, CollaborationStores, DifferingDocument,
    DocumentDifference, NewerChanges, StoreError, StoreResult, WorkingStorage,
};
use serde::{Deserialize, Serialize};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

/// The format of the seal, the mark and the record this release writes and
/// reads.
const FORMAT: u32 = 2;

/// The holder a workspace copies log documents and blobs under.
fn holder() -> LeaseHolder {
    LeaseHolder::new("clerkenwell-portable")
}

/// A failure of a log store, a blob store or leases, as a store's failure
/// with its message and data.
fn stored(error: KernelError) -> StoreError {
    let converted = match error.code {
        "not_found" => StoreError::not_found(error.message),
        "invalid_request" => StoreError::invalid_request(error.message),
        "conflict" => StoreError::conflict(error.message),
        _ => StoreError::internal(error.message),
    };
    match error.data {
        Some(data) => converted.with_data(data),
        None => converted,
    }
}

/// A result of a log store, a blob store or leases, as a store's result.
trait Stored<T> {
    fn stored(self) -> StoreResult<T>;
}

impl<T> Stored<T> for KernelResult<T> {
    fn stored(self) -> StoreResult<T> {
        self.map_err(stored)
    }
}

/// The portable files of a workspace: the storage its store's documents are
/// copied into, the storage of its seal and mark, and the stores its log
/// documents and blobs are copied into.
#[derive(Debug, Clone)]
pub struct PortableFiles {
    /// The storage the store's documents are copied into.
    pub documents: Arc<dyn CollaborationStoragePort>,
    /// The storage of the workspace's seal and mark.
    pub seals: Arc<dyn SealStorage>,
    /// The store the workspace's log documents are copied into.
    pub logs: Arc<dyn LogStore>,
    /// The store the workspace's blobs are copied into.
    pub blobs: Arc<dyn BlobStore>,
    /// The leases that fence the writes of `logs` and `blobs`.
    pub leases: Arc<dyn Leases>,
}

/// What a workspace is edited in on one machine: the working storage of its
/// store's documents, its log documents and its blobs.
pub trait Working: Send + Sync + std::fmt::Debug {
    /// The working storage of the store's documents.
    fn documents(&self) -> Arc<dyn WorkingStorage>;

    /// The store of the workspace's log documents.
    fn logs(&self) -> Arc<dyn LogStore>;

    /// The store of the workspace's blobs.
    fn blobs(&self) -> Arc<dyn BlobStore>;

    /// The leases that fence the writes of [`Self::logs`] and
    /// [`Self::blobs`], and of the log documents of each
    /// [`Self::replacement`]. They fence no write of the portable files.
    fn leases(&self) -> Arc<dyn Leases>;

    /// A working storage and a log store that hold nothing, kept apart from
    /// [`Self::documents`] and [`Self::logs`], in which a replacement of
    /// what they hold is built. Each call discards what the replacement
    /// given before it held.
    fn replacement(&self) -> StoreResult<Replacement>;

    /// Replaces what [`Self::documents`] holds as
    /// [`WorkingStorage::adopt`] does, and in the same step what
    /// [`Self::logs`] holds with the log documents of the replacement
    /// [`Self::replacement`] last gave, each at the revision the replacement
    /// held it at. Returns whether it replaced them: a record that is not
    /// `expected`, or a change log that ends elsewhere than `log_end`,
    /// leaves both as they are.
    fn adopt(&self, expected: Option<&[u8]>, log_end: u64, record: &[u8]) -> StoreResult<bool>;
}

/// What a [`Working`] builds its replacement in.
#[derive(Debug, Clone)]
pub struct Replacement {
    /// The working storage the replacement's documents are built in.
    pub documents: Arc<dyn WorkingStorage>,
    /// The store the replacement's log documents are built in.
    pub logs: Arc<dyn LogStore>,
}

/// The digests of what a working storage or portable files hold.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Held {
    documents: String,
    logs: String,
    blobs: String,
}

impl Held {
    fn of(
        documents: &CollaborationService,
        logs: &dyn LogStore,
        blobs: &dyn BlobStore,
    ) -> StoreResult<Self> {
        Ok(Self {
            documents: documents.digest_of_storage()?,
            logs: logs.digest().stored()?,
            blobs: blobs.digest().stored()?,
        })
    }

    /// The digest a seal names: the SHA-256, in lowercase hex, of the digest
    /// of the store's documents, the digest of the log documents and the
    /// digest of the blobs, each followed by a line feed.
    fn digest(&self) -> String {
        sha256_hex(format!("{}\n{}\n{}\n", self.documents, self.logs, self.blobs).as_bytes())
    }
}

impl PortableFiles {
    /// The files whose documents `documents` keeps, whose seal and mark
    /// `seals` keeps, and whose log documents and blobs `logs` and `blobs`
    /// keep under `leases`.
    pub fn new(
        documents: impl CollaborationStoragePort + 'static,
        seals: impl SealStorage + 'static,
        logs: Arc<dyn LogStore>,
        blobs: Arc<dyn BlobStore>,
        leases: Arc<dyn Leases>,
    ) -> Self {
        Self {
            documents: Arc::new(documents),
            seals: Arc::new(seals),
            logs,
            blobs,
            leases,
        }
    }

    /// Why the files are not whole, when they are not: a document that is
    /// not whole, a log document that cannot be read, or a blob that is
    /// missing or corrupt.
    fn fault(&self, documents: &CollaborationService) -> StoreResult<Option<&'static str>> {
        Ok(if !documents.verify_storage()?.is_empty() {
            Some("a document they hold is not whole")
        } else if !self.logs.unreadable().stored()?.is_empty() {
            Some("a log document they hold cannot be read")
        } else if !self.blobs.broken().stored()?.is_empty() {
            Some("a blob they hold is missing or corrupt")
        } else {
            None
        })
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
    /// The digest of the sealed state: of the store's documents, the log
    /// documents and the blobs.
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
    /// What the last copy of the log documents between the working storage
    /// and the portable files left, as the cursor of a copy into the files.
    logs: LogCursor,
    /// The digest of the blobs the portable files held when they were last
    /// written or opened.
    blobs: String,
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
    /// Each log document that differs between the working storage, as the
    /// store of a comparison, and the files, as its copy, when the refusal
    /// compared them.
    pub logs: Vec<DifferingLog>,
}

impl From<StoreError> for PortableRefusal {
    fn from(error: StoreError) -> Self {
        Self {
            error,
            differences: Vec::new(),
            logs: Vec::new(),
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
    working: &Arc<dyn Working>,
    files: &PortableFiles,
    take_over: bool,
) -> Result<(), PortableRefusal> {
    let local = &working.documents();
    let (local_logs, local_blobs, local_leases) =
        (working.logs(), working.blobs(), working.leases());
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
    if let Some(fault) = files.fault(&files_service)? {
        return Err(incomplete(fault).into());
    }
    let files_held = Held::of(&files_service, files.logs.as_ref(), files.blobs.as_ref())?;
    if marker.is_none() && files_held.digest() != seal.digest {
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
        None if local.entities()?.is_empty()
            && local.change_log(0, 1)?.is_empty()
            && local_logs.entities().stored()?.is_empty()
            && local_blobs.documents(None, 1).stored()?.is_empty() =>
        {
            None
        }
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
    let marked = |differences: Vec<DifferingDocument>, logs: Vec<DifferingLog>| PortableRefusal {
        error: refused(
            "portable_files_marked",
            "The portable files hold the mark of another working storage.".to_string(),
        ),
        differences,
        logs,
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
    // Gives the working storage each blob the files hold, so that no
    // document the working storage takes names a blob it lacks.
    let take_blobs = || -> StoreResult<()> {
        files
            .blobs
            .copy_to(local_blobs.as_ref(), local_leases.as_ref(), &holder())
            .stored()
    };
    // Replaces what the working storage holds with a copy of the files.
    let rebuild = || -> StoreResult<()> {
        let staging = working.replacement()?;
        let staged = stores.unregistered(name, staging.documents.clone());
        files_service.copy_to(staging.documents.as_ref(), None)?;
        let copied = files
            .logs
            .copy_to(
                staging.logs.as_ref(),
                local_leases.as_ref(),
                &holder(),
                None,
            )
            .stored()?;
        if !staged.verify_storage()?.is_empty()
            || staged.digest_of_storage()? != files_held.documents
            || staging.logs.digest().stored()? != files_held.logs
        {
            return Err(StoreError::internal(
                "The copy of the portable files does not hold what the files hold.",
            ));
        }
        let cursor = staged.log_end()?;
        drop(staged);
        drop(staging);
        take_blobs()?;
        if files.seals.seal()?.as_deref() != Some(&seal_bytes[..])
            || files.seals.mark()? != mark_bytes
            || Held::of(&files_service, files.logs.as_ref(), files.blobs.as_ref())? != files_held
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
            logs: copied.reversed(),
            blobs: files_held.blobs.clone(),
            marked: take()?,
        })?;
        if !working.adopt(record_bytes.as_deref(), end, &record)? {
            return Err(refused(
                "portable_working_changed",
                "Another writer changed the working storage as it was opened.".to_string(),
            ));
        }
        // The working storage keeps no blob the files do not hold.
        files
            .blobs
            .prune(local_blobs.as_ref(), local_leases.as_ref(), &holder())
            .stored()
    };

    let Some(record) = record else {
        if other && !take_over {
            return Err(marked(Vec::new(), Vec::new()));
        }
        return Ok(rebuild()?);
    };
    let damaged = |differences: Vec<DifferingDocument>, logs: Vec<DifferingLog>| {
        PortableRefusal {
        error: refused(
            "portable_working_damaged",
            "The working storage holds a document that is not whole, and the portable files do not hold everything the working storage holds."
                .to_string(),
        ),
        differences,
        logs,
    }
    };
    // A working storage that is not whole is replaced, and only when the
    // files hold everything it holds.
    let unsound = !local_service.verify_storage()?.is_empty();
    let differences = match local_service.compare(files.documents.as_ref()) {
        Err(_) if unsound => return Err(damaged(Vec::new(), Vec::new())),
        compared => compared?,
    };
    // A log document the working storage cannot read is never replaced.
    if !local_logs.unreadable().stored()?.is_empty() {
        return Err(damaged(differences, Vec::new()));
    }
    let logs = local_logs
        .compare(files.logs.as_ref(), Some(&record.logs))
        .stored()?;
    if other && !take_over {
        return Err(marked(differences, logs));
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
                    logs,
                })
            }
            DocumentDifference::Held { newer, .. } => match newer {
                NewerChanges::Store => local_ahead = true,
                NewerChanges::Copy => {
                    files_ahead = true;
                    // The journal does not order proposals or proposal policies.
                    local_ahead |= local_service.unjournalled_ahead_of(
                        files.documents.as_ref(),
                        &differing.document,
                        record.cursor,
                    )?;
                }
                NewerChanges::Neither if agreed && !other => local_ahead = true,
                NewerChanges::Both | NewerChanges::Neither | NewerChanges::Unrelated => {
                    (local_ahead, files_ahead) = (true, true);
                }
            },
        }
    }
    for differing in &logs {
        match differing.changed {
            LogChanged::Store => local_ahead = true,
            LogChanged::Copy => files_ahead = true,
            LogChanged::Both if agreed && !other => local_ahead = true,
            LogChanged::Both => (local_ahead, files_ahead) = (true, true),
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
        (true, _) if unsound => Err(damaged(differences, logs)),
        (false, false) if unsound => Ok(rebuild()?),
        (true, true) => Err(PortableRefusal {
            error: refused(
                "portable_diverged",
                "The working storage and the portable files each hold changes the other lacks."
                    .to_string(),
            ),
            differences,
            logs,
        }),
        (false, true) => Ok(rebuild()?),
        (false, false) => {
            take_blobs()?;
            Ok(keep(Record {
                seal: sealed.clone(),
                cursor: Some(end),
                blobs: files_held.blobs.clone(),
                marked: take()?,
                ..record
            })?)
        }
        (true, false) if !agreed => Err(PortableRefusal {
            error: changed(
                "they hold another seal than the one last agreed, and the working storage holds later changes",
            ),
            differences,
            logs,
        }),
        (true, false) => {
            take_blobs()?;
            Ok(keep(Record {
                cursor: None,
                blobs: files_held.blobs.clone(),
                marked: take()?,
                ..record
            })?)
        }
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

/// One store with its log documents and blobs, edited in a working side and
/// copied into portable files.
///
/// The caller chooses the store's name and both storages, and chooses when
/// [`Self::write_files`] runs. Edits go through [`Self::service`].
#[derive(Debug)]
pub struct PortableWorkspace {
    stores: CollaborationStores,
    service: CollaborationService,
    working: Arc<dyn Working>,
    /// The working storage of the store's documents.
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
        store.reopen();
        store
    }

    /// Gives up the store: both storages, and the store's name in its set.
    /// No clone of the store's service accepts a write again, including
    /// after the name is opened again, and the working side's leases stay
    /// closed to writes until a workspace is opened over them. Releasing
    /// writes to no storage.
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
            store.reopen();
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
    /// Both sides must be unused: the working side holds no envelope of any
    /// entity, no entry in its change log, no record, no log document and no
    /// blob, and `files` holds no envelope of any entity, no entry in its
    /// change log, no seal, no mark, no log document and no blob. A side in
    /// use is refused
    /// with `portable_storage_in_use`, and so is a name `stores` holds with
    /// `collaboration_store_registered`. A refusal writes to neither
    /// storage. `stores` holds the store only once the seal and the record
    /// are written, and creations in one set run one at a time.
    pub fn create(
        stores: &CollaborationStores,
        name: &str,
        working: impl Working + 'static,
        files: impl Into<PortableFiles>,
    ) -> StoreResult<Self> {
        let working: Arc<dyn Working> = Arc::new(working);
        let local = working.documents();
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
            if !working.logs().entities().stored()?.is_empty() {
                return Err(in_use("the working storage holds log documents"));
            }
            if !working.blobs().documents(None, 1).stored()?.is_empty() {
                return Err(in_use("the working storage holds blobs"));
            }
            if !files.logs.entities().stored()?.is_empty() {
                return Err(in_use("the files hold log documents"));
            }
            if !files.blobs.documents(None, 1).stored()?.is_empty() {
                return Err(in_use("the files hold blobs"));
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
            let held = Held::of(
                &stores.unregistered(name, files.documents.clone()),
                files.logs.as_ref(),
                files.blobs.as_ref(),
            )?;
            let seal = encoded(&Seal {
                format: FORMAT,
                store: name.to_string(),
                identity: identity.clone(),
                digest: held.digest(),
                predecessor: None,
            })?;
            let record = encoded(&Record {
                format: FORMAT,
                seal: sha256_hex(&seal),
                identity,
                cursor: Some(0),
                logs: LogCursor::default(),
                blobs: held.blobs,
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
            working,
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
    /// release reads, every document whole, as
    /// [`CollaborationService::verify_storage`] finds, every log document
    /// readable and every blob sound; sealed files that hold
    /// no mark must hold the state their seal names. What `open` then does
    /// depends on which side holds changes the other lacks, and never on a
    /// time. [`CollaborationService::compare`] finds the changes of the
    /// store's documents. A log document that the two sides hold differently
    /// is a change of the side that holds it at another revision than the
    /// last copy between them left, and of the working side alone when the
    /// files hold the seal last agreed and no other working storage's mark.
    /// Blobs decide nothing: the working side takes each blob the files
    /// hold. A proposal, the decision of a proposal or a proposal policy that
    /// the working storage holds of a document and the files lack is a
    /// change of the working storage, as
    /// [`CollaborationService::unjournalled_ahead_of`] finds. A document the
    /// files hold deleted takes its proposals with it.
    ///
    /// - A working storage that is unused, or holds nothing the files lack
    ///   while the files hold later changes or while it holds a document
    ///   that is not whole, is replaced with a copy of the files: their
    ///   documents and their log documents. The copy is built apart from the
    ///   working storage and verified, the files are read again, and the
    ///   working storage takes the copy and its record in one step, as
    ///   [`Working::adopt`] does. A failure before that step leaves the
    ///   working storage's documents and log documents as they were. The
    ///   working side then keeps no blob the files lack.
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
    /// and no record, a document that is not whole and changes the files
    /// lack, or a log document it cannot read (`portable_working_damaged`); a working storage another writer
    /// changed while it was opened (`portable_working_changed`); files under
    /// the mark of another working storage (`portable_files_marked`), which
    /// [`Self::take_over`] accepts; changes on both sides
    /// (`portable_diverged`); and files that changed while they were read
    /// (`portable_files_changed`). A refusal that compared the two sides
    /// carries each document and each log document that differs.
    ///
    /// `open` reopens the working side's leases to writes.
    pub fn open(
        stores: &CollaborationStores,
        name: &str,
        working: impl Working + 'static,
        files: impl Into<PortableFiles>,
    ) -> Result<Self, PortableRefusal> {
        Self::opened(stores, name, Arc::new(working), files.into(), false)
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
        working: impl Working + 'static,
        files: impl Into<PortableFiles>,
    ) -> Result<Self, PortableRefusal> {
        Self::opened(stores, name, Arc::new(working), files.into(), true)
    }

    fn opened(
        stores: &CollaborationStores,
        name: &str,
        working: Arc<dyn Working>,
        files: PortableFiles,
        take_over: bool,
    ) -> Result<Self, PortableRefusal> {
        let local = working.documents();
        let service = stores.register_once(name, local.clone(), || {
            // Leases a released workspace left closed fence writes again.
            working.leases().reopen_to_writes();
            reconcile(stores, name, &working, &files, take_over)
        })?;
        Ok(Self {
            stores: stores.clone(),
            service,
            working,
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
    /// kept is in the sealed files. The working side's leases are then
    /// closed to writes, so each write of a log document or a blob is
    /// refused as `leases_closed`, and each one that was running ends
    /// first.
    ///
    /// The files are then brought to what the working storage holds, as
    /// [`Self::write_files`] brings them, and checked: every document whole,
    /// as [`CollaborationService::verify_storage`] finds, every log document
    /// readable, every blob sound, and the digests of the working side's
    /// documents, log documents and blobs. Files that hold this store's mark then take a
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
            // The working storage's record is brought to the seal the files
            // hold while the working storage's leases still fence writes.
            self.agree().map_err(Unsealed::from).and_then(|()| {
                self.working.leases().close_to_writes();
                self.seal()
            })
        };
        match sealed {
            Ok(()) => {
                *locked(&self.failure) = None;
                Ok(PreparedClose { store: Some(self) })
            }
            Err(Unsealed { error, published }) => {
                *locked(&self.failure) = Some(error.clone());
                if !published {
                    self.reopen();
                }
                Err(PortableCloseFailure {
                    store: Box::new(self),
                    error,
                })
            }
        }
    }

    /// Accepts the store's writes, and the writes the working storage's
    /// leases fence, again.
    fn reopen(&self) {
        self.working.leases().reopen_to_writes();
        self.service.reopen_to_writes();
    }

    /// Brings the working storage's record to the seal the files hold, when
    /// the record names another: a seal this store published and did not
    /// record, or files another writer changed.
    fn agree(&self) -> StoreResult<()> {
        let (_, recorded) = self.record()?;
        if self.files.seals.seal()?.as_deref().map(sha256_hex) != Some(recorded.seal) {
            let name = self.service.name().to_string();
            reconcile(&self.stores, &name, &self.working, &self.files, false)
                .map_err(|refusal| refusal.error)?;
        }
        Ok(())
    }

    fn seal(&self) -> Result<(), Unsealed> {
        self.write()?;
        if let Some(fault) = self.files.fault(&self.files_service())? {
            return Err(incomplete(fault).into());
        }
        let held = Held::of(
            &self.service,
            self.working.logs().as_ref(),
            self.working.blobs().as_ref(),
        )?;
        if self.files_held()? != held {
            return Err(changed("they do not hold what the working storage holds").into());
        }
        let digest = held.digest();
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

    /// The digests of what the files hold.
    fn files_held(&self) -> StoreResult<Held> {
        Held::of(
            &self.files_service(),
            self.files.logs.as_ref(),
            self.files.blobs.as_ref(),
        )
    }

    /// Whether the working storage holds a change, a log document or a blob
    /// that `record` does not say the files hold.
    fn behind(&self, record: &Record) -> StoreResult<bool> {
        let end = self.service.log_end()?;
        Ok(record.cursor.is_none_or(|cursor| end > cursor)
            || !self.working.logs().stands_at(&record.logs).stored()?
            || self.working.blobs().digest().stored()? != record.blobs)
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
    /// write that fails is run again and skips no change. The files take
    /// each blob the working side holds before the documents, then each log
    /// document that either side changed since the copy before, and lose
    /// each log document and then each blob the working side does not hold.
    /// The files' log documents and blobs are written under the files'
    /// leases.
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
            if held.is_none() && !self.behind(&record)? {
                return Ok(());
            }
            let sealed: Seal = sealed
                .as_deref()
                .and_then(|sealed| serde_json::from_slice(sealed).ok())
                .filter(|seal: &Seal| seal.format == FORMAT)
                .ok_or_else(|| changed("their seal cannot be read"))?;
            if self.files_held()?.digest() != sealed.digest {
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
        let (logs, blobs) = (self.working.logs(), self.working.blobs());
        let (leases, holder) = (self.files.leases.as_ref(), holder());
        // The files take each blob before the document or the record that
        // names it, and lose a blob only after what named it.
        blobs
            .copy_to(self.files.blobs.as_ref(), leases, &holder)
            .stored()?;
        let from = record.cursor.map(|cursor| self.service.log_cursor(cursor));
        let reached = self
            .service
            .copy_to(self.files.documents.as_ref(), from.as_ref())?;
        let taken = logs
            .copy_to(
                self.files.logs.as_ref(),
                leases,
                &holder,
                Some(&record.logs),
            )
            .stored()?;
        blobs
            .prune(self.files.blobs.as_ref(), leases, &holder)
            .stored()?;
        record.cursor = Some(reached.sequence);
        record.logs = taken;
        record.blobs = self.files.blobs.digest().stored()?;
        self.keep(&kept, &record)?;
        Ok(())
    }

    /// How far the files agree with the working storage, and why the last
    /// write of the files failed when it did. The files are behind while the
    /// working side holds a change, a log document at another revision or a
    /// set of blobs that the last write did not leave in the files; each
    /// call lists the working side's log documents and blobs. Files another writer changed
    /// are reported as [`PortableAgreement::Changed`] whatever the working
    /// storage holds, until a write of the files succeeds.
    pub fn status(&self) -> StoreResult<PortableStatus> {
        let (_, record) = self.record()?;
        let failure = locked(&self.failure).clone();
        let files_changed = failure
            .as_ref()
            .and_then(|failure| failure.data.as_ref())
            .is_some_and(|data| data["code"] == FILES_CHANGED);
        let agreement = if files_changed {
            PortableAgreement::Changed
        } else if self.behind(&record)? {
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
