//! The check that a storage holds each of its documents whole, over storages
//! an adapter keeps: each rule as a test an adapter runs through
//! [`collaboration_soundness_conformance!`](crate::collaboration_soundness_conformance).
//!
//! A port refuses a block whose bytes are not its digest's, so no port holds
//! other bytes for a block. The rules read such a block, and a block a port
//! fails to read, through a port that answers for one block and passes every
//! other call to the adapter's.

use std::sync::Arc;

use super::merge::{
    deliver_envelope_alone, editor, history, kept, note, port, service, set, write_note, writer,
    Port,
};
use super::Harness;
use crate::history::Journals;
use crate::{
    CollaborationAuditQuery, CollaborationAuditRecord, CollaborationDocumentId,
    CollaborationStoragePort, DocumentFault, EnvelopeWrite, HistoryBlock, JournalBlock,
    LoggedChange, StoreError, StoreResult, StoredEnvelope, UnsoundDocument,
};

/// What a [`Tampered`] port answers a read of its block with.
#[derive(Debug, Clone, Copy)]
enum Answer {
    /// Bytes that are not the block's.
    Others,
    /// A failure to read.
    Failure,
}

/// The port `kept`, but for the read of the block `block`.
#[derive(Debug)]
struct Tampered {
    kept: Port,
    block: [u8; 32],
    answer: Answer,
}

impl CollaborationStoragePort for Tampered {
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
        self.kept.compare_and_write(writes)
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
        self.kept.stage_history(document, digest, bytes)
    }

    fn history_block(
        &self,
        document: &CollaborationDocumentId,
        digest: [u8; 32],
    ) -> StoreResult<Option<Vec<u8>>> {
        if digest != self.block {
            return self.kept.history_block(document, digest);
        }
        match self.answer {
            Answer::Others => Ok(Some(b"other bytes".to_vec())),
            Answer::Failure => Err(StoreError::internal("The block is not read.")),
        }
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

    fn settle(&self, document: &CollaborationDocumentId) -> StoreResult<()> {
        self.kept.settle(document)
    }

    fn discard_audit_before(&self, unix_ms: u128) -> StoreResult<usize> {
        self.kept.discard_audit_before(unix_ms)
    }
}

/// The port `kept`, answering a read of `block` with `answer`.
fn tampered(kept: &Port, block: &HistoryBlock, answer: Answer) -> Port {
    Arc::new(Tampered {
        kept: kept.clone(),
        block: block.0,
        answer,
    })
}

/// Each document `storage` holds that is not whole.
fn unsound(storage: &Port) -> Vec<UnsoundDocument> {
    service(storage).verify_storage().expect("a check")
}

fn digest(storage: &Port) -> String {
    service(storage).digest_of_storage().expect("a digest")
}

/// The blocks the journal of `document` names in `storage`, oldest first: the
/// block at index `i` is at sequence `i + 1`.
fn blocks(storage: &Port, document: &CollaborationDocumentId) -> Vec<HistoryBlock> {
    let bytes = kept(storage, document).expect("an envelope or a tombstone");
    let (_, head) = crate::history::identify(&bytes).expect("stored bytes that name a document");
    let journals = Journals {
        pending: &[],
        storage: storage.as_ref(),
        source: "desk",
    };
    journals
        .journal_since(document, &head.expect("a journal"), None)
        .expect("a journal")
        .blocks
}

/// How a link names `block`, which is at `sequence`.
fn named(block: &HistoryBlock, sequence: u64) -> JournalBlock {
    JournalBlock {
        digest: block.0.iter().map(|byte| format!("{byte:02x}")).collect(),
        sequence,
    }
}

/// `fault` reported of `resource_id`'s note, and of no other document.
fn of_note(resource_id: &str, fault: DocumentFault) -> Vec<UnsoundDocument> {
    vec![UnsoundDocument {
        entity: "Note".to_owned(),
        resource_id: resource_id.to_owned(),
        fault,
    }]
}

/// A store holding the note `a`, which the writer created and the editor
/// then edited four times, the note `b`, created and left, and the note `c`,
/// edited and then deleted.
fn origin(harness: &dyn Harness) -> Port {
    let origin = port(harness);
    let store = service(&origin);
    for resource_id in ["a", "b", "c"] {
        write_note(&store, resource_id, "Seeded.");
    }
    for edit in 1..=4 {
        let body = format!("Edit {edit}.");
        set(
            &store,
            &note("a"),
            &editor(),
            &format!("edit-{edit}"),
            ("body", &body),
        );
    }
    set(&store, &note("c"), &editor(), "edit", ("body", "Edited."));
    store.delete(&writer(), &note("c")).expect("a deletion");
    origin
}

/// A copy of `origin` in a storage of its own.
fn copy_of(harness: &dyn Harness, origin: &Port) -> Port {
    let copy = port(harness);
    service(origin)
        .copy_to(copy.as_ref(), None)
        .expect("a copy");
    copy
}

/// A storage holding what `origin` holds of `document`, without the journal
/// block `withheld`.
fn without(
    harness: &dyn Harness,
    origin: &Port,
    document: &CollaborationDocumentId,
    withheld: &HistoryBlock,
) -> Port {
    let lacking = port(harness);
    for (digest, bytes) in blocks(origin, document) {
        if digest != withheld.0 {
            lacking
                .stage_history(document, digest, &bytes)
                .expect("a staged block");
        }
    }
    deliver_envelope_alone(&lacking, origin, document);
    lacking
}

/// A copy of a store is whole, with documents that were edited, left as
/// created and deleted. A store made from the copy alone holds each
/// document's changes and the principal of each.
pub fn a_copy_is_whole_and_a_store_made_from_it_holds_every_change(harness: &dyn Harness) {
    let origin = origin(harness);
    let copy = copy_of(harness, &origin);
    assert_eq!(unsound(&origin), []);
    assert_eq!(unsound(&copy), []);

    let changes = ["a", "b", "c"].map(|resource_id| history(&service(&origin), &note(resource_id)));
    drop(origin);
    let made = copy_of(harness, &copy);
    assert_eq!(unsound(&made), []);
    assert_eq!(
        ["a", "b", "c"].map(|resource_id| history(&service(&made), &note(resource_id))),
        changes
    );
}

/// A storage that lacks an earlier block a journal names is not whole, is
/// whole once it holds the block, and is not whole when it holds other bytes
/// for the block or fails to read it. The envelope and the digest of the
/// storage are the same throughout.
pub fn a_block_withheld_restored_and_replaced_fails_passes_and_fails(harness: &dyn Harness) {
    let origin = origin(harness);
    let document = note("a");
    let earlier = blocks(&origin, &document);
    let (block, sequence) = (&earlier[1], 2);
    let lacking = without(harness, &origin, &document, block);
    let digest_of = digest(&lacking);
    let envelope = kept(&lacking, &document);

    assert_eq!(
        unsound(&lacking),
        of_note("a", DocumentFault::BlockMissing(named(block, sequence)))
    );

    lacking
        .stage_history(&document, block.0, &block.1)
        .expect("a staged block");
    assert_eq!(unsound(&lacking), []);

    for (answer, fault) in [
        (
            Answer::Others,
            DocumentFault::BlockCorrupt(named(block, sequence)),
        ),
        (
            Answer::Failure,
            DocumentFault::BlockUnreadable(named(block, sequence)),
        ),
    ] {
        let tampered = tampered(&lacking, block, answer);
        assert_eq!(unsound(&tampered), of_note("a", fault));
        assert_eq!(digest(&tampered), digest_of);
    }
    assert_eq!(digest(&lacking), digest_of);
    assert_eq!(kept(&lacking, &document), envelope);
}

/// The journal a deleted document keeps is checked as a live document's is.
pub fn a_deleted_document_that_lacks_a_block_of_its_journal_is_not_whole(harness: &dyn Harness) {
    let origin = origin(harness);
    let document = note("c");
    let earlier = blocks(&origin, &document);
    let lacking = without(harness, &origin, &document, &earlier[0]);

    assert_eq!(
        unsound(&lacking),
        of_note("c", DocumentFault::BlockMissing(named(&earlier[0], 1)))
    );
    lacking
        .stage_history(&document, earlier[0].0, &earlier[0].1)
        .expect("a staged block");
    assert_eq!(unsound(&lacking), []);
}

/// A block no journal names leaves a storage whole.
pub fn a_block_no_journal_names_leaves_a_storage_whole(harness: &dyn Harness) {
    let origin = origin(harness);
    let stray = super::digest(b"stray");
    origin
        .stage_history(&note("a"), stray, b"stray")
        .expect("a staged block");
    assert_eq!(unsound(&origin), []);
}

/// Stored bytes the store does not read as their document's envelope are
/// reported, and the documents beside them are not.
pub fn bytes_that_are_no_envelope_of_their_document_are_reported(harness: &dyn Harness) {
    let origin = origin(harness);
    let other = kept(&origin, &note("a")).expect("an envelope");
    for bytes in [&b"no envelope"[..], &other] {
        let storage = copy_of(harness, &origin);
        let version = storage
            .read(&storage.source(&note("b")))
            .expect("a read")
            .map(|kept| kept.version);
        storage
            .compare_and_swap(&note("b"), version.as_deref(), bytes, &[])
            .expect("a swap")
            .expect("a swap over the version just read is kept");

        let faults: Vec<_> = unsound(&storage)
            .into_iter()
            .map(|unsound| (unsound.entity, unsound.fault))
            .collect();
        assert_eq!(
            faults,
            [("Note".to_owned(), DocumentFault::EnvelopeCorrupt)]
        );
    }
}

/// A document that lacks a block of its journal is inspected as invalid, by
/// name and in a listing, and the documents beside it as valid.
pub fn an_inspection_reports_a_document_that_lacks_a_block_as_invalid(harness: &dyn Harness) {
    let origin = origin(harness);
    let earlier = blocks(&origin, &note("a"));
    let lacking = without(harness, &origin, &note("a"), &earlier[0]);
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
        listed(&origin),
        [("a".to_owned(), None), ("b".to_owned(), None)]
    );

    let earlier = blocks(&origin, &note("c"));
    let lacking = without(harness, &origin, &note("c"), &earlier[0]);
    assert_eq!(listed(&lacking), [("c".to_owned(), missing.clone())]);
    let verified = service(&lacking).verify(&note("c"));
    assert!(!verified.valid);
    assert_eq!(verified.failure_code, missing);
}

/// A skip link that names another block than the one at its sequence is
/// reported by the digest it names, while other links to that sequence name
/// the block there. The journal is long enough for several links to one
/// sequence, and the head's link is the one that names another block.
pub fn a_skip_link_that_names_another_block_is_reported_by_the_digest_it_names(
    harness: &dyn Harness,
) {
    let storage = port(harness);
    let store = service(&storage);
    let document = note("a");
    write_note(&store, "a", "Seeded.");
    for edit in 1..=11 {
        let body = format!("Edit {edit}.");
        set(
            &store,
            &document,
            &editor(),
            &format!("edit-{edit}"),
            ("body", &body),
        );
    }
    assert_eq!(unsound(&storage), []);

    let other = super::digest(b"another block");
    let stored = storage
        .read(&storage.source(&document))
        .expect("a read")
        .expect("an envelope");
    let mut envelope: serde_json::Value =
        serde_json::from_slice(&stored.bytes).expect("an envelope of JSON");
    let skip = envelope
        .pointer_mut("/history/skip")
        .expect("a head of twelve events holds a skip link");
    *skip = serde_json::json!(other);
    let damaged = serde_json::to_vec(&envelope).expect("an envelope");
    storage
        .compare_and_swap(&document, Some(&stored.version), &damaged, &[])
        .expect("a swap")
        .expect("a swap over the version just read is kept");

    // Clearing the lowest set bit of twelve gives eight.
    let named = named(&(other, Vec::new()), 8);
    assert_eq!(
        unsound(&storage),
        of_note("a", DocumentFault::BlockCorrupt(named))
    );
}

/// The check writes nothing: the digest of a storage, its change log and the
/// blocks of its journals are the same after the check as before it, over a
/// storage of whole documents and over one that lacks a block.
pub fn a_check_changes_nothing_the_storage_holds(harness: &dyn Harness) {
    let origin = origin(harness);
    let earlier = blocks(&origin, &note("a"));
    let lacking = without(harness, &origin, &note("a"), &earlier[0]);
    for storage in [&origin, &lacking] {
        let held = |storage: &Port| {
            (
                digest(storage),
                storage.change_log(0, usize::MAX).expect("a change log"),
                storage
                    .history_block(&note("a"), earlier[0].0)
                    .expect("a read"),
                storage
                    .history_block(&note("a"), earlier[1].0)
                    .expect("a read"),
            )
        };
        let before = held(storage);
        unsound(storage);
        assert_eq!(held(storage), before);
    }
}
