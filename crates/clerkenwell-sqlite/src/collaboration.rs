//! Copyright (c) Scott A Dixon
//!
//! Collaboration storage kept as rows of a [`Database`].

use crate::database::Database;
use clerkenwell_events::Principal;
use clerkenwell_fs_kernel::hashing::sha256_hex;
use clerkenwell_store::{
    CollaborationAuditEvent, CollaborationAuditQuery, CollaborationAuditRecord,
    CollaborationDocumentId, CollaborationStoragePort, EnvelopeWrite, JournalPosition,
    LoggedChange, StoreError, StoreResult, StoredEnvelope, WorkingStorage,
};
use rusqlite::{params, OptionalExtension, TransactionBehavior};

/// The start of each place [`CollaborationStoragePort::preserve`] names.
const EVIDENCE: &str = "evidence/";

/// Collaboration storage kept in a [`Database`]: envelopes, staged history blocks, preserved
/// envelopes, audit records and the entries of the change log are rows.
///
/// An envelope's version is the SHA-256 of its bytes, and its stamp is its version, read without
/// its bytes. A write is one transaction, which changes each envelope's row only while every
/// row holds the version the writer read, and appends the write's entries to the change log. A
/// source is the document's entity and resource with a `/` between them, each `%` and `/` of the
/// entity percent-encoded.
///
/// As a [`WorkingStorage`], its identity is the identity the database was given when it was
/// created, and its record is kept in the database, in a row no envelope or change-log entry
/// shares. Its replacement is a database beside its own, and an adoption replaces the log
/// documents the database holds with the replacement database's, in the transaction that
/// replaces its envelopes.
#[derive(Debug, Clone)]
pub struct SqliteCollaborationStorage {
    database: Database,
}

/// `entity` as a source spells it, so that the first `/` of a source ends its entity.
fn spelt(entity: &str) -> String {
    entity.replace('%', "%25").replace('/', "%2F")
}

/// The source of the envelope of `resource` in `entity`.
fn source_of(entity: &str, resource: &str) -> String {
    format!("{}/{resource}", spelt(entity))
}

/// The entity and resource of the document whose source is `source`, or `None` when no
/// document's source is spelt so.
fn named(source: &str) -> Option<(String, &str)> {
    let (entity, resource) = source.split_once('/')?;
    let entity = entity.replace("%2F", "/").replace("%25", "%");
    (source_of(&entity, resource) == source).then_some((entity, resource))
}

/// The failure of `action` on storage.
fn failed(action: impl std::fmt::Display) -> impl FnOnce(rusqlite::Error) -> StoreError {
    move |error| StoreError::internal(format!("Could not {action}: {error}"))
}

/// Appends an entry of `document` at `position` to the change log, under the sequence after the
/// last entry's. A row keeps a generation as the signed integer of the same bits.
fn log(
    writing: &rusqlite::Transaction<'_>,
    document: &CollaborationDocumentId,
    position: Option<&JournalPosition>,
) -> rusqlite::Result<usize> {
    writing.execute(
        "INSERT INTO change_log (entity, resource, incarnation, generation)
         VALUES (?1, ?2, ?3, ?4)",
        params![
            document.entity,
            document.resource_id,
            position.map(|position| &position.incarnation),
            position.map(|position| position.generation.cast_signed()),
        ],
    )
}

/// An audit record's milliseconds as its row keeps them.
fn kept(unix_ms: u128) -> [u8; 16] {
    unix_ms.to_be_bytes()
}

impl SqliteCollaborationStorage {
    /// The collaboration storage `database` holds.
    pub fn new(database: Database) -> Self {
        Self { database }
    }

    /// The bytes kept at `place`, a place [`CollaborationStoragePort::preserve`] named, or `None`
    /// when nothing is kept there.
    pub fn evidence(&self, place: &str) -> StoreResult<Option<Vec<u8>>> {
        let Some(id) = place
            .strip_prefix(EVIDENCE)
            .and_then(|id| id.parse::<i64>().ok())
            .filter(|id| format!("{EVIDENCE}{id}") == place)
        else {
            return Ok(None);
        };
        self.database
            .connection()
            .query_row("SELECT bytes FROM evidence WHERE id = ?1", [id], |row| {
                row.get(0)
            })
            .optional()
            .map_err(failed(format_args!("read the evidence at {place}")))
    }
}

fn insert_block(
    connection: &rusqlite::Connection,
    document: &CollaborationDocumentId,
    digest: [u8; 32],
    bytes: &[u8],
) -> StoreResult<()> {
    connection
        .execute(
            "INSERT INTO history_block (entity, resource, digest, bytes)
                 VALUES (?1, ?2, ?3, ?4) ON CONFLICT DO NOTHING",
            params![
                document.entity,
                document.resource_id,
                digest.as_slice(),
                bytes
            ],
        )
        .map_err(failed(format_args!(
            "stage a history block of {}",
            source_of(&document.entity, &document.resource_id)
        )))?;
    Ok(())
}

fn read(connection: &rusqlite::Connection, source: &str) -> StoreResult<Option<StoredEnvelope>> {
    let Some((entity, resource)) = named(source) else {
        return Ok(None);
    };
    connection
        .query_row(
            "SELECT version, bytes FROM envelope WHERE entity = ?1 AND resource = ?2",
            params![entity, resource],
            |row| {
                Ok(StoredEnvelope {
                    version: row.get(0)?,
                    bytes: row.get(1)?,
                })
            },
        )
        .optional()
        .map_err(failed(format_args!("read the envelope at {source}")))
}

fn history_block(
    connection: &rusqlite::Connection,
    document: &CollaborationDocumentId,
    digest: [u8; 32],
) -> StoreResult<Option<Vec<u8>>> {
    connection
        .query_row(
            "SELECT bytes FROM history_block
                 WHERE entity = ?1 AND resource = ?2 AND digest = ?3",
            params![document.entity, document.resource_id, digest.as_slice()],
            |row| row.get(0),
        )
        .optional()
        .map_err(failed(format_args!(
            "read a history block of {}",
            source_of(&document.entity, &document.resource_id)
        )))
}

impl CollaborationStoragePort for SqliteCollaborationStorage {
    fn source(&self, document: &CollaborationDocumentId) -> String {
        source_of(&document.entity, &document.resource_id)
    }

    fn sources(&self, entity: &str) -> StoreResult<Vec<String>> {
        let connection = self.database.connection();
        connection
            .prepare("SELECT resource FROM envelope WHERE entity = ?1 ORDER BY resource")
            .and_then(|mut statement| {
                statement
                    .query_map([entity], |row| {
                        Ok(source_of(entity, &row.get::<_, String>(0)?))
                    })?
                    .collect()
            })
            .map_err(failed(format_args!("list the envelopes of {entity}")))
    }

    fn entities(&self) -> StoreResult<Vec<String>> {
        let connection = self.database.connection();
        connection
            .prepare("SELECT DISTINCT entity FROM envelope ORDER BY entity")
            .and_then(|mut statement| statement.query_map([], |row| row.get(0))?.collect())
            .map_err(failed("list the entities of the envelopes"))
    }

    fn read(&self, source: &str) -> StoreResult<Option<StoredEnvelope>> {
        read(&self.database.connection(), source)
    }

    fn read_many(&self, sources: &[String]) -> StoreResult<Vec<Option<StoredEnvelope>>> {
        let connection = self.database.connection();
        sources
            .iter()
            .map(|source| read(&connection, source))
            .collect()
    }

    fn stamp(&self, source: &str) -> StoreResult<Option<String>> {
        let Some((entity, resource)) = named(source) else {
            return Ok(None);
        };
        self.database
            .connection()
            .query_row(
                "SELECT version FROM envelope WHERE entity = ?1 AND resource = ?2",
                params![entity, resource],
                |row| row.get(0),
            )
            .optional()
            .map_err(failed(format_args!("stamp the envelope at {source}")))
    }

    fn compare_and_write(
        &self,
        writes: &[EnvelopeWrite<'_>],
    ) -> StoreResult<Option<Vec<Option<String>>>> {
        EnvelopeWrite::validate_history(writes)?;
        let versions: Vec<Option<String>> = writes
            .iter()
            .map(|write| write.bytes().map(sha256_hex))
            .collect();
        let mut connection = self.database.connection();
        let kept = (|| -> StoreResult<bool> {
            let writing = connection
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(failed("start a collaboration write"))?;
            for (write, version) in writes.iter().zip(&versions) {
                let document = write.document();
                let changed = match (write.bytes(), write.expected()) {
                    (Some(bytes), None) => writing.execute(
                        "INSERT INTO envelope (entity, resource, version, bytes)
                         VALUES (?1, ?2, ?3, ?4) ON CONFLICT DO NOTHING",
                        params![document.entity, document.resource_id, version, bytes],
                    ),
                    (Some(bytes), Some(expected)) => writing.execute(
                        "UPDATE envelope SET version = ?3, bytes = ?4
                         WHERE entity = ?1 AND resource = ?2 AND version = ?5",
                        params![
                            document.entity,
                            document.resource_id,
                            version,
                            bytes,
                            expected
                        ],
                    ),
                    (None, expected) => writing.execute(
                        "DELETE FROM envelope WHERE entity = ?1 AND resource = ?2 AND version = ?3",
                        params![document.entity, document.resource_id, expected],
                    ),
                }
                .map_err(failed("write an envelope"))?;
                // Dropping the transaction rolls back the writes before this one.
                if changed != 1 {
                    return Ok(false);
                }
                for (digest, bytes) in write.history() {
                    insert_block(&writing, document, *digest, bytes)?;
                }
                for position in write.logged() {
                    log(&writing, document, position.as_ref()).map_err(failed("log a change"))?;
                }
            }
            writing
                .commit()
                .map_err(failed("commit a collaboration write"))?;
            Ok(true)
        })()?;
        Ok(kept.then_some(versions))
    }

    fn change_log(&self, after: u64, limit: usize) -> StoreResult<Vec<LoggedChange>> {
        // A sequence or a limit past what a row holds reads as the greatest a row holds.
        let after = i64::try_from(after).unwrap_or(i64::MAX);
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let connection = self.database.connection();
        connection
            .prepare(
                "SELECT sequence, entity, resource, incarnation, generation FROM change_log
                 WHERE sequence > ?1 ORDER BY sequence LIMIT ?2",
            )
            .and_then(|mut statement| {
                statement
                    .query_map([after, limit], |row| {
                        let incarnation: Option<String> = row.get(3)?;
                        let generation: Option<i64> = row.get(4)?;
                        Ok(LoggedChange {
                            sequence: row.get::<_, i64>(0)?.cast_unsigned(),
                            document: CollaborationDocumentId::new(
                                row.get::<_, String>(1)?,
                                row.get::<_, String>(2)?,
                            ),
                            position: incarnation.zip(generation).map(
                                |(incarnation, generation)| JournalPosition {
                                    incarnation,
                                    generation: generation.cast_unsigned(),
                                },
                            ),
                        })
                    })?
                    .collect()
            })
            .map_err(failed("read the change log"))
    }

    fn stage_history(
        &self,
        document: &CollaborationDocumentId,
        digest: [u8; 32],
        bytes: &[u8],
    ) -> StoreResult<()> {
        let named: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
        if sha256_hex(bytes) != named {
            return Err(StoreError::internal("Invalid history block digest."));
        }
        insert_block(&self.database.connection(), document, digest, bytes)?;
        Ok(())
    }

    fn history_block(
        &self,
        document: &CollaborationDocumentId,
        digest: [u8; 32],
    ) -> StoreResult<Option<Vec<u8>>> {
        history_block(&self.database.connection(), document, digest)
    }

    fn history_blocks(
        &self,
        requests: &[(&CollaborationDocumentId, [u8; 32])],
    ) -> StoreResult<Vec<Vec<u8>>> {
        let connection = self.database.connection();
        requests
            .iter()
            .map(|(doc, digest)| {
                history_block(&connection, doc, *digest)?
                    .ok_or_else(|| clerkenwell_store::missing_block(doc))
            })
            .collect()
    }

    fn preserve(
        &self,
        document: &CollaborationDocumentId,
        label: &str,
        bytes: &[u8],
    ) -> StoreResult<String> {
        let connection = self.database.connection();
        connection
            .execute(
                "INSERT INTO evidence (entity, resource, label, bytes) VALUES (?1, ?2, ?3, ?4)",
                params![document.entity, document.resource_id, label, bytes],
            )
            .map_err(failed(format_args!(
                "preserve the envelope at {}",
                self.source(document)
            )))?;
        Ok(format!("{EVIDENCE}{}", connection.last_insert_rowid()))
    }

    fn append_audit(&self, record: &CollaborationAuditRecord) -> StoreResult<()> {
        let actor = serde_json::to_string(&record.actor).expect("a principal serialises");
        let event = serde_json::to_string(&record.event).expect("an audit event serialises");
        self.database
            .connection()
            .execute(
                "INSERT INTO audit (timestamp, actor_id, actor, entity, resource, event)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    kept(record.timestamp_unix_ms).as_slice(),
                    record.actor.id,
                    actor,
                    record.entity,
                    record.resource_id,
                    event
                ],
            )
            .map_err(failed("append an audit record"))?;
        Ok(())
    }

    fn audit(&self, query: &CollaborationAuditQuery) -> StoreResult<Vec<CollaborationAuditRecord>> {
        let document = query.document.as_ref();
        let from = query.from_unix_ms.map(kept);
        let until = query.until_unix_ms.map(kept);
        let connection = self.database.connection();
        let mut statement = connection
            .prepare(
                "SELECT timestamp, actor, entity, resource, event FROM audit
                 WHERE (?1 IS NULL OR (entity = ?1 AND resource = ?2))
                   AND (?3 IS NULL OR actor_id = ?3)
                   AND (?4 IS NULL OR timestamp >= ?4)
                   AND (?5 IS NULL OR timestamp < ?5)
                 ORDER BY id",
            )
            .map_err(failed("read the audit records"))?;
        let rows = statement
            .query_map(
                params![
                    document.map(|document| &document.entity),
                    document.map(|document| &document.resource_id),
                    query.actor_id,
                    from.as_ref().map(<[u8; 16]>::as_slice),
                    until.as_ref().map(<[u8; 16]>::as_slice),
                ],
                |row| {
                    Ok((
                        row.get::<_, Vec<u8>>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, String>(4)?,
                    ))
                },
            )
            .and_then(Iterator::collect::<Result<Vec<_>, _>>)
            .map_err(failed("read the audit records"))?;
        rows.into_iter()
            .map(|(timestamp, actor, entity, resource_id, event)| {
                let unreadable = |detail: String| {
                    StoreError::internal(format!("An audit record is not as it was kept: {detail}"))
                };
                Ok(CollaborationAuditRecord {
                    timestamp_unix_ms: <[u8; 16]>::try_from(timestamp.as_slice())
                        .map(u128::from_be_bytes)
                        .map_err(|error| unreadable(error.to_string()))?,
                    actor: serde_json::from_str::<Principal>(&actor)
                        .map_err(|error| unreadable(error.to_string()))?,
                    entity,
                    resource_id,
                    event: serde_json::from_str::<CollaborationAuditEvent>(&event)
                        .map_err(|error| unreadable(error.to_string()))?,
                })
            })
            .collect()
    }

    fn settle(&self, _: &CollaborationDocumentId) -> StoreResult<()> {
        Ok(())
    }

    fn discard_audit_before(&self, unix_ms: u128) -> StoreResult<usize> {
        self.database
            .connection()
            .execute(
                "DELETE FROM audit WHERE timestamp < ?1",
                [kept(unix_ms).as_slice()],
            )
            .map_err(failed("discard audit records"))
    }
}

impl WorkingStorage for SqliteCollaborationStorage {
    fn identity(&self) -> StoreResult<String> {
        self.database
            .connection()
            .query_row("SELECT identity FROM working_storage", [], |row| row.get(0))
            .map_err(failed("read the identity of the database"))
    }

    fn record(&self) -> StoreResult<Option<Vec<u8>>> {
        self.database
            .connection()
            .query_row("SELECT record FROM working_storage", [], |row| row.get(0))
            .map_err(failed("read the record of the portable files"))
    }

    fn compare_and_record(&self, expected: Option<&[u8]>, bytes: &[u8]) -> StoreResult<bool> {
        self.database
            .connection()
            .execute(
                "UPDATE working_storage SET record = ?2 WHERE record IS ?1",
                params![expected, bytes],
            )
            .map(|kept| kept == 1)
            .map_err(failed("keep the record of the portable files"))
    }

    fn replacement(&self) -> StoreResult<Box<dyn WorkingStorage>> {
        let replacement = self
            .database
            .replacement()
            .map_err(|error| StoreError::internal(error.to_string()))?;
        Ok(Box::new(Self::new(replacement)))
    }

    fn adopt(&self, expected: Option<&[u8]>, log_end: u64, record: &[u8]) -> StoreResult<bool> {
        let path = self.database.replacement_path();
        let named = path.to_str().ok_or_else(|| {
            StoreError::internal(format!(
                "The replacement database {} is not at a UTF-8 path.",
                path.display()
            ))
        })?;
        let mut connection = self.database.connection();
        connection
            .execute("ATTACH DATABASE ?1 AS replacement", [named])
            .map_err(failed("attach the replacement database"))?;
        let adopted = (|| {
            let adopting = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let kept = adopting.execute(
                "UPDATE working_storage SET record = ?2 WHERE record IS ?1",
                params![expected, record],
            )?;
            let end: i64 = adopting.query_row(
                "SELECT COALESCE(MAX(sequence), 0) FROM main.change_log",
                [],
                |row| row.get(0),
            )?;
            // Dropping the transaction leaves the record as it was.
            if kept != 1 || end.cast_unsigned() != log_end {
                return Ok(false);
            }
            for table in [
                "envelope",
                "history_block",
                "change_log",
                "log_document",
                "log_record",
            ] {
                adopting.execute_batch(&format!(
                    "DELETE FROM main.{table};
                     INSERT INTO main.{table} SELECT * FROM replacement.{table};"
                ))?;
            }
            adopting.commit()?;
            Ok(true)
        })();
        connection
            .execute("DETACH DATABASE replacement", [])
            .map_err(failed("detach the replacement database"))?;
        let adopted = adopted.map_err(failed("adopt the replacement database"))?;
        if adopted {
            // A replacement that is not removed here is removed when the next one is built.
            let _ = crate::database::remove_database(&path);
        }
        Ok(adopted)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clerkenwell_fs_kernel::durability::WriteDurability;
    use clerkenwell_store::conformance::working::WorkingHarness;
    use clerkenwell_store::conformance::Harness;
    use std::sync::{Mutex, PoisonError};

    /// Builds each port over a database of its own in a scratch directory, and reads evidence
    /// through the port it built last. The ports are dropped before the directory, which Windows
    /// removes only once its databases are closed.
    struct SqliteHarness {
        built: Mutex<Vec<SqliteCollaborationStorage>>,
        scratch: tempfile::TempDir,
    }

    impl SqliteHarness {
        fn new() -> Self {
            Self {
                built: Mutex::new(Vec::new()),
                scratch: tempfile::tempdir().unwrap(),
            }
        }
    }

    impl Harness for SqliteHarness {
        fn storage(&self) -> Box<dyn CollaborationStoragePort> {
            let mut built = self.built.lock().unwrap_or_else(PoisonError::into_inner);
            let path = self.scratch.path().join(format!("{}.sqlite", built.len()));
            let storage = SqliteCollaborationStorage::new(
                Database::open(&path, WriteDurability::System).unwrap(),
            );
            built.push(storage.clone());
            Box::new(storage)
        }

        fn evidence(&self, place: &str) -> Option<Vec<u8>> {
            let built = self.built.lock().unwrap_or_else(PoisonError::into_inner);
            built.last().unwrap().evidence(place).unwrap()
        }
    }

    impl WorkingHarness for SqliteHarness {
        fn working(&self) -> Box<dyn WorkingStorage> {
            let mut built = self.built.lock().unwrap_or_else(PoisonError::into_inner);
            let path = self.scratch.path().join(format!("{}.sqlite", built.len()));
            let storage = SqliteCollaborationStorage::new(
                Database::open(&path, WriteDurability::System).unwrap(),
            );
            built.push(storage.clone());
            Box::new(storage)
        }
    }

    clerkenwell_store::working_storage_conformance!(harness = SqliteHarness::new());

    /// A database opened again reports the identity it was given and the record it kept. The
    /// first storage is dropped before the database is opened again.
    #[test]
    fn a_database_opened_again_keeps_its_identity_and_its_record() {
        let scratch = tempfile::tempdir().unwrap();
        let path = scratch.path().join("store.sqlite");
        let open = || {
            SqliteCollaborationStorage::new(Database::open(&path, WriteDurability::System).unwrap())
        };
        let first = open();
        let identity = first.identity().unwrap();
        assert!(first.compare_and_record(None, b"record").unwrap());
        drop(first);

        let again = open();
        assert_eq!(again.identity().unwrap(), identity);
        assert_eq!(again.record().unwrap(), Some(b"record".to_vec()));
    }

    clerkenwell_store::collaboration_storage_conformance!(harness = SqliteHarness::new());
    clerkenwell_store::collaboration_merge_conformance!(harness = SqliteHarness::new());
    clerkenwell_store::collaboration_soundness_conformance!(harness = SqliteHarness::new());

    /// A source names one document, whatever its entity and resource hold: each pair of an entity
    /// and a resource built from separators, escapes and plain text has a source of its own, and
    /// an envelope kept for one pair is read at that pair's source alone.
    #[test]
    fn a_source_names_one_document() {
        let harness = SqliteHarness::new();
        let storage = harness.storage();
        let parts = ["a", "a/b", "a%2Fb", "a%252Fb", "%", "/", ""];
        let mut sources = std::collections::BTreeMap::new();
        for entity in parts {
            for resource in parts {
                let document = CollaborationDocumentId::new(entity, resource);
                let bytes = format!("{entity:?} {resource:?}").into_bytes();
                storage
                    .compare_and_swap(&document, None, &bytes, &[])
                    .unwrap()
                    .unwrap();
                assert_eq!(sources.insert(storage.source(&document), bytes), None);
            }
        }
        for (source, bytes) in sources {
            assert_eq!(storage.read(&source).unwrap().unwrap().bytes, bytes);
        }
    }

    /// An envelope and the change log outlive the port that kept them: a second port over a
    /// database opened again at the same path reads the envelope at the version the first port
    /// gave and the entries the first port logged, and numbers its own entries on from them.
    #[test]
    fn an_envelope_and_the_change_log_outlive_the_port_that_kept_them() {
        let scratch = tempfile::tempdir().unwrap();
        let path = scratch.path().join("store.sqlite");
        let open = || {
            SqliteCollaborationStorage::new(Database::open(&path, WriteDurability::System).unwrap())
        };
        let document = CollaborationDocumentId::new("note", "a");
        let position = |generation| JournalPosition {
            incarnation: "first".into(),
            generation,
        };
        let first = open();
        let version = first
            .compare_and_swap(&document, None, b"kept", &[position(1)])
            .unwrap()
            .unwrap();
        let source = first.source(&document);
        let logged = first.change_log(0, usize::MAX).unwrap();
        assert_eq!(logged.len(), 1);
        drop(first);

        let second = open();
        let stored = second.read(&source).unwrap().unwrap();
        assert_eq!(
            (stored.version, stored.bytes),
            (version.clone(), b"kept".to_vec())
        );
        assert_eq!(second.change_log(0, usize::MAX).unwrap(), logged);

        second
            .compare_and_swap(&document, Some(&version), b"again", &[position(2)])
            .unwrap()
            .unwrap();
        let entries = second.change_log(1, usize::MAX).unwrap();
        assert_eq!(
            entries,
            [LoggedChange {
                sequence: 2,
                document,
                position: Some(position(2)),
            }]
        );
    }

    /// A generation is logged and read back whole across the range of a `u64`, which is wider
    /// than the integer a row holds.
    #[test]
    fn a_generation_is_logged_whole_whatever_its_size() {
        let harness = SqliteHarness::new();
        let storage = harness.storage();
        let document = CollaborationDocumentId::new("note", "a");
        let positions: Vec<JournalPosition> =
            [0, 1, i64::MAX as u64, i64::MAX as u64 + 1, u64::MAX]
                .into_iter()
                .map(|generation| JournalPosition {
                    incarnation: "first".into(),
                    generation,
                })
                .collect();
        storage
            .compare_and_swap(&document, None, b"kept", &positions)
            .unwrap()
            .unwrap();
        let logged: Vec<Option<JournalPosition>> = storage
            .change_log(0, usize::MAX)
            .unwrap()
            .into_iter()
            .map(|entry| entry.position)
            .collect();
        assert_eq!(logged, positions.into_iter().map(Some).collect::<Vec<_>>());
    }

    /// A place the port did not name holds no evidence.
    #[test]
    fn a_place_the_port_did_not_name_holds_no_evidence() {
        let harness = SqliteHarness::new();
        let storage = harness.storage();
        let place = storage
            .preserve(&CollaborationDocumentId::new("note", "a"), "label", b"kept")
            .unwrap();
        for other in [
            "",
            "evidence/",
            "evidence/x",
            "note/a",
            &format!("{place}0"),
        ] {
            assert_eq!(harness.evidence(other), None, "{other:?}");
        }
        assert_eq!(harness.evidence(&place), Some(b"kept".to_vec()));
    }
}
