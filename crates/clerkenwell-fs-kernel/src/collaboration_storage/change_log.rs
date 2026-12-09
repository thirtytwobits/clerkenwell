//! Copyright (c) Scott A Dixon
//!
//! The change log of a file-backed store.
//!
//! `changes.ndjson` holds one line for each write to an envelope: the document, the version the
//! write leaves the envelope at, and the entries the write logs. A write appends its line and
//! then changes its envelope, both under `changes.lock`, so the last line may be of a write that
//! was stopped before it changed its envelope. The last line is part of the log only while its
//! document's envelope is at the version the line names: a read passes over a last line whose
//! envelope is not, and the next write replaces that line. A write that logs no entry appends a
//! line too, so the last line is always of the last write to its document.

use super::{append_record, complete_length, complete_within, FileCollaborationStorage, Place};
use crate::hashing::sha256_hex;
use clerkenwell_store::{
    CollaborationDocumentId, JournalPosition, LoggedChange, StoreError, StoreResult,
};
use serde::{Deserialize, Serialize};
use std::io::{BufRead, BufReader, Seek, SeekFrom};

pub(super) const CHANGE_LOG_FILE: &str = "changes.ndjson";
const CHANGE_LOG_LOCK_FILE: &str = "changes.lock";

/// The most bytes of lines a read passes over, one line after another, before the first line
/// that holds an entry it answers. A read finds where to start among more by halving.
const SCANNED: u64 = 16 * 1024;

/// One line of the change log: a write to one envelope.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Write {
    /// The sequence of the write's first entry, which is that of the next entry logged when the
    /// write logs none.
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

/// The write whose line starts at `start`, and where the line after it starts.
fn write_at(file: &mut std::fs::File, start: u64) -> StoreResult<(Write, u64)> {
    let mut line = Vec::new();
    file.seek(SeekFrom::Start(start))
        .and_then(|_| BufReader::new(&mut *file).read_until(b'\n', &mut line))
        .map_err(reading)?;
    let write = serde_json::from_slice(&line).map_err(|error| {
        StoreError::internal(format!("Invalid collaboration change log line: {error}"))
    })?;
    Ok((write, start + line.len() as u64))
}

/// The entries after `after` among the lines in the first `end` bytes of `file`, oldest first
/// and at most `limit` of them.
fn entries_after(
    file: &mut std::fs::File,
    end: u64,
    after: u64,
    limit: usize,
) -> StoreResult<Vec<LoggedChange>> {
    // No line that starts before `low` holds an entry after `after`. The line that starts at
    // `high` holds one or follows a line that does, unless `high` is the end.
    let (mut low, mut high) = (0, end);
    while high - low > SCANNED {
        let middle = low + (high - low) / 2;
        let start = complete_within(file, middle).map_err(reading)?;
        let (write, next) = write_at(file, start)?;
        if write.next() > after.saturating_add(1) {
            high = start;
        } else {
            low = next;
        }
    }
    let mut entries = Vec::new();
    let mut start = low;
    while start < end && entries.len() < limit {
        let (write, next) = write_at(file, start)?;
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

/// The change log, held under its lock by a write to one envelope.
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
    /// changes the envelope.
    pub(super) fn append(
        &mut self,
        document: &CollaborationDocumentId,
        version: Option<&str>,
        entries: Vec<Option<JournalPosition>>,
    ) -> StoreResult<()> {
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
        .map_err(|error| {
            StoreError::internal(format!(
                "Could not append to the collaboration change log: {error}"
            ))
        })
    }
}

impl FileCollaborationStorage {
    /// Runs `write`, which appends its line to the change log and then changes its envelope,
    /// while holding the log's lock.
    pub(super) fn logging<T>(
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
    /// bytes after the last line end are an append that did not finish. The last line is the
    /// log's when its document's envelope is at the version the line names, and is otherwise of
    /// a write that was stopped before it changed the envelope.
    fn log_end(&self, file: &mut std::fs::File) -> StoreResult<(u64, u64)> {
        let complete = complete_length(file).map_err(reading)?;
        if complete == 0 {
            return Ok((0, 1));
        }
        let start = complete_within(file, complete - 1).map_err(reading)?;
        let (write, _) = write_at(file, start)?;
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
    use std::io::Write as _;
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
                .logging(|log| log.append(stopped_at, version, vec![position]))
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
    /// The writes log none, one or two entries each, and every eleventh is of a document whose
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
            let generations: Vec<u64> = (0..turn % 3).map(|change| turn * 3 + change).collect();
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
