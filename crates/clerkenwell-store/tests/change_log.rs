//! A store keeps a change log: one entry for each change its documents'
//! journals take, in the order the store accepted them. A reader resumes the
//! log from a cursor and takes each change from the document's history.

mod support;

use std::num::NonZeroUsize;
use std::sync::{Arc, Mutex};

use clerkenwell_doc::CollaborationReplica;
use clerkenwell_events::{ChangeCursor, ChangeEvent, ChangeKind, StoreCursor};
use clerkenwell_schema::GeneratedCollaborationEntitySpec;
use clerkenwell_store::testing::MemoryStorage;
use clerkenwell_store::{
    CollaborationAttribution, CollaborationCandidate, CollaborationDocumentId,
    CollaborationDocumentRead, CollaborationService, CollaborationStoragePort, ProposalDraft,
    StoreChange, StoreError, StoreErrorKind, StoreResult,
};
use serde_json::{json, Value};
use support::{accept, client, key, operator, request, writer, NOTE_PLAN, PLANS, POLICY};

const ALL: NonZeroUsize = NonZeroUsize::MAX;

fn note(resource_id: &str) -> CollaborationDocumentId {
    CollaborationDocumentId::new("Note", resource_id)
}

/// A service over `storage`, as a process that opens the store builds it.
fn open(storage: &MemoryStorage) -> CollaborationService {
    CollaborationService::new(storage.clone(), PLANS, POLICY, key(), "notes")
}

/// Everything `service` announces from now on, oldest first.
fn hear(service: &CollaborationService, heard: &Arc<Mutex<Vec<ChangeEvent>>>) {
    let heard = heard.clone();
    service
        .changes()
        .listen(move |change| heard.lock().unwrap().push(change.clone()));
}

fn create(service: &CollaborationService, resource_id: &str) {
    service
        .bootstrap(
            &NOTE_PLAN,
            &note(resource_id),
            &json!({ "note_id": resource_id, "body": "Seeded.", "etag": "" }),
            accept,
        )
        .expect("bootstrap");
}

/// Imports an edit that sets the note's body, from what the store holds now.
fn edit(service: &CollaborationService, resource_id: &str, operation_id: &str, body: &str) {
    let document = note(resource_id);
    let state = service
        .authoring_state(&NOTE_PLAN, &document, None)
        .expect("authoring state");
    let (mut client, block) = client(service, &document, &writer(), &state);
    let mut edited = client.materialized_document("edit").expect("document");
    edited["body"] = Value::from(body);
    client.replace_document(&edited).expect("edit");
    let update = client
        .export_incremental_update_base64(&state.accepted_frontier_base64)
        .expect("update");
    service
        .import(
            &NOTE_PLAN,
            request(
                &document,
                &writer(),
                &block,
                operation_id,
                &state.accepted_frontier_base64,
                update,
            ),
            accept,
        )
        .expect("import");
}

/// Replaces the stored envelope of `resource_id` with what `rewrite` makes of
/// its bytes, as a writer outside the service would.
fn rewrite(storage: &MemoryStorage, resource_id: &str, rewrite: impl Fn(&[u8]) -> Vec<u8>) {
    let document = note(resource_id);
    let stored = storage.read(&storage.source(&document)).unwrap().unwrap();
    storage
        .compare_and_swap(
            &document,
            Some(&stored.version),
            &rewrite(&stored.bytes),
            &[],
        )
        .unwrap()
        .expect("a swap over the version just read is kept");
}

/// Removes the journal from the stored envelope of `resource_id`, leaving an
/// envelope as a store that kept no journal wrote it.
fn forget_history(storage: &MemoryStorage, resource_id: &str) {
    rewrite(storage, resource_id, |bytes| {
        let mut envelope: Value = serde_json::from_slice(bytes).unwrap();
        envelope.as_object_mut().unwrap().remove("history");
        serde_json::to_vec(&envelope).unwrap()
    });
}

fn log(service: &CollaborationService) -> Vec<StoreChange> {
    service.change_log(None, ALL).expect("the change log")
}

/// The change each of `entries` names, read from its document's history.
fn changes(service: &CollaborationService, entries: &[StoreChange]) -> Vec<ChangeEvent> {
    entries
        .iter()
        .map(|entry| {
            let at = entry.change.as_ref().expect("an entry that names a change");
            assert_eq!(
                (&at.entity, &at.resource_id),
                (&entry.document.entity, &entry.document.resource_id)
            );
            let change = service.change(at).expect("the change an entry names");
            assert_eq!(change.cursor().as_ref(), Some(at));
            change
        })
        .collect()
}

/// A reader that resumes from a cursor receives every commit, creation and
/// removal the store accepted after it, in the order the store accepted them,
/// and reads each from the history of the document the entry names.
///
/// The changes are made through two services over one storage, and each read
/// is made through a third built after them, as the service of a process
/// started later is. What the writing services announced is what the store
/// accepted: the test compares the changes the log names with it.
#[test]
fn a_reader_resuming_from_a_cursor_receives_every_change_after_it() {
    let storage = MemoryStorage::default();
    let heard = Arc::new(Mutex::new(Vec::new()));
    let first = open(&storage);
    hear(&first, &heard);
    create(&first, "a");
    edit(&first, "a", "a-1", "One.");
    create(&first, "b");
    edit(&first, "b", "b-1", "One.");
    edit(&first, "a", "a-2", "Two.");
    first.delete(&operator(), &note("b")).expect("delete");
    let before = heard.lock().unwrap().len();
    assert_eq!(changes(&open(&storage), &log(&open(&storage))), {
        heard.lock().unwrap().clone()
    });
    let cursor = log(&first).last().expect("an entry").cursor.clone();
    drop(first);

    let second = open(&storage);
    hear(&second, &heard);
    create(&second, "b");
    edit(&second, "b", "b-2", "Recreated.");
    create(&second, "c");
    second.delete(&operator(), &note("a")).expect("delete");
    edit(&second, "c", "c-1", "One.");
    drop(second);

    let reader = open(&storage);
    let resumed = reader.change_log(Some(&cursor), ALL).expect("the log");
    let heard = heard.lock().unwrap();
    assert_eq!(changes(&reader, &resumed), heard[before..]);
    for (entry, sequence) in resumed.iter().zip(cursor.sequence + 1..) {
        assert_eq!(entry.cursor.sequence, sequence);
        assert_eq!(entry.cursor.store, cursor.store);
    }
    // Each document's changes are in the order its journal took them.
    for resource_id in ["a", "b", "c"] {
        let sequences: Vec<u64> = changes(&reader, &log(&reader))
            .iter()
            .filter(|change| change.data.resource_id == resource_id)
            .map(|change| change.data.sequence)
            .collect();
        assert!(
            sequences.windows(2).all(|pair| pair[1] == pair[0] + 1),
            "{resource_id}: {sequences:?}"
        );
    }
}

/// The log is read a page at a time: each page resumed from the cursor of
/// the last entry of the page before it continues where that page ended, and
/// a read from the cursor of the log's last entry is empty.
#[test]
fn the_log_is_read_a_page_at_a_time() {
    let storage = MemoryStorage::default();
    let service = open(&storage);
    create(&service, "a");
    for turn in 0..6 {
        edit(
            &service,
            "a",
            &format!("a-{turn}"),
            &format!("Turn {turn}."),
        );
    }
    let whole = log(&service);

    let mut paged = Vec::new();
    let mut after = None;
    loop {
        let page = service
            .change_log(after.as_ref(), NonZeroUsize::new(3).unwrap())
            .expect("a page");
        assert!(page.len() <= 3);
        let Some(last) = page.last() else { break };
        after = Some(last.cursor.clone());
        paged.extend(page);
    }
    assert_eq!(paged, whole);
    assert_eq!(after, whole.last().map(|entry| entry.cursor.clone()));
}

/// Copies to `copy` what `origin` keeps for the document `entry` names: its
/// envelope, or the absence of one, and the journal blocks an envelope's
/// journal continues in.
fn apply(origin: &MemoryStorage, copy: &MemoryStorage, entry: &StoreChange) {
    let held = copy.history_blocks();
    for (digest, bytes) in origin.history_blocks() {
        if !held.contains_key(&digest) {
            copy.stage_history(&entry.document, digest, &bytes).unwrap();
        }
    }
    let kept = origin.read(&origin.source(&entry.document)).unwrap();
    let copied = copy.read(&copy.source(&entry.document)).unwrap();
    let version = copied.as_ref().map(|copied| copied.version.as_str());
    match kept {
        Some(kept) if copied.as_ref().map(|copied| &copied.bytes) != Some(&kept.bytes) => {
            copy.compare_and_swap(&entry.document, version, &kept.bytes, &[])
                .unwrap()
                .expect("a swap over the version just read is kept");
        }
        None if copied.is_some() => {
            assert!(copy
                .compare_and_remove(&entry.document, version.unwrap())
                .unwrap());
        }
        _ => {}
    }
}

/// What a store holds for one document: what it is and its accepted state,
/// who made its operations, and the journal of its incarnation.
#[derive(Debug, PartialEq)]
struct Held {
    read: CollaborationDocumentRead,
    attribution: Option<CollaborationAttribution>,
    history: Vec<ChangeEvent>,
    through: ChangeCursor,
}

/// What `service` holds for the note `resource_id`, or `None` when it holds
/// no such note.
fn held(service: &CollaborationService, resource_id: &str) -> Option<Held> {
    let document = note(resource_id);
    let read = service
        .read_document(&NOTE_PLAN, &document)
        .expect("a readable document")?;
    let history = service
        .history(&document, None, None, ALL)
        .expect("history");
    Some(Held {
        read,
        attribution: service.attribution(&document).expect("attribution"),
        history: history.records,
        through: history.through,
    })
}

/// A second store built by applying the first store's log holds what the
/// first holds: the same documents, each with its accepted state, its history
/// and the attribution of its operations, and every change the log names
/// that the first store still holds.
///
/// The second store applies the log twice: once from its start, and once
/// more, resumed from the cursor it reached, after the first store has
/// changed again. To apply an entry it copies what the first store keeps for
/// the document the entry names, so a change the log had no entry for after
/// the cursor would leave the two stores apart. The second round holds a
/// document changed, one created, one deleted and created again, one deleted,
/// and one whose unreadable envelope was reset. The reset removes that
/// document's journal, so neither store holds the changes its entries name.
#[test]
fn a_second_store_built_by_applying_the_log_holds_what_the_first_holds() {
    let origin = MemoryStorage::default();
    let copy = MemoryStorage::default();
    let service = open(&origin);
    let notes = ["a", "b", "c", "d", "e"];
    let assert_same = |round: &str| {
        let (first, second) = (open(&origin), open(&copy));
        assert_eq!(
            first.summaries("Note").unwrap(),
            second.summaries("Note").unwrap(),
            "{round}"
        );
        for resource_id in notes {
            assert_eq!(
                held(&first, resource_id),
                held(&second, resource_id),
                "{round}: {resource_id}"
            );
        }
        for at in log(&first).iter().filter_map(|entry| entry.change.as_ref()) {
            let change = first.change(at).ok();
            assert_eq!(
                change.is_some(),
                first.summary(&note("d")).unwrap().is_some() || at.resource_id != "d",
                "{round}: {at:?}"
            );
            assert_eq!(change, second.change(at).ok(), "{round}: {at:?}");
        }
    };

    for resource_id in ["a", "b", "c", "d"] {
        create(&service, resource_id);
        edit(&service, resource_id, "first", "First round.");
    }
    let applied = log(&service);
    for entry in &applied {
        apply(&origin, &copy, entry);
    }
    assert_same("after the first round");
    let cursor = applied.last().expect("an entry").cursor.clone();

    edit(&service, "a", "second", "Second round.");
    create(&service, "e");
    service.delete(&operator(), &note("b")).expect("delete");
    create(&service, "b");
    service.delete(&operator(), &note("c")).expect("delete");
    rewrite(&origin, "d", |_| b"damaged".to_vec());
    service.reset(&operator(), &note("d")).expect("reset");
    for entry in &open(&origin).change_log(Some(&cursor), ALL).unwrap() {
        apply(&origin, &copy, entry);
    }
    assert_same("after the second round");
    for (resource_id, kept) in [("a", true), ("b", true), ("c", false), ("d", false)] {
        assert_eq!(
            held(&open(&copy), resource_id).is_some(),
            kept,
            "{resource_id}"
        );
    }
}

/// A watch of the store delivers the entries after its cursor, then each
/// entry appended after it caught up: one made through the service the watch
/// was opened on, and one made through another service over the same
/// storage.
///
/// Each wait is for an entry the test has yet to append when it starts the
/// wait, so the test is given the entry or does not end.
#[tokio::test]
async fn a_watch_of_the_store_replays_the_log_and_then_follows_it() {
    let storage = MemoryStorage::default();
    let service = open(&storage);
    create(&service, "a");
    edit(&service, "a", "a-1", "One.");
    create(&service, "b");
    let logged = log(&service);

    let mut watch = service.watch_store(Some(&logged[0].cursor)).unwrap();
    assert_eq!(watch.cursor(), &logged[0].cursor);
    for entry in &logged[1..] {
        assert_eq!(&watch.next().await.unwrap(), entry);
        assert_eq!(watch.cursor(), &entry.cursor);
    }

    for (writing, operation_id) in [(service.clone(), "here"), (open(&storage), "elsewhere")] {
        let waiting = tokio::spawn(async move {
            let entry = watch.next().await;
            (watch, entry)
        });
        tokio::task::spawn_blocking(move || edit(&writing, "b", operation_id, operation_id))
            .await
            .unwrap();
        let (returned, entry) = waiting.await.unwrap();
        watch = returned;
        let entry = entry.unwrap();
        assert_eq!(entry.document, note("b"));
        assert_eq!(
            changes(&service, &[entry])[0].data.operation_id.as_deref(),
            Some(operation_id)
        );
    }

    let mut whole = service.watch_store(None).unwrap();
    for entry in log(&service) {
        assert_eq!(whole.next().await.unwrap(), entry);
    }
}

fn refused<T: std::fmt::Debug>(result: StoreResult<T>) -> StoreError {
    result.expect_err("a refusal")
}

/// A validator that refuses every document.
fn refuse(_: &CollaborationCandidate<'_>) -> StoreResult<()> {
    Err(StoreError::invalid_request("Refused."))
}

/// A cursor is read only against the log it is a position in: the cursor of
/// another store is refused, and so is a cursor past the log's last entry,
/// which no reader of this log was given.
#[test]
fn a_cursor_that_is_no_position_in_the_log_is_refused() {
    let storage = MemoryStorage::default();
    let service = open(&storage);
    create(&service, "a");
    let last = log(&service).last().expect("an entry").cursor.clone();
    assert!(service.change_log(Some(&last), ALL).unwrap().is_empty());

    let elsewhere = StoreCursor {
        store: "another store".into(),
        ..last.clone()
    };
    let beyond = StoreCursor {
        sequence: last.sequence + 1,
        ..last
    };
    for cursor in [&elsewhere, &beyond] {
        let read = refused(service.change_log(Some(cursor), ALL));
        let watched = refused(service.watch_store(Some(cursor)).map(|_| ()));
        assert_eq!(read.kind, watched.kind);
        assert_eq!(read.data, watched.data);
    }
    assert_eq!(
        refused(service.change_log(Some(&elsewhere), ALL)).kind,
        StoreErrorKind::InvalidRequest
    );
    assert_eq!(
        refused(service.change_log(Some(&beyond), ALL)).data,
        Some(json!({ "code": "change_log_unavailable" }))
    );
}

/// What leaves every document's accepted state as it was logs nothing: a
/// creation of a document that exists, a deletion of a document the store
/// does not hold, a proposal its validator refuses, and a proposal that is
/// opened and withdrawn.
#[test]
fn what_does_not_change_an_accepted_state_logs_nothing() {
    let storage = MemoryStorage::default();
    let service = open(&storage);
    create(&service, "a");
    edit(&service, "a", "a-1", "One.");
    let logged = log(&service);

    create(&service, "a");
    service
        .delete(&operator(), &note("absent"))
        .expect("delete nothing");
    let read = service
        .read_document(&NOTE_PLAN, &note("a"))
        .unwrap()
        .unwrap();
    let mut edited = read.document;
    edited["body"] = json!("Proposed.");
    let draft = ProposalDraft {
        base_frontier_base64: read.accepted_frontier_base64,
        edited,
        intent: None,
    };
    assert!(service
        .propose(&note("a"), &writer(), draft.clone(), refuse)
        .is_err());
    let proposed = service
        .propose(&note("a"), &writer(), draft, accept)
        .expect("propose");
    service
        .withdraw_proposal(&note("a"), &proposed.id, &writer())
        .expect("withdraw");

    assert_eq!(log(&service), logged);
}

/// A document whose envelope holds no journal enters the log when its
/// journal starts: with one entry, of the baseline, when the journal is
/// initialised, and with the baseline's entry before the commit's when a
/// commit starts the journal.
#[test]
fn a_journal_that_starts_logs_its_baseline() {
    let storage = MemoryStorage::default();
    let service = open(&storage);
    for resource_id in ["a", "b"] {
        create(&service, resource_id);
        forget_history(&storage, resource_id);
    }
    let before = log(&service).len();

    service.initialise_history(&note("a")).unwrap();
    service.initialise_history(&note("a")).unwrap();
    edit(&service, "b", "b-1", "One.");

    let logged = log(&service);
    let kinds: Vec<(String, ChangeKind)> = changes(&service, &logged[before..])
        .into_iter()
        .map(|change| (change.data.resource_id.clone(), change.kind))
        .collect();
    assert_eq!(
        kinds,
        [
            ("a".to_owned(), ChangeKind::Baseline),
            ("b".to_owned(), ChangeKind::Baseline),
            ("b".to_owned(), ChangeKind::Committed),
        ]
    );
}

/// A reset of an envelope the store cannot read removes it without a journal
/// to record the removal in: the log takes one entry, which names the
/// document and no change.
#[test]
fn a_reset_of_an_unreadable_envelope_logs_an_entry_that_names_no_change() {
    let storage = MemoryStorage::default();
    let service = open(&storage);
    create(&service, "a");
    let before = log(&service);
    rewrite(&storage, "a", |_| b"damaged".to_vec());

    service.reset(&operator(), &note("a")).unwrap();
    service.reset(&operator(), &note("a")).unwrap();

    let logged = log(&service);
    assert_eq!(logged[..before.len()], before);
    let [removal] = &logged[before.len()..] else {
        panic!("one entry, not {:?}", &logged[before.len()..]);
    };
    assert_eq!(removal.document, note("a"));
    assert_eq!(removal.change, None);
}

/// A migration logs the change that closes the document's incarnation and
/// then the change that opens the next one.
#[test]
fn a_migration_logs_the_end_of_one_incarnation_and_the_start_of_the_next() {
    let storage = MemoryStorage::default();
    let service = open(&storage);
    create(&service, "a");
    let before = log(&service).len();
    let migrated_plan: &'static GeneratedCollaborationEntitySpec =
        Box::leak(Box::new(GeneratedCollaborationEntitySpec {
            schema_version: NOTE_PLAN.schema_version + 1,
            ..NOTE_PLAN
        }));
    let rewritten = CollaborationReplica::from_document(
        migrated_plan,
        &json!({ "note_id": "a", "body": "Migrated.", "etag": "" }),
        service.allocate_peers(&operator(), &note("a")).base,
    )
    .expect("rewritten history");

    let migrated = service
        .migrate(
            migrated_plan,
            &note("a"),
            NOTE_PLAN.schema_version,
            &rewritten.export_update_base64().expect("update"),
            accept,
        )
        .expect("migrate");

    let logged = log(&service);
    let [closed, opened] = changes(&service, &logged[before..])
        .try_into()
        .expect("two entries");
    assert_eq!(closed.kind, ChangeKind::Deleted);
    assert_ne!(closed.data.incarnation, migrated.version.incarnation);
    assert_eq!(opened.kind, ChangeKind::Committed);
    assert_eq!(opened.data.incarnation, migrated.version.incarnation);
    assert_eq!(opened.data.sequence, closed.data.sequence + 1);
}

/// A repair logs the commit it leaves the document at.
#[test]
fn a_repair_logs_the_commit_it_makes() {
    let storage = MemoryStorage::default();
    let service = open(&storage);
    create(&service, "a");
    edit(&service, "a", "a-1", "One.");
    let before = log(&service).len();

    service
        .repair(&operator(), &note("a"), "a test repair")
        .expect("repair");

    let repaired = service.summary(&note("a")).unwrap().expect("the note");
    let logged = log(&service);
    let [change] = changes(&service, &logged[before..])
        .try_into()
        .expect("one entry");
    assert_eq!(change.kind, ChangeKind::Committed);
    assert_eq!(change.generation, Some(repaired.generation));
    assert_eq!(change.actorid, operator().id);
}

/// A change is read at its cursor from every incarnation the document's
/// journal holds. A cursor of another store is refused, and a cursor outside
/// its incarnation's generations is refused with the earliest cursor the
/// incarnation holds.
#[test]
fn a_change_is_read_at_its_cursor() {
    let storage = MemoryStorage::default();
    let service = open(&storage);
    let heard = Arc::new(Mutex::new(Vec::new()));
    hear(&service, &heard);
    create(&service, "a");
    edit(&service, "a", "a-1", "One.");
    service.delete(&operator(), &note("a")).expect("delete");
    create(&service, "a");
    edit(&service, "a", "a-2", "Two.");

    let heard = heard.lock().unwrap();
    for announced in heard.iter() {
        let at = announced.cursor().expect("a journalled change");
        assert_eq!(&service.change(&at).unwrap(), announced);
    }

    let first = heard[0].cursor().unwrap();
    let mut elsewhere = first.clone();
    elsewhere.store = "another store".into();
    assert_eq!(
        refused(service.change(&elsewhere)).kind,
        StoreErrorKind::InvalidRequest
    );
    let mut beyond = heard.last().unwrap().cursor().unwrap();
    let earliest = heard[3].cursor().unwrap();
    assert_eq!(earliest.incarnation, beyond.incarnation);
    beyond.generation += 1;
    assert_eq!(
        refused(service.change(&beyond)).data,
        Some(json!({ "code": "history_unavailable", "earliest": earliest }))
    );
}
