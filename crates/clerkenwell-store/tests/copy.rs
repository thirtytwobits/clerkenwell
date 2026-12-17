//! A store is copied into another storage, and the copy is kept by following
//! the store's change log: the copy holds the store's envelopes and the
//! journal blocks they name, and a service opened on the copy serves what
//! the store serves. A store is also copied under another name, and a service
//! of that name serves the copy.

mod support;

use std::collections::BTreeMap;
use std::num::NonZeroUsize;
use std::sync::{Arc, Mutex};

use clerkenwell_events::{
    ActorKind, ChangeCursor, ChangeEvent, ChangeSegment, Principal, StoreCursor,
};
use clerkenwell_store::testing::MemoryStorage;
use clerkenwell_store::{
    CollaborationAuditQuery, CollaborationAuditRecord, CollaborationDocumentEdit,
    CollaborationDocumentId, CollaborationService, CollaborationStoragePort, EnvelopeWrite,
    LoggedChange, ProposalDraft, ProposalStatus, StoreError, StoreErrorKind, StoreResult,
    StoredEnvelope,
};
use serde_json::json;
use support::{
    accept, create, edit, held, key, log, note, open, operator, rewrite, writer, NOTE_PLAN, PLANS,
    POLICY,
};

const ALL: NonZeroUsize = NonZeroUsize::MAX;

/// The notes the tests below write.
const NOTES: [&str; 5] = ["a", "b", "c", "d", "e"];

/// Every envelope `storage` keeps, by its source.
fn envelopes(storage: &MemoryStorage) -> BTreeMap<String, Vec<u8>> {
    storage
        .envelopes()
        .into_iter()
        .map(|(source, stored)| (source, stored.bytes))
        .collect()
}

/// The position of the last entry of `service`'s change log.
fn end(service: &CollaborationService) -> StoreCursor {
    log(service).last().expect("an entry").cursor.clone()
}

/// The changes `service`'s change log names for the note `resource_id`,
/// oldest first.
fn named(service: &CollaborationService, resource_id: &str) -> Vec<ChangeCursor> {
    log(service)
        .into_iter()
        .filter(|entry| entry.document == note(resource_id))
        .filter_map(|entry| entry.change)
        .collect()
}

/// Four notes, each created and then edited.
fn first_round(service: &CollaborationService) {
    for resource_id in ["a", "b", "c", "d"] {
        create(service, resource_id);
        edit(service, resource_id, "first", "First round.");
    }
}

/// A note changed, one created, one deleted and created again, one deleted,
/// and one whose unreadable envelope is reset, which removes its envelope
/// and its journal.
fn second_round(service: &CollaborationService, storage: &MemoryStorage) {
    edit(service, "a", "second", "Second round.");
    create(service, "e");
    service.delete(&operator(), &note("b")).expect("delete");
    create(service, "b");
    service.delete(&operator(), &note("c")).expect("delete");
    rewrite(storage, "d", |_| b"damaged".to_vec());
    service.reset(&operator(), &note("d")).expect("reset");
}

/// Requires `copy` to hold what `origin` holds: the same envelopes, byte for
/// byte, and for each note the accepted state, the journal and the
/// attribution a service reads, which a service on `copy` reads from the
/// journal blocks `copy` keeps. Every change `origin`'s log names is read
/// from `copy` as it is from `origin`.
fn assert_same(origin: &MemoryStorage, copy: &MemoryStorage, round: &str) {
    assert_eq!(envelopes(origin), envelopes(copy), "{round}");
    let (first, second) = (open(origin), open(copy));
    assert_eq!(
        first.summaries("Note").unwrap(),
        second.summaries("Note").unwrap(),
        "{round}"
    );
    for resource_id in NOTES {
        assert_eq!(
            held(&first, resource_id),
            held(&second, resource_id),
            "{round}: {resource_id}"
        );
    }
    for at in log(&first).iter().filter_map(|entry| entry.change.as_ref()) {
        assert_eq!(
            first.change(at).ok(),
            second.change(at).ok(),
            "{round}: {at:?}"
        );
    }
}

/// A copy made without a cursor, and then kept from the cursor each copy
/// reports, holds what the store holds at that cursor: every envelope, and
/// the journal each names.
///
/// The first copy is of four notes created and edited. The second follows
/// the log from the cursor the first reported, over a note changed, one
/// created, one deleted and created again, one deleted, and one whose
/// unreadable envelope was reset. A third, with nothing to follow, reports
/// the cursor it was given and writes nothing. Each copy must report the
/// position of the log's last entry, which is the state the test compares.
#[test]
fn a_copy_kept_by_following_the_log_holds_what_the_store_holds() {
    let (origin, copy) = (MemoryStorage::default(), MemoryStorage::default());
    let service = open(&origin);

    first_round(&service);
    let reached = service.copy_to(&copy, None).expect("a copy");
    assert_eq!(reached, end(&service));
    assert_same(&origin, &copy, "after the first round");

    second_round(&service, &origin);
    let reached = service.copy_to(&copy, Some(&reached)).expect("a copy");
    assert_eq!(reached, end(&service));
    assert_same(&origin, &copy, "after the second round");
    for (resource_id, kept) in [("a", true), ("b", true), ("c", false), ("d", false)] {
        assert_eq!(
            held(&open(&copy), resource_id).is_some(),
            kept,
            "{resource_id}"
        );
    }

    let writes = copy.writes();
    assert_eq!(service.copy_to(&copy, Some(&reached)).unwrap(), reached);
    assert_eq!(copy.writes(), writes);
}

/// A copy made by a service on a copy, into an empty third storage, holds
/// what the first store holds.
#[test]
fn a_copy_of_a_copy_holds_what_the_first_store_holds() {
    let storages = [(); 3].map(|()| MemoryStorage::default());
    let [origin, copy, third] = &storages;
    let service = open(origin);
    first_round(&service);
    let reached = service.copy_to(copy, None).expect("a copy");
    second_round(&service, origin);
    service.copy_to(copy, Some(&reached)).expect("a copy");

    open(copy).copy_to(third, None).expect("a copy of the copy");

    assert_same(origin, third, "the third storage");
}

/// The change log of a copy names, for each document the copy holds, every
/// change the document's journal holds, in the journal's order: a reader of
/// the copy's log is given each change the store's readers were given.
///
/// The second storage is kept by following the log over two rounds, and the
/// third is copied whole from the second. The store reset the note `d`, so
/// no copy holds its journal, and the test leaves `d` out.
#[test]
fn the_change_log_of_a_copy_names_every_change_the_copy_holds() {
    let storages = [(); 3].map(|()| MemoryStorage::default());
    let [origin, copy, third] = &storages;
    let service = open(origin);
    first_round(&service);
    let reached = service.copy_to(copy, None).expect("a copy");
    second_round(&service, origin);
    service.copy_to(copy, Some(&reached)).expect("a copy");
    open(copy).copy_to(third, None).expect("a copy of the copy");

    for resource_id in ["a", "b", "c", "e"] {
        let changes = named(&service, resource_id);
        assert!(!changes.is_empty(), "{resource_id}");
        assert_eq!(named(&open(copy), resource_id), changes, "{resource_id}");
        assert_eq!(named(&open(third), resource_id), changes, "{resource_id}");
    }
}

/// A copy made without a cursor removes from the target each document the
/// store does not hold.
#[test]
fn a_copy_without_a_cursor_removes_what_the_store_does_not_hold() {
    let (origin, copy) = (MemoryStorage::default(), MemoryStorage::default());
    let service = open(&origin);
    create(&service, "a");
    let elsewhere = open(&copy);
    create(&elsewhere, "a");
    create(&elsewhere, "z");

    service.copy_to(&copy, None).expect("a copy");

    assert_same(&origin, &copy, "the copy");
}

/// A copy reports an envelope of the store that does not name its document,
/// and the target keeps what it held for that document: a copy that follows
/// the log from a cursor, and a copy made without one.
///
/// The store holds two notes and the target a copy of both. The envelope of
/// one note is then replaced with bytes that are no envelope, which the
/// change log names.
#[test]
fn a_copy_reports_an_envelope_that_does_not_name_its_document() {
    let (origin, copy) = (MemoryStorage::default(), MemoryStorage::default());
    let service = open(&origin);
    create(&service, "a");
    create(&service, "b");
    let copied = service.copy_to(&copy, None).expect("a copy");
    let held = envelopes(&copy);

    rewrite(&origin, "a", |_| b"damaged".to_vec());

    for after in [Some(&copied), None] {
        let refusal = service
            .copy_to(&copy, after)
            .expect_err("a damaged envelope is reported");
        let code = refusal.data.as_ref().and_then(|data| data["code"].as_str());
        assert_eq!(code, Some("collaboration_state_corrupt"), "{refusal:?}");
        assert_eq!(envelopes(&copy), held, "a copy after {after:?}");
    }
}

/// A copy is kept only from a position in the store's own change log: the
/// cursor of another store is refused, and so is a cursor past the log's
/// last entry. A refused copy writes nothing to the target.
#[test]
fn a_copy_from_a_cursor_that_is_no_position_in_the_log_is_refused() {
    let (origin, copy) = (MemoryStorage::default(), MemoryStorage::default());
    let service = open(&origin);
    create(&service, "a");
    let last = end(&service);
    let elsewhere = StoreCursor {
        store: "another store".into(),
        ..last.clone()
    };
    let beyond = StoreCursor {
        sequence: last.sequence + 1,
        ..last
    };

    for cursor in [elsewhere, beyond] {
        assert!(service.copy_to(&copy, Some(&cursor)).is_err(), "{cursor:?}");
    }
    assert_eq!(copy.writes(), 0);
}

/// What a [`Stopping`] port runs, once, before its next write.
type BeforeNextWrite = Arc<Mutex<Option<Box<dyn FnOnce() + Send>>>>;

/// A port over a [`MemoryStorage`] that fails every write once it has made
/// as many as it was allowed: a write of envelopes or the staging of a
/// journal block. Before its next write it runs, once, what it was given to run.
#[derive(Clone, Default)]
struct Stopping {
    kept: MemoryStorage,
    allowed: Arc<Mutex<usize>>,
    before_next_write: BeforeNextWrite,
    /// Each document the port was asked to settle, in order.
    settled: Arc<Mutex<Vec<CollaborationDocumentId>>>,
}

impl std::fmt::Debug for Stopping {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Stopping")
            .field("kept", &self.kept)
            .field("allowed", &self.allowed)
            .finish_non_exhaustive()
    }
}

impl Stopping {
    /// A port that makes `allowed` writes and fails every write after them.
    fn after(allowed: usize) -> Self {
        let stopping = Self::default();
        stopping.allow(allowed);
        stopping
    }

    fn allow(&self, allowed: usize) {
        *self.allowed.lock().unwrap() = allowed;
    }

    fn write(&self) -> StoreResult<()> {
        if let Some(run) = self.before_next_write.lock().unwrap().take() {
            run();
        }
        let mut allowed = self.allowed.lock().unwrap();
        *allowed = allowed
            .checked_sub(1)
            .ok_or_else(|| StoreError::internal("The target stopped."))?;
        Ok(())
    }
}

impl CollaborationStoragePort for Stopping {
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
        // Fail at each block as well as at publication, even when the port
        // receives them in the same request.
        for _ in writes.iter().flat_map(EnvelopeWrite::history) {
            self.write()?;
        }
        self.write()?;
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
        self.write()?;
        self.kept.stage_history(document, digest, bytes)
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

    fn settle(&self, document: &CollaborationDocumentId) -> StoreResult<()> {
        self.settled.lock().unwrap().push(document.clone());
        self.kept.settle(document)
    }

    fn discard_audit_before(&self, unix_ms: u128) -> StoreResult<usize> {
        self.kept.discard_audit_before(unix_ms)
    }
}

/// A copy stopped at any write and run again from the cursor it was given
/// reaches what an unbroken copy reaches, and a target a copy stopped in
/// holds no envelope whose journal it lacks.
///
/// The target fails every write after the first `stops` of them, a write
/// being a swap, a removal or the staging of a journal block. For each
/// number of writes from none upwards, until a copy finishes within that
/// number, the test builds a store, copies it into a target that stops, and
/// requires of the target that a service reads the whole journal of every
/// note the target holds an envelope for. It then lets the target write and
/// runs the copy again. The test does this for a copy made without a cursor
/// and for a copy that follows the log from the cursor an earlier copy
/// reported.
#[test]
fn a_copy_stopped_at_any_write_and_run_again_reaches_what_an_unbroken_copy_reaches() {
    for following in [false, true] {
        for stops in 0.. {
            let origin = MemoryStorage::default();
            let service = open(&origin);
            let target = Stopping::after(usize::MAX);
            first_round(&service);
            let after = following.then(|| service.copy_to(&target, None).expect("a copy"));
            second_round(&service, &origin);

            target.allow(stops);
            let stopped = service.copy_to(&target, after.as_ref());
            let reading = open(&target.kept);
            for resource_id in NOTES {
                let document = note(resource_id);
                let source = target.kept.source(&document);
                if target.kept.read(&source).unwrap().is_some() {
                    reading
                        .history(&document, None, None, ALL)
                        .unwrap_or_else(|error| {
                            panic!("{resource_id} after {stops} writes: {error:?}")
                        });
                }
            }

            target.allow(usize::MAX);
            let reached = service
                .copy_to(&target, after.as_ref())
                .expect("the copy, run again");
            assert_eq!(reached, end(&service));
            assert_same(&origin, &target.kept, &format!("after {stops} writes"));
            if stopped.is_ok() {
                assert!(stops > 4, "a copy of the second round in {stops} writes");
                break;
            }
        }
    }
}

/// A copy over a target that already holds what the store holds writes no
/// envelope and settles each document the log names, a document both hold
/// and a document neither holds, whose envelope a reset removed, alike, so that what an earlier write left
/// in the target without making it durable is durable when the copy reports
/// its cursor. The second copy follows the log from its start.
#[test]
fn a_copy_settles_each_document_the_target_already_holds_as_the_store_does() {
    let origin = MemoryStorage::default();
    let service = open(&origin);
    first_round(&service);
    rewrite(&origin, "d", |_| b"damaged".to_vec());
    service.reset(&operator(), &note("d")).expect("reset");
    let target = Stopping::after(usize::MAX);
    let reached = service.copy_to(&target, None).expect("a copy");
    for (storage, what) in [(&origin, "the store"), (&target.kept, "the target")] {
        let source = storage.source(&note("d"));
        assert!(storage.read(&source).unwrap().is_none(), "{what}");
    }
    let (held, writes) = (envelopes(&target.kept), target.kept.writes());
    target.settled.lock().unwrap().clear();
    let start = StoreCursor {
        sequence: 0,
        ..reached.clone()
    };

    let again = service
        .copy_to(&target, Some(&start))
        .expect("the copy, run again");

    assert_eq!(again, reached);
    assert_eq!(envelopes(&target.kept), held);
    assert_eq!(target.kept.writes(), writes);
    let mut settled = target.settled.lock().unwrap().clone();
    settled.sort_by(|a, b| a.resource_id.cmp(&b.resource_id));
    assert_eq!(settled, ["a", "b", "c", "d"].map(note));
}

/// A change the store accepts while a copy runs is in the copy when the copy
/// reports a cursor: the copy follows the log until the log holds no entry
/// it has not copied.
///
/// The store takes the second round of changes just before the copy's first
/// write to the target. In a copy made without a cursor, that is while the copy
/// reads every document. In a copy that follows the log from a cursor, over
/// one edit, that is after the copy read the entries the log then held, so
/// the copy must read the log again.
#[test]
fn a_copy_holds_the_changes_made_while_it_ran() {
    for following in [false, true] {
        let origin = MemoryStorage::default();
        let service = open(&origin);
        first_round(&service);
        let target = Stopping::after(usize::MAX);
        let after = following.then(|| {
            let reached = service.copy_to(&target, None).expect("a copy");
            edit(&service, "a", "between", "Between the copies.");
            reached
        });
        let (writing, changed) = (service.clone(), origin.clone());
        *target.before_next_write.lock().unwrap() = Some(Box::new(move || {
            second_round(&writing, &changed);
        }));

        let reached = service.copy_to(&target, after.as_ref()).expect("a copy");

        assert!(target.before_next_write.lock().unwrap().is_none());
        assert_eq!(reached, end(&service), "following: {following}");
        assert_same(&origin, &target.kept, &format!("following: {following}"));
    }
}

fn agent() -> Principal {
    Principal::new("assistant", ActorKind::Agent)
}

/// An edit of the note `a` by `actor` that sets its body, from what
/// `service` holds.
fn body_edit(
    service: &CollaborationService,
    actor: &Principal,
    operation_id: &str,
    body: &str,
) -> CollaborationDocumentEdit {
    let read = service
        .read_document(&NOTE_PLAN, &note("a"))
        .unwrap()
        .expect("the note");
    let mut edited = read.document;
    edited["body"] = json!(body);
    CollaborationDocumentEdit {
        document: note("a"),
        operation_id: operation_id.to_owned(),
        edited,
        etag: read.summary.etag,
        actor: actor.clone(),
        intent: Some("revise the note".into()),
    }
}

/// A service opened on a copy, under the store's name, serves what the store
/// serves: the accepted document, its history with the principal of each
/// change, the change that last wrote a field, and the open proposals. The
/// service on the copy answers a retry of an operation the store accepted as
/// a duplicate, takes an edit, and replays the journal to a watch.
///
/// The copy is made after two principals have edited the note, and is then
/// brought up to a proposal by following the log, which names no change for
/// a proposal. The watch is opened after the journal's first change and read
/// only for the changes the journal holds after it, so the test waits for
/// nothing.
#[tokio::test(start_paused = true)]
async fn a_service_opened_on_a_copy_serves_what_the_store_serves() {
    let (origin, copy) = (MemoryStorage::default(), MemoryStorage::default());
    let service = open(&origin);
    let document = note("a");
    let body = [ChangeSegment::Field("body".into())];
    create(&service, "a");
    service
        .edit(
            &NOTE_PLAN,
            body_edit(&service, &writer(), "by the writer", "The writer's."),
            accept,
        )
        .expect("an edit");
    let retried = body_edit(&service, &operator(), "by the operator", "The operator's.");
    service
        .edit(&NOTE_PLAN, retried.clone(), accept)
        .expect("an edit");
    let reached = service.copy_to(&copy, None).expect("a copy");

    let read = service
        .read_document(&NOTE_PLAN, &document)
        .unwrap()
        .unwrap();
    let mut proposed = read.document.clone();
    proposed["body"] = json!("The agent's.");
    let draft = ProposalDraft {
        base_frontier_base64: read.accepted_frontier_base64,
        edited: proposed,
        intent: Some("suggest a body".into()),
    };
    let proposal = service
        .propose(&document, &agent(), draft, accept)
        .expect("a proposal");
    service.copy_to(&copy, Some(&reached)).expect("a copy");

    let copied = CollaborationService::new(
        copy.clone(),
        PLANS,
        POLICY,
        key(),
        clerkenwell_store::WallClock::new(|| std::time::UNIX_EPOCH),
        "notes",
    );
    assert_eq!(held(&copied, "a"), held(&service, "a"));
    let last = service.blame(&document, &body, None).unwrap();
    assert_eq!(
        last.as_ref().map(|change| &change.actorid),
        Some(&operator().id)
    );
    assert_eq!(copied.blame(&document, &body, None).unwrap(), last);
    assert_eq!(proposal.status, ProposalStatus::Open);
    assert_eq!(copied.proposals(&document).unwrap(), [proposal]);

    let again = copied
        .edit(&NOTE_PLAN, retried, accept)
        .expect("the retried edit");
    assert!(again.duplicate);
    assert_eq!(held(&copied, "a"), held(&service, "a"));

    let edited = copied
        .edit(
            &NOTE_PLAN,
            body_edit(&copied, &writer(), "on the copy", "Written on the copy."),
            accept,
        )
        .expect("an edit of the copy");
    assert!(!edited.duplicate);
    let after = held(&copied, "a").expect("the note");
    assert_eq!(after.read.document["body"], "Written on the copy.");
    let before = held(&service, "a").expect("the note").history;
    assert_eq!(after.history[..before.len()], before);
    assert_eq!(after.history.len(), before.len() + 1);

    let first = after.history[0].cursor().expect("a cursor");
    let mut watch = copied.watch(&document, Some(&first)).expect("a watch");
    for change in &after.history[1..] {
        assert_eq!(watch.next().await.unwrap().as_ref(), Some(change));
    }
}

/// The name the tests below copy a store under.
const ARCHIVE: &str = "archive";

/// A service over `storage` for the store named [`ARCHIVE`].
fn archive(storage: &MemoryStorage) -> CollaborationService {
    CollaborationService::new(
        storage.clone(),
        PLANS,
        POLICY,
        key(),
        clerkenwell_store::WallClock::new(|| std::time::UNIX_EPOCH),
        ARCHIVE,
    )
}

/// `event` as the store named [`ARCHIVE`] journals it.
fn archived(mut event: ChangeEvent) -> ChangeEvent {
    event.source = ARCHIVE.into();
    event
}

/// The journal `service` holds of the note `resource_id`'s incarnation.
fn journal(service: &CollaborationService, resource_id: &str) -> Vec<ChangeEvent> {
    let page = service.history(&note(resource_id), None, None, ALL);
    page.expect("a journal").records
}

/// A store copied under another name is served by a service of that name.
/// The service reads each document's accepted state, attribution and
/// proposals as the store reads them. It reads each change the store
/// journalled, at the same place in the document's history, as a change of
/// its own store: the change names the copy's name as its source and is
/// otherwise the change the store holds. Its change log names each of those
/// changes, in the store's order. The store keeps the envelopes it held.
///
/// The store holds a note edited twice with an open proposal, a note deleted
/// and created again, a deleted note and a note edited a dozen times, so the
/// copy carries a journal of two incarnations, a tombstone and a journal
/// whose blocks hold skip links, which a read of an early change follows.
/// The store reset the note `d`, which no copy holds. The service
/// on the copy then takes an edit: the edit's change follows the changes the
/// store journalled, and the service reads the journal after the cursor of
/// the first of them.
#[test]
fn a_store_copied_under_another_name_is_served_under_that_name() {
    let (origin, copy) = (MemoryStorage::default(), MemoryStorage::default());
    let service = open(&origin);
    first_round(&service);
    second_round(&service, &origin);
    for round in 0..12 {
        let body = format!("Edit {round}.");
        edit(&service, "e", &format!("edit {round}"), &body);
    }
    let document = note("a");
    let read = service
        .read_document(&NOTE_PLAN, &document)
        .unwrap()
        .unwrap();
    let mut proposed = read.document.clone();
    proposed["body"] = json!("The agent's.");
    let draft = ProposalDraft {
        base_frontier_base64: read.accepted_frontier_base64,
        edited: proposed,
        intent: Some("suggest a body".into()),
    };
    let proposal = service
        .propose(&document, &agent(), draft, accept)
        .expect("a proposal");
    let kept = envelopes(&origin);

    service.copy_as(&copy, ARCHIVE).expect("a copy");

    let copied = archive(&copy);
    assert_eq!(envelopes(&origin), kept);
    assert_eq!(
        copied.summaries("Note").unwrap(),
        service.summaries("Note").unwrap()
    );
    assert_eq!(copied.proposals(&document).unwrap(), [proposal]);
    for resource_id in ["a", "b", "c", "e"] {
        let (there, here) = (held(&service, resource_id), held(&copied, resource_id));
        assert_eq!(
            here.as_ref().map(|held| (&held.read, &held.attribution)),
            there.as_ref().map(|held| (&held.read, &held.attribution)),
            "{resource_id}"
        );
        let changes = named(&service, resource_id);
        assert!(!changes.is_empty(), "{resource_id}");
        let renamed: Vec<ChangeCursor> = changes
            .iter()
            .cloned()
            .map(|change| ChangeCursor {
                store: ARCHIVE.into(),
                ..change
            })
            .collect();
        assert_eq!(named(&copied, resource_id), renamed, "{resource_id}");
        for (at, as_copied) in changes.iter().zip(&renamed) {
            let change = service.change(at).expect("a change the store journalled");
            assert_eq!(
                copied.change(as_copied).ok(),
                Some(archived(change)),
                "{resource_id}: {at:?}"
            );
        }
    }
    assert!(held(&copied, "d").is_none());

    let journalled: Vec<ChangeEvent> = journal(&service, "a").into_iter().map(archived).collect();
    assert_eq!(journal(&copied, "a"), journalled);
    edit(&copied, "a", "on the copy", "Written on the copy.");
    let after = journal(&copied, "a");
    assert_eq!(after[..journalled.len()], journalled);
    assert_eq!(after.len(), journalled.len() + 1);
    assert_eq!(
        after.last().map(|change| change.source.as_str()),
        Some(ARCHIVE)
    );
    let first = journalled[0].cursor().expect("a cursor");
    let rest = copied
        .history(&document, Some(&first), None, ALL)
        .expect("the journal after its first change");
    assert_eq!(rest.records, after[1..]);
    assert_eq!(envelopes(&origin), kept);
}

/// A copy under another name refuses a document the target holds, as a
/// conflict, and the target keeps the envelopes it held.
///
/// The store and the target each hold a note `a` of their own making.
#[test]
fn a_copy_under_another_name_refuses_a_document_the_target_holds() {
    let (origin, copy) = (MemoryStorage::default(), MemoryStorage::default());
    let service = open(&origin);
    create(&service, "a");
    edit(&service, "a", "first", "First round.");
    create(&archive(&copy), "a");
    let held = envelopes(&copy);

    let refusal = service
        .copy_as(&copy, ARCHIVE)
        .expect_err("the target holds the note");

    assert_eq!(refusal.kind, StoreErrorKind::Conflict, "{refusal:?}");
    assert_eq!(envelopes(&copy), held);
}

/// A target that a copy under another name stopped in holds no envelope
/// whose journal it lacks.
///
/// The target fails every write after the first `stops` of them, a write
/// being a swap or the staging of a journal block. For each number of writes
/// from none upwards, until a copy finishes within that number, the test
/// builds a store, copies it into a target that stops, and requires of the
/// target that a service of the copy's name reads the whole journal of every
/// note the target holds an envelope for.
#[test]
fn a_copy_under_another_name_stopped_at_any_write_keeps_no_envelope_without_its_journal() {
    for stops in 0.. {
        let origin = MemoryStorage::default();
        let service = open(&origin);
        first_round(&service);
        second_round(&service, &origin);
        let target = Stopping::after(stops);

        let stopped = service.copy_as(&target, ARCHIVE);

        let reading = archive(&target.kept);
        for resource_id in NOTES {
            let document = note(resource_id);
            let source = target.kept.source(&document);
            if target.kept.read(&source).unwrap().is_some() {
                reading
                    .history(&document, None, None, ALL)
                    .unwrap_or_else(|error| {
                        panic!("{resource_id} after {stops} writes: {error:?}")
                    });
            }
        }
        if stopped.is_ok() {
            assert!(stops > 4, "a copy in {stops} writes");
            break;
        }
    }
}
