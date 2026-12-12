//! Copyright (c) Scott A Dixon
//!
//! The change log of a file-backed store.
//!
//! `changes.ndjson` holds one line for each write: of one envelope, the document, the version
//! the write leaves the envelope at and the entries the write logs; of several, the same for each
//! of its envelopes. A write appends its line, changes its envelopes and then appends an empty
//! line, all under `changes.lock`, the store's write lock. A line that an empty line or another
//! write's line follows is part of the log, whatever its documents' envelopes hold afterwards.
//!
//! A last line that nothing follows is of a write that was stopped. The stopped write of one
//! envelope is part of the log when its document's envelope is at the version the line names: a
//! read passes over a last line whose envelope is not, and the next write replaces that line.
//! A write of several envelopes stages each envelope it keeps beside the envelope's file before
//! it appends its line, so its line is part of the log once appended: the next write finishes
//! it, moving each staged envelope into place and removing each envelope it removes, before it
//! writes. Until then, a read can find some of the stopped write's envelopes changed and others
//! not.

use super::{append_record, complete_length, complete_within, FileCollaborationStorage, Place};
use crate::hashing::sha256_hex;
use clerkenwell_store::{
    CollaborationDocumentId, JournalPosition, LoggedChange, StoreError, StoreResult,
};
use serde::{Deserialize, Serialize};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write as _};

pub(super) const CHANGE_LOG_FILE: &str = "changes.ndjson";
const CHANGE_LOG_LOCK_FILE: &str = "changes.lock";

/// The most bytes of lines a read passes over, one line after another, before the first line
/// that holds an entry it answers. A read finds where to start among more by halving.
const SCANNED: u64 = 16 * 1024;

/// One line of the change log: a write to one envelope.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Write {
    /// The sequence of the write's first entry.
    sequence: u64,
    entity: String,
    resource_id: String,
    /// The version the write leaves the document's envelope at: `None` when it removes the
    /// envelope.
    version: Option<String>,
    /// The position each of the write's entries names, in order: `None` in the entry of a
    /// removal.
    entries: Vec<Option<JournalPosition>>,
}

/// One envelope's part of a write to several envelopes.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Written {
    pub(super) entity: String,
    pub(super) resource_id: String,
    /// The version the write leaves the envelope at: `None` when it removes the envelope.
    pub(super) version: Option<String>,
    /// The position each of the envelope's entries names, in order.
    entries: Vec<Option<JournalPosition>>,
}

impl Written {
    pub(super) fn document(&self) -> CollaborationDocumentId {
        CollaborationDocumentId::new(self.entity.clone(), self.resource_id.clone())
    }
}

/// One line of the change log: a write to several envelopes.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Change {
    /// The sequence of the write's first entry.
    pub(super) sequence: u64,
    /// Each envelope's part, in the order the write logs their entries.
    pub(super) writes: Vec<Written>,
}

impl Change {
    /// The write whose entries start at `sequence` and that leaves each document of `writes` at
    /// its version (`None`: removed), logging its entries.
    pub(super) fn new(
        sequence: u64,
        writes: impl IntoIterator<
            Item = (
                CollaborationDocumentId,
                Option<String>,
                Vec<Option<JournalPosition>>,
            ),
        >,
    ) -> Self {
        let writes = writes
            .into_iter()
            .map(|(document, version, entries)| Written {
                entity: document.entity,
                resource_id: document.resource_id,
                version,
                entries,
            })
            .collect();
        Self { sequence, writes }
    }
}

/// One line of the change log.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
enum Line {
    Write(Write),
    Change(Change),
}

impl Line {
    /// The sequence of the line's first entry.
    fn sequence(&self) -> u64 {
        match self {
            Self::Write(write) => write.sequence,
            Self::Change(change) => change.sequence,
        }
    }

    /// The line's entries, in order, each with its document.
    fn entries(self) -> Vec<(CollaborationDocumentId, Option<JournalPosition>)> {
        match self {
            Self::Write(write) => {
                let document = CollaborationDocumentId::new(write.entity, write.resource_id);
                write
                    .entries
                    .into_iter()
                    .map(|position| (document.clone(), position))
                    .collect()
            }
            Self::Change(change) => change
                .writes
                .into_iter()
                .flat_map(|written| {
                    let document = written.document();
                    written
                        .entries
                        .into_iter()
                        .map(move |position| (document.clone(), position))
                })
                .collect(),
        }
    }

    /// The sequence of the entry logged after this line's.
    fn next(&self) -> u64 {
        let logged = match self {
            Self::Write(write) => write.entries.len(),
            Self::Change(change) => change
                .writes
                .iter()
                .map(|written| written.entries.len())
                .sum(),
        };
        self.sequence() + logged as u64
    }
}

fn reading(error: impl std::fmt::Display) -> StoreError {
    StoreError::internal(format!(
        "Could not read the collaboration change log: {error}"
    ))
}

/// The first write whose line starts in `start..end`, where its line starts, and where the line
/// after it starts. `start` is where a line starts. `None` when only empty lines start there.
fn write_from(
    file: &mut std::fs::File,
    start: u64,
    end: u64,
) -> StoreResult<Option<(Line, u64, u64)>> {
    file.seek(SeekFrom::Start(start)).map_err(reading)?;
    let mut lines = BufReader::new(&mut *file);
    let mut start = start;
    let mut line = Vec::new();
    while start < end {
        line.clear();
        let length = lines.read_until(b'\n', &mut line).map_err(reading)? as u64;
        if line != b"\n" {
            let write = serde_json::from_slice(&line).map_err(|error| {
                StoreError::internal(format!("Invalid collaboration change log line: {error}"))
            })?;
            return Ok(Some((write, start, start + length)));
        }
        start += length;
    }
    Ok(None)
}

/// Whether the byte of `file` at `at` is a newline.
fn newline_at(file: &mut std::fs::File, at: u64) -> StoreResult<bool> {
    let mut byte = [0];
    file.seek(SeekFrom::Start(at))
        .and_then(|_| file.read_exact(&mut byte))
        .map_err(reading)?;
    Ok(byte == *b"\n")
}

/// The entries after `after` among the lines in the first `end` bytes of `file`, oldest first
/// and at most `limit` of them.
fn entries_after(
    file: &mut std::fs::File,
    end: u64,
    after: u64,
    limit: usize,
) -> StoreResult<Vec<LoggedChange>> {
    // No write's line that starts before `low` holds an entry after `after`. A line starts at
    // `high`, and the first write's line at or after `high` holds an entry after `after` or
    // follows a line that does, unless `high` is the end.
    let (mut low, mut high) = (0, end);
    while high - low > SCANNED {
        let middle = low + (high - low) / 2;
        let line = complete_within(file, middle).map_err(reading)?;
        match write_from(file, line, high)? {
            Some((write, start, _)) if write.next() > after.saturating_add(1) => high = start,
            Some((_, _, next)) => low = next,
            None => high = line,
        }
    }
    let mut entries = Vec::new();
    let mut start = low;
    while entries.len() < limit {
        let Some((line, _, next)) = write_from(file, start, end)? else {
            break;
        };
        entries.extend(
            (line.sequence()..)
                .zip(line.entries())
                .filter(|(sequence, _)| *sequence > after)
                .take(limit - entries.len())
                .map(|(sequence, (document, position))| LoggedChange {
                    sequence,
                    document,
                    position,
                }),
        );
        start = next;
    }
    Ok(entries)
}

/// The change log, held under the store's write lock.
pub(super) struct ChangeLog<'a> {
    storage: &'a FileCollaborationStorage,
    records: &'a Place,
    file: std::fs::File,
    /// How many of the file's bytes are the log's.
    end: u64,
    /// The sequence the next entry takes.
    next: u64,
}

impl ChangeLog<'_> {
    /// Appends the line of a write that leaves `document`'s envelope at `version` and logs
    /// `entries`, in place of whatever the file holds past the log's end. The writer then
    /// changes the envelope and calls [`Self::settle`].
    pub(super) fn append(
        &mut self,
        document: &CollaborationDocumentId,
        version: Option<&str>,
        entries: Vec<Option<JournalPosition>>,
    ) -> StoreResult<()> {
        self.append_line(&Line::Write(Write {
            sequence: self.next,
            entity: document.entity.clone(),
            resource_id: document.resource_id.clone(),
            version: version.map(str::to_owned),
            entries,
        }))
    }

    /// Appends the line of `change`, in place of whatever the file holds past the log's end.
    /// The writer has staged each envelope the change keeps; it then finishes the change and
    /// calls [`Self::settle`].
    pub(super) fn append_change(&mut self, change: &Change) -> StoreResult<()> {
        self.append_line(&Line::Change(change.clone()))
    }

    /// The sequence the next entry takes.
    pub(super) fn next(&self) -> u64 {
        self.next
    }

    fn append_line(&mut self, record: &Line) -> StoreResult<()> {
        let logged = record.next() - record.sequence();
        let mut line =
            serde_json::to_vec(record).map_err(|error| StoreError::internal(error.to_string()))?;
        line.push(b'\n');
        let durability = self.storage.durability;
        append_record(
            &mut self.file,
            self.end,
            &line,
            |file| durability.sync(file),
            || durability.sync_dir(&self.records.dir),
        )
        .map_err(appending)?;
        self.end += line.len() as u64;
        self.next += logged;
        Ok(())
    }

    /// Appends the empty line that follows the line of a write that changed its envelope. The
    /// empty line needs no sync: without it, the envelope says whether the write changed it.
    pub(super) fn settle(&mut self) -> StoreResult<()> {
        self.file
            .seek(SeekFrom::Start(self.end))
            .and_then(|_| self.file.write_all(b"\n"))
            .map_err(appending)?;
        self.end += 1;
        Ok(())
    }
}

fn appending(error: std::io::Error) -> StoreError {
    StoreError::internal(format!(
        "Could not append to the collaboration change log: {error}"
    ))
}

impl FileCollaborationStorage {
    /// Runs `write` while holding the store's write lock, the lock file of the change log, once
    /// a stopped write of several envelopes is finished. A write appends its line to the log it
    /// is given, changes its envelopes and settles the line.
    pub(super) fn writing<T>(
        &self,
        write: impl FnOnce(&mut ChangeLog<'_>) -> StoreResult<T>,
    ) -> StoreResult<T> {
        let records = self.records.create(self.durability)?;
        records.with_lock(CHANGE_LOG_LOCK_FILE, "the change log", || {
            let mut file = records.open_state(CHANGE_LOG_FILE)?;
            let (end, next, stopped) = self.log_end(&mut file)?;
            let mut log = ChangeLog {
                storage: self,
                records: &records,
                file,
                end,
                next,
            };
            if let Some(stopped) = stopped {
                self.finish(&stopped)?;
                log.settle()?;
            }
            write(&mut log)
        })
    }

    /// The entries of the change log after `after`, oldest first and at most `limit` of them.
    pub(super) fn logged(&self, after: u64, limit: usize) -> StoreResult<Vec<LoggedChange>> {
        // A read makes nothing: no records directory, or no log in it, means no entry.
        let Some(records) = self.records.open()? else {
            return Ok(Vec::new());
        };
        match records.dir.symlink_metadata(CHANGE_LOG_FILE) {
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(super::inspecting(&records.file(CHANGE_LOG_FILE), error)),
        }
        // Read under the lock writes hold, so no line is read while its write is under way.
        records.with_lock(CHANGE_LOG_LOCK_FILE, "the change log", || {
            let mut file = records.open_state(CHANGE_LOG_FILE)?;
            let (end, _, _) = self.log_end(&mut file)?;
            entries_after(&mut file, end, after, limit)
        })
    }

    /// How many of `file`'s bytes are the log's, the sequence the next entry takes, and the
    /// last write when it is a write of several envelopes that was stopped. The bytes after the
    /// last line end are an append that did not finish. A last write's line that an empty line
    /// follows is the log's. A last write's line that nothing follows is of a write that was
    /// stopped: the line of a write of several envelopes is the log's, and the line of a write of
    /// one envelope is the log's when its document's envelope is at the version the line names,
    /// and is otherwise of a write that did not change the envelope.
    fn log_end(&self, file: &mut std::fs::File) -> StoreResult<(u64, u64, Option<Change>)> {
        let complete = complete_length(file).map_err(reading)?;
        if complete == 0 {
            return Ok((0, 1, None));
        }
        let settled = complete > 1 && newline_at(file, complete - 2)?;
        let line_end = complete - u64::from(settled);
        let line = complete_within(file, line_end - 1).map_err(reading)?;
        let Some((line, start, _)) = write_from(file, line, line_end)? else {
            return Err(StoreError::internal(
                "Invalid collaboration change log: no write's line ends the log.",
            ));
        };
        let next = line.next();
        if settled {
            return Ok((complete, next, None));
        }
        let write = match line {
            Line::Change(change) => return Ok((complete, next, Some(change))),
            Line::Write(write) => write,
        };
        let document =
            CollaborationDocumentId::new(write.entity.clone(), write.resource_id.clone());
        let kept = match self.entity_dir(&document.entity)? {
            Some(directory) => directory.read_optional(&Self::envelope_name(&document))?,
            None => None,
        };
        if kept.as_deref().map(sha256_hex) == write.version {
            Ok((complete, next, None))
        } else {
            Ok((start, write.sequence, None))
        }
    }

    /// Finishes `change`, a write of several envelopes whose line the log holds: moves each
    /// envelope it staged into place and removes each envelope it removes.
    pub(super) fn finish(&self, change: &Change) -> StoreResult<()> {
        let mut directories = Vec::new();
        for written in &change.writes {
            let document = written.document();
            let Some(directory) = self.entity_dir(&document.entity)? else {
                if written.version.is_none() {
                    continue;
                }
                return Err(unfinishable(change, &document));
            };
            let name = Self::envelope_name(&document);
            match &written.version {
                Some(version) => {
                    let kept = directory.read_optional(&name)?;
                    if kept.as_deref().map(sha256_hex).as_ref() != Some(version) {
                        let staged = Self::staged_name(&document, change.sequence);
                        if directory.read_optional(&staged)?.is_none() {
                            return Err(unfinishable(change, &document));
                        }
                        directory.rename(&staged, &name)?;
                    }
                }
                None => directory.remove_file_if_exists(&name)?,
            }
            directories.push(directory);
        }
        for directory in &directories {
            directory.sync(self.durability, "the change")?;
        }
        Ok(())
    }
}

/// The refusal to finish `change`, which staged no envelope of `document` to move into place.
fn unfinishable(change: &Change, document: &CollaborationDocumentId) -> StoreError {
    StoreError::internal(format!(
        "Invalid collaboration change log: the write at sequence {} staged no envelope of {}/{}.",
        change.sequence, document.entity, document.resource_id
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::WallClock;
    use crate::durability::WriteDurability;
    use clerkenwell_store::CollaborationStoragePort;
    use std::path::Path;
    use std::time::UNIX_EPOCH;

    /// Storage over `root`, as each process that opens the root builds it.
    fn storage(root: &Path) -> FileCollaborationStorage {
        FileCollaborationStorage::new(root, WriteDurability::System, WallClock::new(|| UNIX_EPOCH))
            .unwrap()
    }

    fn note(resource_id: &str) -> CollaborationDocumentId {
        CollaborationDocumentId::new("Note", resource_id)
    }

    fn position(generation: u64) -> JournalPosition {
        JournalPosition {
            incarnation: "first".into(),
            generation,
        }
    }

    fn entry(sequence: u64, document: &CollaborationDocumentId, generation: u64) -> LoggedChange {
        LoggedChange {
            sequence,
            document: document.clone(),
            position: Some(position(generation)),
        }
    }

    /// Keeps `bytes` as `document`'s envelope over what `storage` keeps for it, logging a
    /// change at each of `generations`.
    fn write(
        storage: &FileCollaborationStorage,
        document: &CollaborationDocumentId,
        bytes: &[u8],
        generations: &[u64],
    ) {
        let kept = storage.read(&storage.source(document)).unwrap();
        let changes: Vec<JournalPosition> = generations.iter().copied().map(position).collect();
        storage
            .compare_and_swap(
                document,
                kept.as_ref().map(|kept| kept.version.as_str()),
                bytes,
                &changes,
            )
            .unwrap()
            .expect("a swap over the version just read is kept");
    }

    fn log(storage: &FileCollaborationStorage) -> Vec<LoggedChange> {
        storage.change_log(0, usize::MAX).unwrap()
    }

    /// The change log outlives the storage that kept it: storage built again over the same root
    /// reads the entries the first logged, and numbers its own entries on from them.
    #[test]
    fn the_change_log_outlives_the_storage_that_kept_it() {
        let root = tempfile::tempdir().unwrap();
        let document = note("a");
        let first = storage(root.path());
        write(&first, &document, b"one", &[1]);
        write(&first, &document, b"two", &[2]);
        let logged = log(&first);
        assert_eq!(logged, [entry(1, &document, 1), entry(2, &document, 2)]);
        drop(first);

        let second = storage(root.path());
        assert_eq!(log(&second), logged);
        write(&second, &document, b"three", &[3]);
        assert_eq!(
            second.change_log(2, usize::MAX).unwrap(),
            [entry(3, &document, 3)]
        );
    }

    /// Storages built apart over one root, as the storages of two processes are, keep one change
    /// log: each numbers its entries on from the other's, and each reads the entries of both.
    #[test]
    fn storages_over_one_root_keep_one_change_log() {
        let root = tempfile::tempdir().unwrap();
        let (document, other) = (note("a"), note("b"));
        let (first, second) = (storage(root.path()), storage(root.path()));
        write(&first, &document, b"one", &[1]);
        write(&second, &other, b"one", &[1]);
        write(&second, &document, b"two", &[2]);
        write(&first, &other, b"two", &[2]);
        let logged = [
            entry(1, &document, 1),
            entry(2, &other, 1),
            entry(3, &document, 2),
            entry(4, &other, 2),
        ];
        assert_eq!(log(&first), logged);
        assert_eq!(log(&second), logged);
    }

    /// Reads `document`'s envelope bytes as `storage` keeps them.
    fn bytes(
        storage: &FileCollaborationStorage,
        document: &CollaborationDocumentId,
    ) -> Option<Vec<u8>> {
        storage
            .read(&storage.source(document))
            .unwrap()
            .map(|kept| kept.bytes)
    }

    /// A write of several envelopes that was stopped once it appended its line is part of the
    /// log, and the next write finishes it before it writes: each envelope the stopped write
    /// keeps is in place and each it removes is gone, whether the stopped write moved none of
    /// its envelopes into place or some. The log reads the stopped write's entries before and
    /// after it is finished, and the next write's entries follow them.
    ///
    /// The test makes each stopped write as a write of several envelopes makes its first steps:
    /// it stages the envelopes the write keeps beside their files, then appends the write's line
    /// under the log's lock. The partly finished write then moves one staged envelope into place.
    #[test]
    fn a_write_of_several_envelopes_stopped_after_its_line_is_finished_by_the_next_write() {
        for moved_one in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let storage = storage(root.path());
            let (replaced, made, removed, other) = (
                note("replaced"),
                note("made"),
                note("removed"),
                note("other"),
            );
            write(&storage, &replaced, b"first", &[1]);
            write(&storage, &removed, b"removed", &[1]);
            let directory = storage.entity_dir("Note").unwrap().unwrap();
            let change = Change::new(
                3,
                [
                    (
                        replaced.clone(),
                        Some(sha256_hex(b"second")),
                        vec![Some(position(2))],
                    ),
                    (
                        made.clone(),
                        Some(sha256_hex(b"made")),
                        vec![Some(position(1))],
                    ),
                    (removed.clone(), None, vec![None]),
                ],
            );
            for (document, bytes) in [(&replaced, b"second".as_slice()), (&made, b"made")] {
                let staged = FileCollaborationStorage::staged_name(document, change.sequence);
                directory
                    .write(WriteDurability::System, &staged, bytes)
                    .unwrap();
            }
            storage.writing(|log| log.append_change(&change)).unwrap();
            if moved_one {
                let staged = FileCollaborationStorage::staged_name(&made, change.sequence);
                let name = FileCollaborationStorage::envelope_name(&made);
                directory.rename(&staged, &name).unwrap();
            }
            let logged = vec![
                entry(1, &replaced, 1),
                entry(2, &removed, 1),
                entry(3, &replaced, 2),
                entry(4, &made, 1),
                LoggedChange {
                    sequence: 5,
                    document: removed.clone(),
                    position: None,
                },
            ];
            assert_eq!(
                log(&storage),
                logged,
                "the stopped write is part of the log"
            );

            write(&storage, &other, b"other", &[1]);
            assert_eq!(
                bytes(&storage, &replaced).as_deref(),
                Some(b"second".as_slice())
            );
            assert_eq!(bytes(&storage, &made).as_deref(), Some(b"made".as_slice()));
            assert_eq!(bytes(&storage, &removed), None);
            let mut after = logged;
            after.push(entry(6, &other, 1));
            assert_eq!(log(&storage), after, "the next write's entry follows");
        }
    }

    /// A write that was stopped after it appended its line and before it changed its envelope
    /// logs nothing: the log reads as it did before the write, and the next write's entry takes
    /// the sequence the stopped write's would have. This holds for a stopped write that would
    /// have replaced an envelope, removed one, or kept the first envelope of a document.
    ///
    /// The test makes each stopped write by appending the write's line under the log's lock, as
    /// a write does, and leaving the envelope as it was.
    #[test]
    fn a_write_stopped_before_it_changed_its_envelope_logs_nothing() {
        let root = tempfile::tempdir().unwrap();
        let storage = storage(root.path());
        let (document, absent) = (note("a"), note("absent"));
        write(&storage, &document, b"kept", &[1]);
        let mut logged = vec![entry(1, &document, 1)];
        let unwritten = sha256_hex(b"never written");
        let stopped: [(
            &CollaborationDocumentId,
            Option<&str>,
            Option<JournalPosition>,
        ); 3] = [
            (&document, Some(&unwritten), Some(position(2))),
            (&document, None, None),
            (&absent, Some(&unwritten), Some(position(1))),
        ];
        for (generation, (stopped_at, version, position)) in (2..).zip(stopped) {
            storage
                .writing(|log| log.append(stopped_at, version, vec![position]))
                .unwrap();
            assert_eq!(
                log(&storage),
                logged,
                "after a stopped write of {stopped_at:?}"
            );
            assert_eq!(
                storage
                    .read(&storage.source(&document))
                    .unwrap()
                    .map(|kept| kept.bytes),
                Some(b"kept".to_vec())
            );

            let next = note(&format!("written after stop {generation}"));
            write(&storage, &next, b"next", &[generation]);
            logged.push(entry(logged.len() as u64 + 1, &next, generation));
            assert_eq!(log(&storage), logged);
        }
    }

    /// A write that finished stays in the log whatever becomes of its envelope afterwards: the
    /// log holds the write's entry, and the next write's entry takes the sequence after it.
    ///
    /// The test damages an envelope through the file system, as a program other than the store
    /// would, after each of three writes: it removes the first envelope of a document, puts
    /// other bytes in place of an envelope a write replaced, and puts an envelope back where a
    /// write removed one. After each it reads the log and writes through the store again. The
    /// second of those writes removes the damaged envelope, as a reset of a document the store
    /// cannot read does.
    #[test]
    fn a_finished_write_stays_in_the_log_whatever_becomes_of_its_envelope() {
        let root = tempfile::tempdir().unwrap();
        let storage = storage(root.path());
        let (first, second, third) = (note("a"), note("b"), note("c"));
        let removal = |sequence, document: &CollaborationDocumentId| LoggedChange {
            sequence,
            document: document.clone(),
            position: None,
        };

        write(&storage, &first, b"one", &[1]);
        std::fs::remove_file(storage.source(&first)).unwrap();
        let mut logged = vec![entry(1, &first, 1)];
        assert_eq!(log(&storage), logged, "after the first envelope is removed");

        write(&storage, &second, b"one", &[1]);
        write(&storage, &second, b"two", &[2]);
        std::fs::write(storage.source(&second), b"damaged").unwrap();
        logged.extend([entry(2, &second, 1), entry(3, &second, 2)]);
        assert_eq!(log(&storage), logged, "after an envelope is damaged");

        let damaged = sha256_hex(b"damaged");
        assert!(storage.compare_and_remove(&second, &damaged).unwrap());
        std::fs::write(storage.source(&second), b"put back").unwrap();
        logged.push(removal(4, &second));
        assert_eq!(
            log(&storage),
            logged,
            "after a removed envelope is put back"
        );

        write(&storage, &third, b"one", &[1]);
        logged.push(entry(5, &third, 1));
        assert_eq!(log(&storage), logged);
    }

    /// A write that was stopped after it changed its envelope and before it appended its empty
    /// line is part of the log: the log holds the write's entries, and the next write's entry
    /// takes the sequence after them.
    ///
    /// The test makes the stopped write by appending the write's line under the log's lock, as
    /// a write does, and putting the bytes the line names in place of the envelope.
    #[test]
    fn a_write_stopped_after_it_changed_its_envelope_is_logged() {
        let root = tempfile::tempdir().unwrap();
        let storage = storage(root.path());
        let (document, other) = (note("a"), note("b"));
        write(&storage, &document, b"one", &[1]);

        storage
            .writing(|log| {
                let positions = vec![Some(position(2)), Some(position(3))];
                log.append(&document, Some(&sha256_hex(b"two")), positions)
            })
            .unwrap();
        std::fs::write(storage.source(&document), b"two").unwrap();
        let mut logged = vec![
            entry(1, &document, 1),
            entry(2, &document, 2),
            entry(3, &document, 3),
        ];
        assert_eq!(log(&storage), logged);

        write(&storage, &other, b"one", &[1]);
        logged.push(entry(4, &other, 1));
        assert_eq!(log(&storage), logged);
    }

    /// Bytes after the log's last line end are an append that did not finish: they are no entry,
    /// and the next write's line replaces them.
    #[test]
    fn an_append_that_did_not_finish_is_no_entry() {
        let root = tempfile::tempdir().unwrap();
        let storage = storage(root.path());
        let document = note("a");
        write(&storage, &document, b"one", &[1]);
        std::fs::OpenOptions::new()
            .append(true)
            .open(root.path().join(CHANGE_LOG_FILE))
            .unwrap()
            .write_all(b"{\"sequence\":2,\"entity\":\"No")
            .unwrap();
        assert_eq!(log(&storage), [entry(1, &document, 1)]);

        write(&storage, &document, b"two", &[2]);
        assert_eq!(
            log(&storage),
            [entry(1, &document, 1), entry(2, &document, 2)]
        );
    }

    /// A log many times longer than a read scans is read from every sequence: a read after each
    /// sequence answers the entries that follow it, in order.
    ///
    /// The writes log one, two or three entries each, and every eleventh is of a document whose
    /// resource id is longer than the chunk a read looks for a line start in, so the lines differ
    /// in length and some span chunks.
    #[test]
    fn a_long_change_log_is_read_from_every_sequence() {
        let root = tempfile::tempdir().unwrap();
        let storage = storage(root.path());
        let documents = [note("a"), note("b"), note(&"long ".repeat(1500))];
        let mut expected = Vec::new();
        for turn in 0..600u64 {
            let document = &documents[if turn % 11 == 0 { 2 } else { turn as usize % 2 }];
            let generations: Vec<u64> = (0..=turn % 3).map(|change| turn * 4 + change).collect();
            write(&storage, document, &turn.to_le_bytes(), &generations);
            for generation in generations {
                expected.push(entry(expected.len() as u64 + 1, document, generation));
            }
        }
        let length = std::fs::metadata(root.path().join(CHANGE_LOG_FILE))
            .unwrap()
            .len();
        assert!(length > 8 * SCANNED, "a log of {length} bytes");

        assert_eq!(log(&storage), expected);
        for after in 0..=expected.len() + 1 {
            let following: Vec<LoggedChange> =
                expected.iter().skip(after).take(3).cloned().collect();
            assert_eq!(
                storage.change_log(after as u64, 3).unwrap(),
                following,
                "after {after}"
            );
        }
    }
}
