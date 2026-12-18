//! Copyright (c) Scott A Dixon
//!
//! The SQLite database a store is held in.

use clerkenwell_store::{StoreError, StoreResult};
use rusqlite::{Connection, TransactionBehavior};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

/// The format of a database this release writes and reads, which the database keeps as its
/// `user_version`.
const FORMAT: i64 = 3;

/// The tables of a database in [`FORMAT`].
///
/// An audit record's `timestamp` is its milliseconds as sixteen bytes, most significant first, so
/// that timestamps order as they are kept.
const SCHEMA: &str = "
    CREATE TABLE envelope (
        entity TEXT NOT NULL,
        resource TEXT NOT NULL,
        version TEXT NOT NULL,
        bytes BLOB NOT NULL,
        PRIMARY KEY (entity, resource)
    );
    CREATE TABLE history_block (
        entity TEXT NOT NULL,
        resource TEXT NOT NULL,
        digest BLOB NOT NULL,
        bytes BLOB NOT NULL,
        PRIMARY KEY (entity, resource, digest)
    );
    CREATE TABLE evidence (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        entity TEXT NOT NULL,
        resource TEXT NOT NULL,
        label TEXT NOT NULL,
        bytes BLOB NOT NULL
    );
    CREATE TABLE audit (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        timestamp BLOB NOT NULL,
        actor_id TEXT NOT NULL,
        actor TEXT NOT NULL,
        entity TEXT NOT NULL,
        resource TEXT NOT NULL,
        event TEXT NOT NULL
    );
    CREATE TABLE change_log (
        sequence INTEGER PRIMARY KEY,
        entity TEXT NOT NULL,
        resource TEXT NOT NULL,
        incarnation TEXT,
        generation INTEGER
    );
";

/// One SQLite database, which holds a store. Clones share the database's connection, and each
/// use of the database through them takes its turn on that connection.
///
/// A `Database` holds its file against every other connection for as long as it or a clone of
/// it lives: the connection is in SQLite's exclusive locking mode. A second [`Database::open`]
/// of the file fails with [`DATABASE_HELD`](crate::reason_codes::DATABASE_HELD), whichever
/// process asks, and another program fails to read the file or to write to it. The operating
/// system releases the hold when the process exits, however it exits.
///
/// The database is in SQLite's write-ahead-log mode: while it is open, its file stands with a
/// `-wal` file beside it, and the two together are the database.
#[derive(Clone)]
pub struct Database {
    path: Arc<PathBuf>,
    connection: Arc<Mutex<Connection>>,
}

/// How far a write of a [`Database`] goes before the store relies on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Durability {
    /// Through to the storage device, so a write survives a loss of power. On macOS this flushes
    /// the drive's cache.
    Device,
    /// To the operating system, so a write survives the process stopping or crashing.
    System,
}

impl fmt::Debug for Database {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Database")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

impl Database {
    /// The database at `path`, created when absent, whose writes go as far as `durability` asks
    /// before the store relies on them. A database in a format another release wrote is refused.
    ///
    /// The database is held from this call. While another `Database` or another program's
    /// connection holds the file, the call fails with
    /// [`DATABASE_HELD`](crate::reason_codes::DATABASE_HELD) as its `code` and does not change
    /// the file.
    pub fn open(path: &Path, durability: Durability) -> StoreResult<Self> {
        let failed = |error: rusqlite::Error| {
            if error.sqlite_error_code() == Some(rusqlite::ErrorCode::DatabaseBusy) {
                return StoreError::conflict(format!(
                    "Another connection holds the SQLite database {}. Close it before opening \
                     the database here.",
                    path.display()
                ))
                .with_data(serde_json::json!({ "code": crate::reason_codes::DATABASE_HELD }));
            }
            StoreError::internal(format!("The SQLite database {}: {error}", path.display()))
        };
        let mut connection = Connection::open(path).map_err(failed)?;
        // A held database is reported at once: the connection does not wait for the holder.
        connection
            .busy_timeout(std::time::Duration::ZERO)
            .map_err(failed)?;
        // Set before the first access, so the connection takes the file's lock at that access
        // and keeps it until the connection closes.
        connection
            .pragma_update(None, "locking_mode", "EXCLUSIVE")
            .map_err(failed)?;
        connection
            .pragma_update(None, "journal_mode", "WAL")
            .map_err(failed)?;
        let synchronous = match durability {
            Durability::Device => "FULL",
            Durability::System => "NORMAL",
        };
        connection
            .pragma_update(None, "synchronous", synchronous)
            .map_err(failed)?;
        // On macOS a sync reaches the drive only when it flushes the drive's cache.
        connection
            .pragma_update(None, "fullfsync", durability == Durability::Device)
            .map_err(failed)?;
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(failed)?;
        let format: i64 = transaction
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .map_err(failed)?;
        match format {
            0 => {
                transaction.execute_batch(SCHEMA).map_err(failed)?;
                transaction
                    .pragma_update(None, "user_version", FORMAT)
                    .map_err(failed)?;
            }
            FORMAT => {}
            other => {
                return Err(StoreError::internal(format!(
                    "The SQLite database {} is in format {other}, which another release wrote.",
                    path.display()
                )))
            }
        }
        transaction.commit().map_err(failed)?;
        Ok(Self {
            path: Arc::new(path.to_owned()),
            connection: Arc::new(Mutex::new(connection)),
        })
    }

    /// The database's connection, held against every other use of the database through this
    /// handle and its clones.
    pub(crate) fn connection(&self) -> MutexGuard<'_, Connection> {
        self.connection
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A database whose `user_version` is not the format this release writes is refused, and is
    /// left as it was: the test sets a later version through a connection of its own and reads
    /// the version back after the refusal.
    #[test]
    fn a_database_in_a_format_another_release_wrote_is_refused() {
        let scratch = tempfile::tempdir().unwrap();
        let path = scratch.path().join("store.sqlite");
        drop(Database::open(&path, Durability::System).unwrap());
        let later = FORMAT + 1;
        let outside = Connection::open(&path).unwrap();
        outside.pragma_update(None, "user_version", later).unwrap();

        assert!(Database::open(&path, Durability::System).is_err());
        let kept: i64 = outside
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap();
        assert_eq!(kept, later);
    }

    fn is_held(error: &StoreError) -> bool {
        error.data.as_ref().and_then(|data| data["code"].as_str())
            == Some(crate::reason_codes::DATABASE_HELD)
    }

    /// Keeps `label` in `database`, as a preserved envelope's label.
    fn keep(database: &Database, label: &str) {
        database
            .connection()
            .execute(
                "INSERT INTO evidence (entity, resource, label, bytes) VALUES ('note', 'a', ?1, x'')",
                [label],
            )
            .unwrap();
    }

    /// The labels `database` keeps, in the order they were kept.
    fn labels(database: &Database) -> Vec<String> {
        let connection = database.connection();
        let mut reading = connection
            .prepare("SELECT label FROM evidence ORDER BY id")
            .unwrap();
        reading
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }

    /// While a database or a clone of it lives, a second open of its file fails as
    /// `database_held`, and the database then holds what it held. Once the last clone is
    /// dropped, the file opens again and holds the same.
    #[test]
    fn a_held_database_refuses_a_second_open_until_its_last_clone_is_dropped() {
        let scratch = tempfile::tempdir().unwrap();
        let path = scratch.path().join("store.sqlite");
        let first = Database::open(&path, Durability::System).unwrap();
        keep(&first, "kept");
        let clone = first.clone();

        let refused = Database::open(&path, Durability::System).unwrap_err();
        assert!(is_held(&refused), "{refused:?}");
        drop(first);
        let refused = Database::open(&path, Durability::System).unwrap_err();
        assert!(is_held(&refused), "{refused:?}");
        assert_eq!(labels(&clone), ["kept"]);

        drop(clone);
        let reopened = Database::open(&path, Durability::System).unwrap();
        assert_eq!(labels(&reopened), ["kept"]);
    }

    /// A connection that another program would open to a held database fails to read the
    /// database and fails to write to it, and the database then holds what it held.
    #[test]
    fn a_held_database_refuses_the_reads_and_the_writes_of_another_connection() {
        let scratch = tempfile::tempdir().unwrap();
        let path = scratch.path().join("store.sqlite");
        let held = Database::open(&path, Durability::System).unwrap();
        keep(&held, "kept");

        let outside = Connection::open(&path).unwrap();
        outside.busy_timeout(std::time::Duration::ZERO).unwrap();
        let busy = |error: rusqlite::Error| {
            assert_eq!(
                error.sqlite_error_code(),
                Some(rusqlite::ErrorCode::DatabaseBusy),
                "{error}"
            );
        };
        busy(
            outside
                .query_row("SELECT label FROM evidence", [], |row| {
                    row.get::<_, String>(0)
                })
                .unwrap_err(),
        );
        busy(
            outside
                .execute("UPDATE evidence SET label = 'another'", [])
                .unwrap_err(),
        );
        assert_eq!(labels(&held), ["kept"]);
    }

    /// A database opens at either durability, again once it exists.
    #[test]
    fn a_database_opens_at_each_durability() {
        let scratch = tempfile::tempdir().unwrap();
        let path = scratch.path().join("store.sqlite");
        for durability in [Durability::Device, Durability::System] {
            Database::open(&path, durability).unwrap();
        }
    }
}
