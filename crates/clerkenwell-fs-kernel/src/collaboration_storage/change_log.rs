//! Copyright (c) Scott A Dixon
//!
//! The change log of a file-backed store.
//!
//! `changes.ndjson` holds one line for each write to an envelope: the document, the version the
//! write leaves the envelope at, and the entries the write logs. A write appends its line,
//! changes its envelope and then appends an empty line, all under `changes.lock`, the store's
//! write lock. A line that an empty line or another write's line follows is part of the log,
//! whatever its document's envelope holds afterwards.
//!
//! A last line that nothing follows is of a write that was stopped. The stopped write's line is
//! part of the log when its document's envelope is at the version the line names: a read passes
//! over a last line whose envelope is not, and the next write replaces that line.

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
#[derive(Debug, Serialize, Deserialize)]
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

impl Write {
    /// The sequence of the entry logged after this write's.
    fn next(&self) -> u64 {
        self.sequence + self.entries.len() as u64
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
) -> StoreResult<Option<(Write, u64, u64)>> {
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
        let Some((write, _, next)) = write_from(file, start, end)? else {
            break;
        };
        let document = CollaborationDocumentId::new(write.entity, write.resource_id);
        entries.extend(
            (write.sequence..)
                .zip(write.entries)
                .filter(|(sequence, _)| *sequence > after)
                .take(limit - entries.len())
                .map(|(sequence, position)| LoggedChange {
                    sequence,
                    document: document.clone(),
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
        let logged = entries.len() as u64;
        let mut line = serde_json::to_vec(&Write {
            sequence: self.next,
            entity: document.entity.clone(),
            resource_id: document.resource_id.clone(),
            version: version.map(str::to_owned),
            entries,
        })
        .map_err(|error| StoreError::internal(error.to_string()))?;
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
    /// Runs `write` while holding the store's write lock, the lock file of the change log. A
    /// write to an envelope appends its line to the log it is given, changes the envelope and
    /// settles the line.
    pub(super) fn writing<T>(
        &self,
        write: impl FnOnce(&mut ChangeLog<'_>) -> StoreResult<T>,
    ) -> StoreResult<T> {
        let records = self.records.create(self.durability)?;
        records.with_lock(CHANGE_LOG_LOCK_FILE, "the change log", || {
            let mut file = records.open_state(CHANGE_LOG_FILE)?;
            let (end, next) = self.log_end(&mut file)?;
            write(&mut ChangeLog {
                storage: self,
                records: &records,
                file,
                end,
                next,
            })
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
            let (end, _) = self.log_end(&mut file)?;
            entries_after(&mut file, end, after, limit)
        })
    }

    /// How many of `file`'s bytes are the log's, and the sequence the next entry takes. The
    /// bytes after the last line end are an append that did not finish. A last write's line
    /// that an empty line follows is the log's. A last write's line that nothing follows is of
    /// a write that was stopped: the line is the log's when its document's envelope is at the
    /// version the line names, and is otherwise of a write that did not change the envelope.
    fn log_end(&self, file: &mut std::fs::File) -> StoreResult<(u64, u64)> {
        let complete = complete_length(file).map_err(reading)?;
        if complete == 0 {
            return Ok((0, 1));
        }
        let settled = complete > 1 && newline_at(file, complete - 2)?;
        let line_end = complete - u64::from(settled);
        let line = complete_within(file, line_end - 1).map_err(reading)?;
        let Some((write, start, _)) = write_from(file, line, line_end)? else {
            return Err(StoreError::internal(
                "Invalid collaboration change log: no write's line ends the log.",
            ));
        };
        if settled {
            return Ok((complete, write.next()));
        }
        let document =
            CollaborationDocumentId::new(write.entity.clone(), write.resource_id.clone());
        let kept = match self.entity_dir(&document.entity)? {
            Some(directory) => directory.read_optional(&Self::envelope_name(&document))?,
            None => None,
        };
        if kept.as_deref().map(sha256_hex) == write.version {
            Ok((complete, write.next()))
        } else {
            Ok((start, write.sequence))
        }
    }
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
