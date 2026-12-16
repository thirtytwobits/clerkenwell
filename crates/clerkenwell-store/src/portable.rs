//! A working store and its portable files, kept in agreement.
//!
//! A [`PortableStore`] is one store edited in a [`WorkingStorage`] and copied
//! into a [`PortableStorage`]. The portable storage holds a seal, which names
//! a verified state of the store and the seal before it, and, while a
//! working storage writes changes after that state, a mark, which names the
//! working storage and the seal it started from. The working storage holds a
//! record of the seal it last agreed with the portable storage and of the
//! position in its change log the portable storage has reached. The seal,
//! the mark and the record are kept apart from the envelopes, so no digest
//! of the store's state covers them.
use super::*;
use std::sync::{Mutex, MutexGuard, PoisonError};

/// The format of the seal, the mark and the record this release writes and
/// reads.
const FORMAT: u32 = 1;

/// The storage a store is edited in, which keeps beside the store's envelopes
/// an identity of its own and one record a [`PortableStore`] writes.
pub trait WorkingStorage: CollaborationStoragePort {
    /// The identity of this storage, which it was given when it was made and
    /// keeps for as long as it exists. No two storages have the same
    /// identity.
    fn identity(&self) -> StoreResult<String>;

    /// The record, or `None` when none was ever kept.
    fn record(&self) -> StoreResult<Option<Vec<u8>>>;

    /// Keeps `bytes` as the record when the record is `expected`, and returns
    /// whether it kept them. A record that is not `expected` is left as it
    /// is.
    fn compare_and_record(&self, expected: Option<&[u8]>, bytes: &[u8]) -> StoreResult<bool>;
}

/// The storage a store's portable copy is kept in, which keeps beside the
/// copy's envelopes a seal and a mark a [`PortableStore`] writes.
pub trait PortableStorage: CollaborationStoragePort {
    /// The seal, or `None` when none was ever kept.
    fn seal(&self) -> StoreResult<Option<Vec<u8>>>;

    /// Keeps `bytes` as the seal when the seal is `expected`, and returns
    /// whether it kept them. A seal that is not `expected` is left as it is.
    fn compare_and_seal(&self, expected: Option<&[u8]>, bytes: &[u8]) -> StoreResult<bool>;

    /// The mark, or `None` when none is kept.
    fn mark(&self) -> StoreResult<Option<Vec<u8>>>;

    /// Keeps `bytes` as the mark when the mark is `expected`, and returns
    /// whether it kept them. A mark that is not `expected` is left as it is.
    fn compare_and_mark(&self, expected: Option<&[u8]>, bytes: &[u8]) -> StoreResult<bool>;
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

/// What a working storage records of its portable storage.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    format: u32,
    /// The seal last agreed with the portable storage, by the SHA-256 of its
    /// bytes.
    seal: String,
    /// The position in the working storage's change log the portable storage
    /// has reached.
    cursor: u64,
    /// Whether the portable storage holds this working storage's mark.
    marked: bool,
}

fn encoded(value: &impl Serialize) -> StoreResult<Vec<u8>> {
    serde_json::to_vec(value).map_err(|error| {
        StoreError::internal(format!("Could not encode portable store metadata: {error}"))
    })
}

/// Why a [`PortableStore`] refuses: `code` is the `code` of the error's data.
fn refused(code: &str, message: String) -> StoreError {
    StoreError::conflict(message).with_data(serde_json::json!({ "code": code }))
}

fn in_use(what: &str) -> StoreError {
    refused(
        "portable_storage_in_use",
        format!("A portable store is created in unused storage, and {what}."),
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

/// What [`PortableStore::status`] reports.
#[derive(Debug, Clone)]
pub struct PortableStatus {
    /// How far the files agree with the working storage.
    pub agreement: PortableAgreement,
    /// Why the last [`PortableStore::write_files`] failed. A write that
    /// succeeds clears it.
    pub failure: Option<StoreError>,
}

/// One store, edited in a working storage and copied into portable files.
///
/// The caller chooses the store's name and both storages, and chooses when
/// [`Self::write_files`] runs. Edits go through [`Self::service`].
#[derive(Debug)]
pub struct PortableStore {
    service: CollaborationService,
    local: Arc<dyn WorkingStorage>,
    files: Arc<dyn PortableStorage>,
    /// Held by the write of the files that is running.
    writing: Mutex<()>,
    failure: Mutex<Option<StoreError>>,
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl PortableStore {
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
        files: impl PortableStorage + 'static,
    ) -> StoreResult<Self> {
        let local: Arc<dyn WorkingStorage> = Arc::new(local);
        let files: Arc<dyn PortableStorage> = Arc::new(files);
        let plans = stores.plans;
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
            if !files.entities()?.is_empty() {
                return Err(in_use("the files hold documents"));
            }
            if !files.change_log(0, 1)?.is_empty() {
                return Err(in_use("the files hold a change log"));
            }
            if files.seal()?.is_some() || files.mark()?.is_some() {
                return Err(in_use("the files hold another store"));
            }
            let seal = encoded(&Seal {
                format: FORMAT,
                store: name.to_string(),
                identity: uuid::Uuid::new_v4().to_string(),
                digest: digest::of_storage(files.as_ref(), plans)?,
                predecessor: None,
            })?;
            let record = encoded(&Record {
                format: FORMAT,
                seal: sha256_hex(&seal),
                cursor: 0,
                marked: false,
            })?;
            if !files.compare_and_seal(None, &seal)? {
                return Err(changed("the files gained a seal as the store was created"));
            }
            if !local.compare_and_record(None, &record)? {
                return Err(in_use("the working storage gained a record"));
            }
            Ok(())
        })?;
        Ok(Self {
            service,
            local,
            files,
            writing: Mutex::new(()),
            failure: Mutex::new(None),
        })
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
        let sealed = self.files.seal()?;
        if sealed.as_deref().map(sha256_hex) != Some(record.seal.clone()) {
            return Err(changed("they do not hold the seal last agreed"));
        }
        let mark = encoded(&Mark {
            format: FORMAT,
            database: self.local.identity()?,
            seal: record.seal.clone(),
        })?;
        let held = self.files.mark()?;
        if held.as_ref().is_some_and(|held| *held != mark) {
            return Err(changed("they hold the mark of another writer"));
        }
        let kept = if record.marked {
            if held.is_none() {
                return Err(changed("they lost the mark of this writer"));
            }
            kept
        } else {
            if held.is_none() && self.service.log_end()? == record.cursor {
                return Ok(());
            }
            let sealed: Seal = sealed
                .as_deref()
                .and_then(|sealed| serde_json::from_slice(sealed).ok())
                .filter(|seal: &Seal| seal.format == FORMAT)
                .ok_or_else(|| changed("their seal cannot be read"))?;
            if digest::of_storage(self.files.as_ref(), self.service.plans)? != sealed.digest {
                return Err(changed("they do not hold the state their seal names"));
            }
            // A mark the files already hold is of a write that stopped before
            // the record said so, and is written again: the write that made
            // it may not have made it durable.
            if !self.files.compare_and_mark(held.as_deref(), &mark)? {
                return Err(changed("their mark changed as this writer marked them"));
            }
            record.marked = true;
            self.keep(&kept, &record)?
        };
        let reached = self.service.copy_to(
            self.files.as_ref(),
            Some(&self.service.log_cursor(record.cursor)),
        )?;
        record.cursor = reached.sequence;
        self.keep(&kept, &record)?;
        Ok(())
    }

    /// How far the files agree with the working storage, and why the last
    /// write of the files failed when it did. Files another writer changed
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
        } else if self.service.log_end()? > record.cursor {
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
            return Err(refused(
                "portable_record_changed",
                "Another writer changed the working storage's record of its portable files."
                    .to_string(),
            ));
        }
        Ok(bytes)
    }
}
