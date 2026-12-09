//! Copyright (c) Scott A Dixon
//!
//! Collaboration storage kept as rows of a [`Database`].

use crate::database::Database;
use clerkenwell_events::Principal;
use clerkenwell_fs_kernel::hashing::sha256_hex;
use clerkenwell_store::{
    CollaborationAuditEvent, CollaborationAuditQuery, CollaborationAuditRecord,
    CollaborationDocumentId, CollaborationStoragePort, StoreError, StoreResult, StoredEnvelope,
};
use rusqlite::{params, OptionalExtension};

/// The start of each place [`CollaborationStoragePort::preserve`] names.
const EVIDENCE: &str = "evidence/";

/// Collaboration storage kept in a [`Database`]: envelopes, staged history blocks, preserved
/// envelopes and audit records are rows.
///
/// An envelope's version is the SHA-256 of its bytes, and its stamp is its version, read without
/// its bytes. A swap or a removal is one statement, which changes the envelope's row only while
/// the row holds the version the writer read. A source is the document's entity and resource
/// with a `/` between them, each `%` and `/` of the entity percent-encoded.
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

    fn read(&self, source: &str) -> StoreResult<Option<StoredEnvelope>> {
        let Some((entity, resource)) = named(source) else {
            return Ok(None);
        };
        self.database
            .connection()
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

    fn compare_and_swap(
        &self,
        document: &CollaborationDocumentId,
        expected: Option<&str>,
        bytes: &[u8],
    ) -> StoreResult<Option<String>> {
        let version = sha256_hex(bytes);
        let connection = self.database.connection();
        let kept = match expected {
            None => connection.execute(
                "INSERT INTO envelope (entity, resource, version, bytes) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT DO NOTHING",
                params![document.entity, document.resource_id, version, bytes],
            ),
            Some(expected) => connection.execute(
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
        }
        .map_err(failed(format_args!(
            "keep the envelope at {}",
            self.source(document)
        )))?;
        Ok((kept == 1).then_some(version))
    }

    fn compare_and_remove(
        &self,
        document: &CollaborationDocumentId,
        expected: &str,
    ) -> StoreResult<bool> {
        let removed = self
            .database
            .connection()
            .execute(
                "DELETE FROM envelope WHERE entity = ?1 AND resource = ?2 AND version = ?3",
                params![document.entity, document.resource_id, expected],
            )
            .map_err(failed(format_args!(
                "remove the envelope at {}",
                self.source(document)
            )))?;
        Ok(removed == 1)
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
        self.database
            .connection()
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
                self.source(document)
            )))?;
        Ok(())
    }

    fn history_block(
        &self,
        document: &CollaborationDocumentId,
        digest: [u8; 32],
    ) -> StoreResult<Vec<u8>> {
        self.database
            .connection()
            .query_row(
                "SELECT bytes FROM history_block
                 WHERE entity = ?1 AND resource = ?2 AND digest = ?3",
                params![document.entity, document.resource_id, digest.as_slice()],
                |row| row.get(0),
            )
            .optional()
            .map_err(failed(format_args!(
                "read a history block of {}",
                self.source(document)
            )))?
            .ok_or_else(|| StoreError::internal("Missing history block."))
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

#[cfg(test)]
mod tests {
    use super::*;
    use clerkenwell_fs_kernel::durability::WriteDurability;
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

    clerkenwell_store::collaboration_storage_conformance!(harness = SqliteHarness::new());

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
                    .compare_and_swap(&document, None, &bytes)
                    .unwrap()
                    .unwrap();
                assert_eq!(sources.insert(storage.source(&document), bytes), None);
            }
        }
        for (source, bytes) in sources {
            assert_eq!(storage.read(&source).unwrap().unwrap().bytes, bytes);
        }
    }

    /// An envelope outlives the port that kept it: a second port over a database opened again at
    /// the same path reads the envelope at the version the first port gave.
    #[test]
    fn an_envelope_outlives_the_port_that_kept_it() {
        let scratch = tempfile::tempdir().unwrap();
        let path = scratch.path().join("store.sqlite");
        let open = || {
            SqliteCollaborationStorage::new(Database::open(&path, WriteDurability::System).unwrap())
        };
        let document = CollaborationDocumentId::new("note", "a");
        let first = open();
        let version = first
            .compare_and_swap(&document, None, b"kept")
            .unwrap()
            .unwrap();
        let source = first.source(&document);
        drop(first);

        let stored = open().read(&source).unwrap().unwrap();
        assert_eq!((stored.version, stored.bytes), (version, b"kept".to_vec()));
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
