//! The inspection of documents whose journal lacks a block, over storages an
//! adapter keeps: each rule as a test an adapter runs through
//! [`collaboration_storage_conformance!`](crate::collaboration_storage_conformance).

use std::num::NonZeroU32;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use clerkenwell_events::{ActorKind, Principal};
use clerkenwell_schema::{
    GeneratedCollaborationConflict, GeneratedCollaborationEntitySpec,
    GeneratedCollaborationFieldSpec, GeneratedCollaborationStorageKind,
    GeneratedCollaborationValueCodec,
};
use serde_json::{json, Value};

use super::Harness;
use crate::{
    CollaborationAuditQuery, CollaborationAuditRecord, CollaborationDocumentCreation,
    CollaborationDocumentEdit, CollaborationDocumentId, CollaborationService,
    CollaborationStoragePort, CommitPolicy, EnvelopeWrite, LoggedChange, PeerKey, ProposalPolicy,
    StoreResult, StoredEnvelope,
};

const fn field(
    path: &'static str,
    storage_kind: GeneratedCollaborationStorageKind,
    container: Option<&'static str>,
    key: Option<&'static str>,
    conflict: GeneratedCollaborationConflict,
) -> GeneratedCollaborationFieldSpec {
    GeneratedCollaborationFieldSpec {
        path,
        storage_kind,
        container,
        container_template: None,
        key,
        identity_path: None,
        identity_variable: None,
        order_container: None,
        item_container_template: None,
        metadata_container: None,
        metadata_container_template: None,
        metadata_key: None,
        codec: GeneratedCollaborationValueCodec::String,
        value_schema: None,
        rich_text: None,
        required: true,
        required_in_parent: true,
        conflict,
        writers: &[],
    }
}

/// A note whose body writers merge.
static NOTE_FIELDS: &[GeneratedCollaborationFieldSpec] = &[
    field(
        "note_id",
        GeneratedCollaborationStorageKind::Scalar,
        Some("note"),
        Some("note_id"),
        GeneratedCollaborationConflict::Immutable,
    ),
    field(
        "body",
        GeneratedCollaborationStorageKind::Text,
        Some("body"),
        None,
        GeneratedCollaborationConflict::Merge,
    ),
    field(
        "etag",
        GeneratedCollaborationStorageKind::DerivedRevision,
        None,
        None,
        GeneratedCollaborationConflict::Immutable,
    ),
];
static NOTE_PLAN: GeneratedCollaborationEntitySpec = GeneratedCollaborationEntitySpec {
    name: "Note",
    id_field: "note_id",
    schema_version: 1,
    authoring_projection: "notes.authoringState",
    authoring_document: None,
    authoring_store_params: &[],
    import_mutation: "note.importUpdate",
    root_container: "note",
    fields: NOTE_FIELDS,
};
static PLANS: &[GeneratedCollaborationEntitySpec] = &[NOTE_PLAN];

/// The commit policy the rules' stores commit under.
const POLICY: CommitPolicy = CommitPolicy {
    retained_operations: 8,
    attempts: match NonZeroU32::new(8) {
        Some(attempts) => attempts,
        None => panic!("attempts are non-zero"),
    },
    backoff: Duration::from_millis(2),
    proposals: ProposalPolicy::WhenHumanPresent,
};

/// A storage the harness built, which the rules' services and reads share.
type Port = Arc<dyn CollaborationStoragePort>;

/// A journal block of a document: its digest and its bytes.
type Block = (CollaborationDocumentId, [u8; 32], Vec<u8>);

/// The port `kept`, recording each journal block a write gives it, in the
/// order it was given.
#[derive(Debug)]
struct Recording {
    kept: Port,
    blocks: Mutex<Vec<Block>>,
}

impl Recording {
    fn record(&self, document: &CollaborationDocumentId, digest: [u8; 32], bytes: &[u8]) {
        self.blocks.lock().expect("the recorded blocks").push((
            document.clone(),
            digest,
            bytes.to_vec(),
        ));
    }

    /// The blocks recorded of `document`, oldest first.
    fn of(&self, document: &CollaborationDocumentId) -> Vec<([u8; 32], Vec<u8>)> {
        self.blocks
            .lock()
            .expect("the recorded blocks")
            .iter()
            .filter(|(of, _, _)| of == document)
            .map(|(_, digest, bytes)| (*digest, bytes.clone()))
            .collect()
    }
}

impl CollaborationStoragePort for Recording {
    fn source(&self, document: &CollaborationDocumentId) -> String {
        self.kept.source(document)
    }

    fn sources(&self, entity: &str) -> StoreResult<Vec<String>> {
        self.kept.sources(entity)
    }

    fn entities(&self) -> StoreResult<Vec<String>> {
        self.kept.entities()
    }

    fn read(&self, source: &str) -> StoreResult<Option<StoredEnvelope>> {
        self.kept.read(source)
    }

    fn stamp(&self, source: &str) -> StoreResult<Option<String>> {
        self.kept.stamp(source)
    }

    fn compare_and_write(
        &self,
        writes: &[EnvelopeWrite<'_>],
    ) -> StoreResult<Option<Vec<Option<String>>>> {
        let written = self.kept.compare_and_write(writes)?;
        if written.is_some() {
            for write in writes {
                for (digest, bytes) in write.history() {
                    self.record(write.document(), *digest, bytes);
                }
            }
        }
        Ok(written)
    }

    fn change_log(&self, after: u64, limit: usize) -> StoreResult<Vec<LoggedChange>> {
        self.kept.change_log(after, limit)
    }

    fn stage_history(
        &self,
        document: &CollaborationDocumentId,
        digest: [u8; 32],
        bytes: &[u8],
    ) -> StoreResult<()> {
        self.kept.stage_history(document, digest, bytes)?;
        self.record(document, digest, bytes);
        Ok(())
    }

    fn history_block(
        &self,
        document: &CollaborationDocumentId,
        digest: [u8; 32],
    ) -> StoreResult<Option<Vec<u8>>> {
        self.kept.history_block(document, digest)
    }

    fn preserve(
        &self,
        document: &CollaborationDocumentId,
        label: &str,
        bytes: &[u8],
    ) -> StoreResult<String> {
        self.kept.preserve(document, label, bytes)
    }

    fn append_audit(&self, record: &CollaborationAuditRecord) -> StoreResult<()> {
        self.kept.append_audit(record)
    }

    fn audit(&self, query: &CollaborationAuditQuery) -> StoreResult<Vec<CollaborationAuditRecord>> {
        self.kept.audit(query)
    }

    fn discard_audit_before(&self, unix_ms: u128) -> StoreResult<usize> {
        self.kept.discard_audit_before(unix_ms)
    }
}

fn port(harness: &dyn Harness) -> Port {
    Arc::from(harness.storage())
}

/// The store of notes `port` keeps.
fn service(port: &Port) -> CollaborationService {
    CollaborationService::within(
        port.clone(),
        PLANS,
        POLICY,
        PeerKey::new([7; 32]).expect("a key of 32 bytes"),
        crate::WallClock::new(|| std::time::UNIX_EPOCH),
        crate::Shared::default(),
        "desk".to_owned(),
    )
}

fn writer() -> Principal {
    Principal::new("writer", ActorKind::Human)
}

fn editor() -> Principal {
    Principal::new("editor", ActorKind::Human)
}

fn note(resource_id: &str) -> CollaborationDocumentId {
    CollaborationDocumentId::new("Note", resource_id)
}

/// Creates the note `resource_id`, as the writer.
fn write_note(service: &CollaborationService, resource_id: &str) {
    let creation = CollaborationDocumentCreation {
        document: note(resource_id),
        operation_id: "create".to_owned(),
        created: json!({ "note_id": resource_id, "body": "Seeded.", "etag": "" }),
        actor: writer(),
        intent: None,
    };
    let made: StoreResult<_> = service.create(&NOTE_PLAN, creation, |_| Ok(()));
    made.expect("a creation");
}

/// Sets the body of the note the store holds to `body`, as the editor.
fn set_body(service: &CollaborationService, resource_id: &str, operation_id: &str, body: &str) {
    let document = note(resource_id);
    let read = service
        .read_document(&NOTE_PLAN, &document)
        .expect("read")
        .expect("the note");
    let mut edited = read.document;
    edited["body"] = Value::from(body);
    let edit = CollaborationDocumentEdit {
        document,
        operation_id: operation_id.to_owned(),
        edited,
        etag: read.summary.etag,
        actor: editor(),
        intent: None,
    };
    let made: StoreResult<_> = service.edit(&NOTE_PLAN, edit, |_| Ok(()));
    made.expect("an edit");
}

/// A store holding the note `a`, which the writer created and the editor
/// then edited four times, the note `b`, created and left, and the note `c`,
/// edited and then deleted, with each journal block its writes gave the
/// storage.
fn origin(harness: &dyn Harness) -> Arc<Recording> {
    let origin = Arc::new(Recording {
        kept: port(harness),
        blocks: Mutex::default(),
    });
    let store = service(&(origin.clone() as Port));
    for resource_id in ["a", "b", "c"] {
        write_note(&store, resource_id);
    }
    for edit in 1..=4 {
        set_body(
            &store,
            "a",
            &format!("edit-{edit}"),
            &format!("Edit {edit}."),
        );
    }
    set_body(&store, "c", "edit", "Edited.");
    store.delete(&writer(), &note("c")).expect("a deletion");
    origin
}

/// Keeps in `copy` the envelope `origin` keeps of `document`, without the
/// journal blocks it names.
fn deliver_envelope_alone(copy: &Port, origin: &Recording, document: &CollaborationDocumentId) {
    let bytes = origin
        .read(&origin.source(document))
        .expect("a read")
        .expect("an envelope")
        .bytes;
    copy.compare_and_swap(document, None, &bytes, &[])
        .expect("a swap")
        .expect("a swap into an empty storage is kept");
}

/// A storage holding what `origin` holds of `document`, but for its earliest
/// journal block.
fn without_earliest_block(
    harness: &dyn Harness,
    origin: &Recording,
    document: &CollaborationDocumentId,
) -> Port {
    let lacking = port(harness);
    let blocks = origin.of(document);
    let (earliest, _) = blocks.first().expect("a journal block");
    for (digest, bytes) in &blocks {
        if digest != earliest {
            lacking
                .stage_history(document, *digest, bytes)
                .expect("a staged block");
        }
    }
    deliver_envelope_alone(&lacking, origin, document);
    lacking
}

/// A document that lacks a block of its journal is inspected as invalid, by
/// name and in a listing, and the documents beside it as valid.
pub fn an_inspection_reports_a_document_that_lacks_a_block_as_invalid(harness: &dyn Harness) {
    let origin = origin(harness);
    let lacking = without_earliest_block(harness, &origin, &note("a"));
    deliver_envelope_alone(&lacking, &origin, &note("b"));
    let store = service(&lacking);

    let (listed, _) = store.inspect(None, None, None).expect("an inspection");
    let valid: Vec<_> = listed
        .iter()
        .map(|inspection| (inspection.resource_id.as_str(), inspection.valid))
        .collect();
    assert_eq!(valid, [("a", false), ("b", true)]);
    for inspection in [&listed[0], &store.verify(&note("a"))] {
        assert_eq!(
            inspection.failure_code.as_deref(),
            Some("collaboration_history_missing")
        );
    }
    assert!(store.verify(&note("b")).valid);
}

/// A deleted document whose journal is whole is left out of a listing, and a
/// deleted document that lacks a block of its journal is inspected as
/// invalid, by name and in a listing.
pub fn an_inspection_reports_a_deleted_document_that_lacks_a_block_as_invalid(
    harness: &dyn Harness,
) {
    let origin = origin(harness);
    let listed = |storage: &Port| -> Vec<_> {
        let (listed, _) = service(storage)
            .inspect(None, None, None)
            .expect("an inspection");
        listed
            .into_iter()
            .map(|inspection| (inspection.resource_id, inspection.failure_code))
            .collect()
    };
    let missing = Some("collaboration_history_missing".to_owned());
    assert_eq!(
        listed(&(origin.clone() as Port)),
        [("a".to_owned(), None), ("b".to_owned(), None)]
    );

    let lacking = without_earliest_block(harness, &origin, &note("c"));
    assert_eq!(listed(&lacking), [("c".to_owned(), missing.clone())]);
    let verified = service(&lacking).verify(&note("c"));
    assert!(!verified.valid);
    assert_eq!(verified.failure_code, missing);
}
