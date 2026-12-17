//! Copyright (c) Scott A Dixon
//!
//! Log documents kept as rows of a [`Database`]. A document's records are kept under the
//! document's incarnation, so the records of a document that was removed are never read as those
//! of a document created after it.

use crate::database::Database;
use clerkenwell_events::Principal;
use clerkenwell_fs_kernel::leases::{Lease, Leases};
use clerkenwell_fs_kernel::{DocumentId, KernelError, KernelResult, WallClock};
use clerkenwell_fs_logs::{
    reason_codes, BlobRef, Listed, LogCommit, LogFault, LogImage, LogStore, NewRecord, Position,
    Revision, StoredHead, StoredRecord, WriteId,
};
use jiff::Timestamp;
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde_json::Value;
use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use uuid::Uuid;

/// The part a document whose last record is absent is missing.
const RECORDS: &str = "records";

/// Log documents kept in a [`Database`], written under the leases the store is given and recorded
/// on its clock.
///
/// A document is a row holding its head, its next position and the position of its last record,
/// and a row for each of its records. A document exists when its row does. A write is one
/// transaction. A revision is the document's incarnation tagged by a count of the document's
/// writes.
///
/// A read reports a document it cannot read by a fault: `log_inaccessible` when SQLite refuses a
/// read of the document's rows, `log_invalid` when a row does not hold what the store writes
/// there, and `log_missing` when the document's last record is absent. A write to such a document
/// is refused with the same fault.
pub struct SqliteLogStore {
    database: Database,
    leases: Arc<dyn Leases>,
    clock: WallClock,
    /// The last write to each document, which a retry under the same lease repeats.
    last: Mutex<HashMap<DocumentId, LastWrite>>,
}

impl fmt::Debug for SqliteLogStore {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SqliteLogStore")
            .field("database", &self.database)
            .field("leases", &self.leases)
            .finish_non_exhaustive()
    }
}

/// The last write to a document: its lease's epoch, its id, its base, and the revision it gave,
/// or none for a removal.
struct LastWrite {
    epoch: u64,
    id: WriteId,
    base: Option<Revision>,
    given: Option<Revision>,
}

/// A document as its row holds it.
struct Held {
    incarnation: Uuid,
    writes: i64,
    format: u32,
    head: Value,
    next: Position,
    last: Option<Position>,
}

impl Held {
    fn revision(&self) -> Revision {
        revision(self.incarnation, self.writes)
    }
}

/// What a write leaves in a document's row.
struct Change {
    format: u32,
    /// The head, or none to keep the head the row holds.
    head: Option<Value>,
    next: Position,
    last: Option<Position>,
}

/// The revision of `incarnation` after `writes` writes.
fn revision(incarnation: Uuid, writes: i64) -> Revision {
    Revision::new(incarnation, writes.to_string()).expect("a count is a tag")
}

/// `position` as a row keeps it.
fn kept(position: Position) -> i64 {
    position.get().cast_signed() ^ i64::MIN
}

/// The position a row keeps as `kept`.
fn position(kept: i64) -> Position {
    Position::new((kept ^ i64::MIN).cast_unsigned())
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The refusal of a write or a read over `revision` while `document` is at another or at none.
fn stale(document: &DocumentId, revision: &Revision) -> KernelError {
    KernelError::conflict(format!(
        "The log document {document} is not at revision {revision}."
    ))
    .with_reason(reason_codes::LOG_STALE)
}

/// Refuses a page of none.
fn require_limit(limit: usize) -> KernelResult<()> {
    if limit == 0 {
        return Err(KernelError::invalid_request(
            "A page of log documents or records holds at least one.",
        ));
    }
    Ok(())
}

/// A page's limit as a statement takes it.
fn page(limit: usize) -> i64 {
    i64::try_from(limit).unwrap_or(i64::MAX)
}

/// The failure of a write to `document` that SQLite refused.
fn refused(document: &DocumentId) -> impl Fn(rusqlite::Error) -> KernelError + '_ {
    move |error| KernelError::internal(format!("The log document {document}: {error}"))
}

/// The fault a failed read of a document's rows reports: storage refused the read when SQLite
/// failed it, and what is stored breaks the store's contract when a column holds a value of
/// another kind than the store writes there.
fn fault(error: rusqlite::Error) -> LogFault {
    let detail = error.to_string();
    match error {
        rusqlite::Error::SqliteFailure(..) => LogFault::Inaccessible { detail },
        _ => LogFault::Invalid { detail },
    }
}

/// The fault of `part` of a document not being what the store writes there.
fn invalid(part: impl fmt::Display, error: impl fmt::Display) -> LogFault {
    LogFault::Invalid {
        detail: format!("{part}: {error}"),
    }
}

/// What `document`'s row holds, or `None` when the document does not exist.
fn held(connection: &Connection, document: &DocumentId) -> Result<Option<Held>, LogFault> {
    let Some((incarnation, writes, format, head, next, last, anchored)) = connection
        .query_row(
            "SELECT incarnation, writes, format, head, next, last,
                    last IS NULL OR EXISTS (
                        SELECT 1 FROM log_record AS record
                        WHERE record.incarnation = document.incarnation
                          AND record.position = document.last)
             FROM log_document AS document WHERE entity = ?1 AND resource = ?2",
            params![document.entity(), document.resource()],
            |row| {
                Ok((
                    row.get::<_, Vec<u8>>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, i64>(4)?,
                    row.get::<_, Option<i64>>(5)?,
                    row.get::<_, bool>(6)?,
                ))
            },
        )
        .optional()
        .map_err(fault)?
    else {
        return Ok(None);
    };
    let incarnation =
        Uuid::from_slice(&incarnation).map_err(|error| invalid("the incarnation", error))?;
    if writes < 0 {
        return Err(invalid("the count of writes", writes));
    }
    let format = u32::try_from(format).map_err(|error| invalid("the format", error))?;
    let head = serde_json::from_str(&head).map_err(|error| invalid("the head", error))?;
    if !anchored {
        return Err(LogFault::Missing {
            parts: vec![RECORDS.to_owned()],
        });
    }
    Ok(Some(Held {
        incarnation,
        writes,
        format,
        head,
        next: position(next),
        last: last.map(position),
    }))
}

/// `document`'s row while the document is at `base`.
fn at(connection: &Connection, document: &DocumentId, base: &Revision) -> KernelResult<Held> {
    match held(connection, document).map_err(|fault| fault.error(document))? {
        Some(held) if &held.revision() == base => Ok(held),
        _ => Err(stale(document, base)),
    }
}

/// Up to `limit` of the records of `incarnation`, from the first at or after `from`.
fn records(
    connection: &Connection,
    incarnation: Uuid,
    from: Position,
    limit: usize,
) -> Result<Vec<StoredRecord>, LogFault> {
    let mut statement = connection
        .prepare(
            "SELECT position, author, recorded, blobs, payload FROM log_record
             WHERE incarnation = ?1 AND position >= ?2 ORDER BY position LIMIT ?3",
        )
        .map_err(fault)?;
    let rows = statement
        .query_map(
            params![incarnation.as_bytes().as_slice(), kept(from), page(limit)],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                ))
            },
        )
        .map_err(fault)?;
    rows.map(|row| {
        let (kept, author, recorded, blobs, payload) = row.map_err(fault)?;
        let position = position(kept);
        let invalid = |part: &str, error: &dyn fmt::Display| {
            invalid(
                format_args!("the {part} of the record at {position}"),
                error,
            )
        };
        Ok(StoredRecord {
            position,
            author: serde_json::from_str::<Principal>(&author)
                .map_err(|error| invalid("author", &error))?,
            recorded: recorded
                .parse::<Timestamp>()
                .map_err(|error| invalid("time", &error))?,
            blobs: serde_json::from_str::<Vec<BlobRef>>(&blobs)
                .map_err(|error| invalid("blobs", &error))?,
            payload: serde_json::from_str(&payload).map_err(|error| invalid("payload", &error))?,
        })
    })
    .collect()
}

/// Keeps a record at `position` in the log of `incarnation`.
fn keep(
    connection: &Connection,
    incarnation: Uuid,
    position: Position,
    author: &Principal,
    recorded: Timestamp,
    blobs: &[BlobRef],
    payload: &Value,
) -> rusqlite::Result<()> {
    connection.execute(
        "INSERT INTO log_record (incarnation, position, author, recorded, blobs, payload)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            incarnation.as_bytes().as_slice(),
            kept(position),
            serde_json::to_string(author).expect("a principal serialises"),
            recorded.to_string(),
            serde_json::to_string(blobs).expect("blob references serialise"),
            payload.to_string(),
        ],
    )?;
    Ok(())
}

/// Keeps `image`'s records as the log of `incarnation`.
fn keep_image(
    connection: &Connection,
    incarnation: Uuid,
    image: &LogImage,
) -> rusqlite::Result<()> {
    image.records.iter().try_for_each(|record| {
        keep(
            connection,
            incarnation,
            record.position,
            &record.author,
            record.recorded,
            &record.blobs,
            &record.payload,
        )
    })
}

/// Appends `appended` to the log of `held`'s document from its next position, recorded at
/// `recorded`, and returns the next position after them and the position of the last of them.
/// Refused, with nothing appended, when the log has no positions left for them.
fn append(
    connection: &Connection,
    document: &DocumentId,
    held: &Held,
    appended: &[NewRecord],
    recorded: Timestamp,
) -> KernelResult<(Position, Option<Position>)> {
    let next = u64::try_from(appended.len())
        .ok()
        .and_then(|count| held.next.get().checked_add(count))
        .map(Position::new)
        .ok_or_else(|| KernelError::invalid_request("A log has no position after the last."))?;
    let mut last = None;
    for (record, position) in appended.iter().zip(held.next.get()..) {
        let position = Position::new(position);
        keep(
            connection,
            held.incarnation,
            position,
            &record.author,
            recorded,
            &record.blobs,
            &record.payload,
        )
        .map_err(refused(document))?;
        last = Some(position);
    }
    Ok((next, last))
}

impl SqliteLogStore {
    /// The log documents `database` holds, whose writes `leases` fence and whose records are
    /// recorded on `clock`.
    pub fn new(database: Database, leases: Arc<dyn Leases>, clock: WallClock) -> Self {
        Self {
            database,
            leases,
            clock,
            last: Mutex::new(HashMap::new()),
        }
    }

    /// Runs `write` as one transaction on the lease's document while the lease stands, as the
    /// write of `id` over `base`, and returns what `write` gives: a revision, or none for a
    /// removal. A write that repeats the id and base of the last write to the document, and is a
    /// removal as that write was or was not, is given what that write was given without running
    /// `write`.
    fn written(
        &self,
        lease: &Lease,
        id: &WriteId,
        base: Option<&Revision>,
        removal: bool,
        write: impl FnOnce(&Connection, &DocumentId) -> KernelResult<Option<Revision>>,
    ) -> KernelResult<Option<Revision>> {
        self.leases.as_ref().fenced(lease, || {
            let document = lease.document();
            let mut last = locked(&self.last);
            let retried = last.get(document).filter(|last| {
                last.epoch == lease.epoch()
                    && &last.id == id
                    && last.base.as_ref() == base
                    && last.given.is_none() == removal
            });
            if let Some(retried) = retried {
                return Ok(retried.given.clone());
            }
            let mut connection = self.database.connection();
            let transaction = connection
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(refused(document))?;
            let given = write(&transaction, document)?;
            transaction.commit().map_err(refused(document))?;
            last.insert(
                document.clone(),
                LastWrite {
                    epoch: lease.epoch(),
                    id: id.clone(),
                    base: base.cloned(),
                    given: given.clone(),
                },
            );
            Ok(given)
        })
    }

    /// Changes the lease's document over `base` and advances its revision. `change` writes the
    /// document's records and returns what the write leaves in the document's row.
    fn revise(
        &self,
        lease: &Lease,
        base: &Revision,
        id: &WriteId,
        change: impl FnOnce(&Connection, &Held) -> KernelResult<Change>,
    ) -> KernelResult<Revision> {
        let given = self.written(lease, id, Some(base), false, |connection, document| {
            let held = at(connection, document, base)?;
            let writes = held.writes.checked_add(1).ok_or_else(|| {
                KernelError::internal(format!(
                    "The log document {document} has been written more times than are counted."
                ))
            })?;
            let change = change(connection, &held)?;
            connection
                .execute(
                    "UPDATE log_document
                     SET writes = ?3, format = ?4, head = coalesce(?5, head), next = ?6, last = ?7
                     WHERE entity = ?1 AND resource = ?2",
                    params![
                        document.entity(),
                        document.resource(),
                        writes,
                        change.format,
                        change.head.map(|head| head.to_string()),
                        kept(change.next),
                        change.last.map(kept),
                    ],
                )
                .map_err(refused(document))?;
            Ok(Some(revision(held.incarnation, writes)))
        })?;
        Ok(given.expect("a write that is not a removal gives a revision"))
    }
}

impl LogStore for SqliteLogStore {
    fn create(&self, lease: &Lease, image: &LogImage) -> KernelResult<Revision> {
        let given = self.written(lease, &image.id, None, false, |connection, document| {
            if held(connection, document)
                .map_err(|fault| fault.error(document))?
                .is_some()
            {
                return Err(
                    KernelError::conflict(format!("The log document {document} exists."))
                        .with_reason(reason_codes::LOG_STALE),
                );
            }
            let next = image.next_position()?;
            let incarnation = Uuid::new_v4();
            let writes = 1;
            connection
                .execute(
                    "INSERT INTO log_document
                         (entity, resource, incarnation, writes, format, head, next, last)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                    params![
                        document.entity(),
                        document.resource(),
                        incarnation.as_bytes().as_slice(),
                        writes,
                        image.format,
                        image.head.to_string(),
                        kept(next),
                        image.records.last().map(|record| kept(record.position)),
                    ],
                )
                .and_then(|_| keep_image(connection, incarnation, image))
                .map_err(refused(document))?;
            Ok(Some(revision(incarnation, writes)))
        })?;
        Ok(given.expect("a write that is not a removal gives a revision"))
    }

    fn commit(&self, lease: &Lease, base: &Revision, commit: &LogCommit) -> KernelResult<Revision> {
        self.revise(lease, base, &commit.id, |connection, held| {
            if commit.records.is_empty() && commit.head.is_none() {
                return Err(KernelError::invalid_request(
                    "A commit carries records, a head or both.",
                ));
            }
            let (next, last) = append(
                connection,
                lease.document(),
                held,
                &commit.records,
                self.clock.utc(),
            )?;
            Ok(Change {
                format: held.format,
                head: commit.head.clone(),
                next,
                last: last.or(held.last),
            })
        })
    }

    fn rewind(
        &self,
        lease: &Lease,
        base: &Revision,
        from: Position,
        commit: &LogCommit,
    ) -> KernelResult<Revision> {
        self.revise(lease, base, &commit.id, |connection, held| {
            let document = lease.document();
            if from >= held.next {
                return Err(KernelError::invalid_request(format!(
                    "A rewind from {from} starts at or beyond the next position, {}.",
                    held.next
                )));
            }
            let incarnation = held.incarnation.as_bytes().as_slice();
            connection
                .execute(
                    "DELETE FROM log_record WHERE incarnation = ?1 AND position >= ?2",
                    params![incarnation, kept(from)],
                )
                .map_err(refused(document))?;
            let (next, last) = append(
                connection,
                document,
                held,
                &commit.records,
                self.clock.utc(),
            )?;
            let last = match last {
                Some(last) => Some(last),
                None => connection
                    .query_row(
                        "SELECT max(position) FROM log_record WHERE incarnation = ?1",
                        [incarnation],
                        |row| row.get::<_, Option<i64>>(0),
                    )
                    .map_err(refused(document))?
                    .map(position),
            };
            Ok(Change {
                format: held.format,
                head: commit.head.clone(),
                next,
                last,
            })
        })
    }

    fn replace(&self, lease: &Lease, base: &Revision, image: &LogImage) -> KernelResult<Revision> {
        self.revise(lease, base, &image.id, |connection, held| {
            let next = image.next_position()?.max(held.next);
            connection
                .execute(
                    "DELETE FROM log_record WHERE incarnation = ?1",
                    [held.incarnation.as_bytes().as_slice()],
                )
                .and_then(|_| keep_image(connection, held.incarnation, image))
                .map_err(refused(lease.document()))?;
            Ok(Change {
                format: image.format,
                head: Some(image.head.clone()),
                next,
                last: image.records.last().map(|record| record.position),
            })
        })
    }

    fn remove(&self, lease: &Lease, base: &Revision, id: &WriteId) -> KernelResult<()> {
        self.written(lease, id, Some(base), true, |connection, document| {
            let held = at(connection, document, base)?;
            connection
                .execute(
                    "DELETE FROM log_record WHERE incarnation = ?1",
                    [held.incarnation.as_bytes().as_slice()],
                )
                .and_then(|_| {
                    connection.execute(
                        "DELETE FROM log_document WHERE entity = ?1 AND resource = ?2",
                        params![document.entity(), document.resource()],
                    )
                })
                .map_err(refused(document))?;
            Ok(None)
        })?;
        Ok(())
    }

    fn head(&self, document: &DocumentId) -> KernelResult<Option<StoredHead>> {
        let held =
            held(&self.database.connection(), document).map_err(|fault| fault.error(document))?;
        Ok(held.map(|held| StoredHead {
            format: held.format,
            revision: held.revision(),
            head: held.head,
            next: held.next,
        }))
    }

    fn records(
        &self,
        document: &DocumentId,
        revision: &Revision,
        from: Position,
        limit: usize,
    ) -> KernelResult<Vec<StoredRecord>> {
        let mut connection = self.database.connection();
        let reading = connection.transaction().map_err(refused(document))?;
        let held = at(&reading, document, revision)?;
        require_limit(limit)?;
        records(&reading, held.incarnation, from, limit).map_err(|fault| fault.error(document))
    }

    fn settle(&self, _document: &DocumentId) -> KernelResult<()> {
        Ok(())
    }

    fn entities(&self) -> KernelResult<Vec<String>> {
        self.database
            .connection()
            .prepare("SELECT DISTINCT entity FROM log_document ORDER BY entity")
            .and_then(|mut statement| statement.query_map([], |row| row.get(0))?.collect())
            .map_err(|error| {
                KernelError::internal(format!("The entities of the log documents: {error}"))
            })
    }

    fn list(&self, entity: &str, after: Option<&str>, limit: usize) -> KernelResult<Vec<Listed>> {
        require_limit(limit)?;
        let failed = |error: rusqlite::Error| {
            KernelError::internal(format!("The log documents of {entity}: {error}"))
        };
        let mut connection = self.database.connection();
        let reading = connection.transaction().map_err(failed)?;
        let resources: Vec<String> = reading
            .prepare(
                "SELECT resource FROM log_document
                 WHERE entity = ?1 AND (?2 IS NULL OR resource > ?2)
                 ORDER BY resource LIMIT ?3",
            )
            .and_then(|mut statement| {
                statement
                    .query_map(params![entity, after, page(limit)], |row| row.get(0))?
                    .collect()
            })
            .map_err(failed)?;
        Ok(resources
            .into_iter()
            .filter_map(|resource| {
                let document = DocumentId::new(entity, resource);
                let state = match held(&reading, &document) {
                    Ok(held) => Ok(held?.revision()),
                    Err(fault) => Err(fault),
                };
                Some(Listed { document, state })
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clerkenwell_events::ActorKind;
    use clerkenwell_fs_kernel::clock::Moment;
    use clerkenwell_fs_kernel::durability::WriteDurability;
    use clerkenwell_fs_kernel::leases::{LeaseHolder, MemoryLeases};
    use clerkenwell_fs_logs::conformance::{Breaker, Harness};
    use clerkenwell_fs_logs::FaultKind;
    use rusqlite::limits::Limit;
    use std::path::PathBuf;
    use std::time::{Duration, SystemTime};

    /// Builds each store over a database of its own in a scratch directory, and breaks a document
    /// of the store it built last through that store's connection, because a second connection
    /// cannot open a database that is held. The
    /// databases are dropped before the directory, which Windows removes only once they are
    /// closed.
    struct SqliteHarness {
        built: Mutex<Vec<(PathBuf, Database)>>,
        scratch: tempfile::TempDir,
    }

    impl SqliteHarness {
        fn new() -> Self {
            Self {
                built: Mutex::new(Vec::new()),
                scratch: tempfile::tempdir().unwrap(),
            }
        }

        /// A database of its own, which becomes the one the harness built last.
        fn database(&self) -> Database {
            let mut built = locked(&self.built);
            let path = self.scratch.path().join(format!("{}.sqlite", built.len()));
            let database = Database::open(&path, WriteDurability::System).unwrap();
            built.push((path, database.clone()));
            database
        }

        /// The path of the database the harness built last, and the database.
        fn last(&self) -> (PathBuf, Database) {
            locked(&self.built).last().unwrap().clone()
        }
    }

    impl Harness for SqliteHarness {
        fn store(&self, leases: Arc<dyn Leases>, clock: WallClock) -> Box<dyn LogStore> {
            Box::new(SqliteLogStore::new(self.database(), leases, clock))
        }
    }

    impl Breaker for SqliteHarness {
        /// A document is broken in the rows the database keeps of it: its records are deleted,
        /// its head is replaced by text that is not JSON, or its head is replaced by a JSON
        /// string longer than the store's connection is then limited to, which SQLite refuses to
        /// read on that connection.
        fn break_document(&self, document: &DocumentId, kind: FaultKind) {
            let (_, database) = self.last();
            let outside = database.connection();
            let named = params![document.entity(), document.resource()];
            let changed = match kind {
                FaultKind::Missing => outside.execute(
                    "DELETE FROM log_record WHERE incarnation =
                         (SELECT incarnation FROM log_document
                          WHERE entity = ?1 AND resource = ?2)",
                    named,
                ),
                FaultKind::Invalid => outside.execute(
                    "UPDATE log_document SET head = 'not JSON'
                     WHERE entity = ?1 AND resource = ?2",
                    named,
                ),
                FaultKind::Inaccessible => {
                    let limit = 1 << 20;
                    let head = Value::String("a".repeat(limit as usize)).to_string();
                    let changed = outside.execute(
                        "UPDATE log_document SET head = ?3 WHERE entity = ?1 AND resource = ?2",
                        params![document.entity(), document.resource(), head],
                    );
                    outside
                        .set_limit(Limit::SQLITE_LIMIT_LENGTH, limit)
                        .unwrap();
                    changed
                }
            };
            assert_ne!(changed.unwrap(), 0);
        }
    }

    clerkenwell_fs_logs::log_store_conformance!(harness = SqliteHarness::new());
    clerkenwell_fs_logs::log_store_conformance!(broken = SqliteHarness::new());

    mod copied_to_memory {
        use super::SqliteHarness;
        use clerkenwell_fs_logs::conformance::MemoryHarness;

        clerkenwell_fs_logs::log_copy_conformance!(from = SqliteHarness::new(), to = MemoryHarness);
        clerkenwell_fs_logs::log_copy_conformance!(
            broken = SqliteHarness::new(),
            to = MemoryHarness
        );
    }

    mod copied_from_memory {
        use super::SqliteHarness;
        use clerkenwell_fs_logs::conformance::MemoryHarness;

        clerkenwell_fs_logs::log_copy_conformance!(from = MemoryHarness, to = SqliteHarness::new());
    }

    /// A store over a harness's database, the leases that fence its writes, and a wall clock
    /// stopped a second after the epoch. The store is dropped before the harness, whose scratch
    /// directory Windows removes only once its databases are closed.
    struct Setup {
        store: SqliteLogStore,
        leases: Arc<MemoryLeases>,
        harness: SqliteHarness,
    }

    impl Setup {
        fn new() -> Self {
            let harness = SqliteHarness::new();
            let leases = Arc::new(MemoryLeases::new(Duration::from_secs(60), || {
                Moment::ORIGIN
            }));
            let store = Self::over(harness.database(), &leases);
            Self {
                store,
                leases,
                harness,
            }
        }

        fn over(database: Database, leases: &Arc<MemoryLeases>) -> SqliteLogStore {
            let clock = WallClock::new(|| SystemTime::UNIX_EPOCH + Duration::from_secs(1));
            SqliteLogStore::new(database, leases.clone(), clock)
        }

        fn lease(&self, document: &DocumentId) -> Lease {
            self.leases
                .acquire(document, &LeaseHolder::new("test"))
                .unwrap()
                .unwrap()
        }

        /// Creates `document` with a head and appends `count` records to it. Returns its
        /// revision.
        fn document(&self, document: &DocumentId, count: u64) -> Revision {
            let lease = self.lease(document);
            let image = LogImage {
                id: WriteId::new("create"),
                format: 1,
                head: serde_json::json!({ "title": "a" }),
                records: Vec::new(),
                next: Position::FIRST,
            };
            let created = self.store.create(&lease, &image).unwrap();
            if count == 0 {
                return created;
            }
            let commit = LogCommit {
                id: WriteId::new("append"),
                head: None,
                records: (0..count).map(record).collect(),
            };
            self.store.commit(&lease, &created, &commit).unwrap()
        }
    }

    fn record(number: u64) -> NewRecord {
        NewRecord {
            author: Principal::new("writer", ActorKind::Human),
            blobs: Vec::new(),
            payload: serde_json::json!({ "number": number }),
        }
    }

    fn note(resource: &str) -> DocumentId {
        DocumentId::new("note", resource)
    }

    fn fault_kind<T: fmt::Debug>(result: &KernelResult<T>) -> Option<FaultKind> {
        result
            .as_ref()
            .err()
            .and_then(LogFault::of)
            .map(|fault| fault.kind())
    }

    /// A document outlives the store that wrote it: a second store over a database opened again
    /// at the same path reads the head and the records the first store read.
    #[test]
    fn a_document_outlives_the_store_that_wrote_it() {
        let setup = Setup::new();
        let document = note("a");
        let revision = setup.document(&document, 3);
        let head = setup.store.head(&document).unwrap();
        let records = setup
            .store
            .records(&document, &revision, Position::FIRST, 10)
            .unwrap();
        assert_eq!(records.len(), 3);
        let (path, _) = setup.harness.last();
        let Setup {
            store,
            leases,
            harness,
        } = setup;
        drop(store);
        drop(harness.built);

        let reopened = Setup::over(
            Database::open(&path, WriteDurability::System).unwrap(),
            &leases,
        );
        assert_eq!(reopened.head(&document).unwrap(), head);
        assert_eq!(
            reopened
                .records(&document, &revision, Position::FIRST, 10)
                .unwrap(),
            records
        );
    }

    /// Every position orders in a row as it orders in a log: the positions at both ends of the
    /// range and either side of its middle are read back from their rows, in order.
    #[test]
    fn positions_order_in_rows_as_they_order_in_a_log() {
        let positions = [0, 1, (1 << 63) - 1, 1 << 63, (1 << 63) + 1, u64::MAX].map(Position::new);
        let rows = positions.map(kept);
        assert!(rows.is_sorted());
        assert_eq!(rows.map(position), positions);
    }

    /// A write to a broken document is refused with the document's fault and leaves the document
    /// broken. Each kind of fault is tried on a document of its own, with a commit, a rewind, a
    /// replacement and a removal over the revision the document was last at.
    #[test]
    fn a_write_to_a_broken_document_is_refused_with_its_fault() {
        let setup = Setup::new();
        for kind in [
            FaultKind::Missing,
            FaultKind::Invalid,
            FaultKind::Inaccessible,
        ] {
            let document = note(&format!("{kind:?}"));
            let revision = setup.document(&document, 2);
            let lease = setup.lease(&document);
            setup.harness.break_document(&document, kind);

            let commit = LogCommit {
                id: WriteId::new("after"),
                head: None,
                records: vec![record(9)],
            };
            let image = LogImage {
                id: WriteId::new("after"),
                format: 2,
                head: Value::Null,
                records: Vec::new(),
                next: Position::FIRST,
            };
            let committed = setup.store.commit(&lease, &revision, &commit);
            assert_eq!(fault_kind(&committed), Some(kind), "{committed:?}");
            let rewound = setup
                .store
                .rewind(&lease, &revision, Position::FIRST, &commit);
            assert_eq!(fault_kind(&rewound), Some(kind), "{rewound:?}");
            let replaced = setup.store.replace(&lease, &revision, &image);
            assert_eq!(fault_kind(&replaced), Some(kind), "{replaced:?}");
            let created = setup.store.create(&lease, &image);
            assert_eq!(fault_kind(&created), Some(kind), "{created:?}");
            let removed = setup.store.remove(&lease, &revision, &commit.id);
            assert_eq!(fault_kind(&removed), Some(kind), "{removed:?}");
            let head = setup.store.head(&document);
            assert_eq!(fault_kind(&head), Some(kind), "{head:?}");
        }
    }

    /// A record whose row does not hold what the store writes there is reported as invalid by the
    /// read that reaches the record, and by no read that stops short of it. The test replaces the
    /// payload of the last of three records with text that is not JSON, through the store's
    /// connection.
    #[test]
    fn a_record_that_is_not_as_it_was_written_is_invalid_to_the_read_that_reaches_it() {
        let setup = Setup::new();
        let document = note("a");
        let revision = setup.document(&document, 3);
        let (_, database) = setup.harness.last();
        let changed = database
            .connection()
            .execute(
                "UPDATE log_record SET payload = 'not JSON' WHERE position = ?1",
                [kept(Position::new(2))],
            )
            .unwrap();
        assert_eq!(changed, 1);

        let short = setup
            .store
            .records(&document, &revision, Position::FIRST, 2);
        assert_eq!(short.unwrap().len(), 2);
        let whole = setup
            .store
            .records(&document, &revision, Position::FIRST, 3);
        assert_eq!(fault_kind(&whole), Some(FaultKind::Invalid), "{whole:?}");
    }

    /// A document whose rewind removed its last records is whole: after a rewind that appends
    /// nothing, and after one that removes every record, the document reads at the revision the
    /// rewind gave and lists without a fault.
    #[test]
    fn a_document_rewound_to_fewer_records_is_whole() {
        let setup = Setup::new();
        let document = note("a");
        let lease = setup.lease(&document);
        let mut revision = setup.document(&document, 3);
        for (from, left) in [(2, 2), (0, 0)] {
            let rewind = LogCommit {
                id: WriteId::new(format!("rewind {from}")),
                head: None,
                records: Vec::new(),
            };
            revision = setup
                .store
                .rewind(&lease, &revision, Position::new(from), &rewind)
                .unwrap();
            let records = setup
                .store
                .records(&document, &revision, Position::FIRST, 10)
                .unwrap();
            assert_eq!(records.len(), left);
            let listed = setup.store.list("note", None, 10).unwrap();
            assert_eq!(
                listed,
                [Listed {
                    document: document.clone(),
                    state: Ok(revision.clone()),
                }]
            );
        }
    }
}
