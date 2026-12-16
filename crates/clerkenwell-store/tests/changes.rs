//! A service announces each change to a document's accepted state.

mod support;

use std::sync::{Arc, Mutex};

use clerkenwell_events::{ActorKind, ChangeEvent, ChangeKind, Principal};
use clerkenwell_store::testing::MemoryStorage;
use clerkenwell_store::{
    CollaborationDocumentId, CollaborationImportRequest, CollaborationService, StoreError,
    StoreResult,
};
use serde_json::{json, Value};
use support::{accept, client, key, operator, request, writer, NOTE_PLAN, PLANS, POLICY};

fn note(resource_id: &str) -> CollaborationDocumentId {
    CollaborationDocumentId::new("Note", resource_id)
}

fn seed() -> Value {
    json!({ "note_id": "note-1", "body": "Seeded.", "etag": "" })
}

/// A service over a fresh store, and everything it announces.
fn heard_service() -> (CollaborationService, Arc<Mutex<Vec<ChangeEvent>>>) {
    heard_service_at(std::time::UNIX_EPOCH)
}

/// A service over a fresh store whose clock reads `moment`, and everything it
/// announces.
fn heard_service_at(
    moment: std::time::SystemTime,
) -> (CollaborationService, Arc<Mutex<Vec<ChangeEvent>>>) {
    let service = CollaborationService::new(
        MemoryStorage::default(),
        PLANS,
        POLICY,
        key(),
        clerkenwell_store::WallClock::new(move || moment),
        "notes",
    );
    let heard = Arc::new(Mutex::new(Vec::new()));
    let log = heard.clone();
    service
        .changes()
        .listen(move |change| log.lock().unwrap().extend_from_slice(change));
    (service, heard)
}

fn bootstrap(service: &CollaborationService) {
    service
        .bootstrap(&NOTE_PLAN, &note("note-1"), &seed(), accept)
        .expect("bootstrap");
}

/// An import of an edit `actor` makes setting the note's body, from what the
/// store holds now.
fn edit_request(
    service: &CollaborationService,
    actor: &Principal,
    operation_id: &str,
    body: &str,
) -> CollaborationImportRequest {
    let state = service
        .authoring_state(&NOTE_PLAN, &note("note-1"), None)
        .expect("authoring state");
    let (mut client, block) = client(service, &note("note-1"), actor, &state);
    let mut edited = client.materialized_document("edit").expect("document");
    edited["body"] = Value::from(body);
    client.replace_document(&edited).expect("edit");
    request(
        &note("note-1"),
        actor,
        &block,
        operation_id,
        &state.accepted_frontier_base64,
        client
            .export_incremental_update_base64(&state.accepted_frontier_base64)
            .expect("update"),
    )
}

/// Imports an edit that sets the note's body, from what the store holds now.
fn edit(
    service: &CollaborationService,
    operation_id: &str,
    body: &str,
) -> clerkenwell_store::CollaborationImportResult {
    service
        .import(
            &NOTE_PLAN,
            edit_request(service, &writer(), operation_id, body),
            accept,
        )
        .expect("import")
}

#[test]
fn each_accepted_commit_announces_the_state_it_took_the_document_from_and_to() {
    let (service, heard) = heard_service();
    bootstrap(&service);
    let results: Vec<_> = ["first", "second"]
        .iter()
        .map(|body| edit(&service, &format!("edit-{body}"), body))
        .collect();

    let heard = heard.lock().unwrap();
    assert_eq!(heard.len(), 1 + results.len());
    assert!(heard
        .iter()
        .all(|change| change.kind == ChangeKind::Committed));
    assert!(heard.iter().all(|change| change.subject == "Note/note-1"));
    let created = &heard[0];
    assert_eq!(created.data.etag_before, None);
    assert!(created.data.frontier_after.is_some());
    for (previous, change) in heard.iter().zip(heard.iter().skip(1)) {
        assert_eq!(change.data.etag_before, previous.data.etag_after);
        assert_eq!(change.data.frontier_before, previous.data.frontier_after);
        assert_eq!(
            change.generation,
            previous.generation.map(|generation| generation + 1)
        );
    }
    for (change, result) in heard.iter().skip(1).zip(&results) {
        assert_eq!(change.generation, Some(result.generation));
        assert_eq!(
            change.data.etag_after.as_deref(),
            Some(result.etag.as_str())
        );
        assert_eq!(
            change.data.frontier_after.as_deref(),
            Some(result.accepted_frontier_base64.as_str())
        );
        assert_eq!(
            change.data.operation_id.as_deref(),
            Some(result.operation_id.as_str())
        );
    }
}

#[test]
fn what_does_not_change_the_accepted_state_announces_nothing() {
    let (service, heard) = heard_service();
    bootstrap(&service);
    edit(&service, "edit-once", "Once.");
    let announced = heard.lock().unwrap().len();

    bootstrap(&service);
    let refused = service.import(
        &NOTE_PLAN,
        edit_request(&service, &writer(), "edit-refused", "Refused."),
        |_| -> StoreResult<()> { Err(StoreError::invalid_request("Refused.")) },
    );
    assert!(refused.is_err());
    service
        .delete(&operator(), &note("note-absent"))
        .expect("delete nothing");

    assert_eq!(heard.lock().unwrap().len(), announced);
}

#[test]
fn a_deletion_announces_the_state_it_removed() {
    let (service, heard) = heard_service();
    bootstrap(&service);
    service
        .delete(&operator(), &note("note-1"))
        .expect("delete");

    let heard = heard.lock().unwrap();
    let [created, deleted] = heard.as_slice() else {
        panic!("a creation and a deletion, not {heard:?}");
    };
    assert_eq!(deleted.kind, ChangeKind::Deleted);
    assert_eq!(deleted.actorid, operator().id);
    assert_eq!(deleted.actorkind, operator().kind);
    assert_eq!(deleted.subject, created.subject);
    assert_eq!(deleted.generation, created.generation.map(|g| g + 1));
    assert_eq!(deleted.data.etag_before, created.data.etag_after);
    assert_eq!(deleted.data.etag_after, None);
}

// An accepted import's result names the change the store journalled for the
// import: the service reads that change by the cursor, the change holds the
// import's operation and the frontier the import left, and it is the change
// the service announced last.
#[test]
fn an_accepted_import_names_the_change_the_store_journalled_for_it() {
    let (service, heard) = heard_service();
    bootstrap(&service);

    let result = edit(&service, "edit-once", "Once.");

    let named = result.change.clone().expect("the import's change");
    let journalled = service.change(&named).expect("the journalled change");
    assert_eq!(journalled.data.operation_id.as_deref(), Some("edit-once"));
    assert_eq!(
        journalled.data.frontier_after.as_deref(),
        Some(result.accepted_frontier_base64.as_str())
    );
    let heard = heard.lock().unwrap();
    assert_eq!(heard.last().and_then(ChangeEvent::cursor), Some(named));
}

// An import is sent twice under one operation id, and another import is
// accepted between the two. The second result is a duplicate and names the
// change the first import was journalled as, not the newest change.
#[test]
fn a_retried_import_names_the_change_the_first_import_made() {
    let (service, _) = heard_service();
    bootstrap(&service);
    let request = edit_request(&service, &writer(), "edit-once", "Once.");
    let first = service
        .import(&NOTE_PLAN, request.clone(), accept)
        .expect("the first import");
    edit(&service, "edit-twice", "Twice.");

    let retried = service
        .import(&NOTE_PLAN, request, accept)
        .expect("the retried import");

    assert!(retried.duplicate);
    assert!(first.change.is_some());
    assert_eq!(retried.change, first.change);
}

// An import under a new operation id carries only operations the store
// already accepted. The store journals nothing for the import, and the
// import's result names no change.
#[test]
fn an_import_of_operations_the_store_holds_names_no_change() {
    let (service, heard) = heard_service();
    bootstrap(&service);
    let request = edit_request(&service, &writer(), "edit-once", "Once.");
    service
        .import(&NOTE_PLAN, request.clone(), accept)
        .expect("the first import");
    let announced = heard.lock().unwrap().len();

    let resent = service
        .import(
            &NOTE_PLAN,
            CollaborationImportRequest {
                operation_id: "edit-resent".to_string(),
                ..request
            },
            accept,
        )
        .expect("the resent import");

    assert_eq!(resent.change, None);
    assert_eq!(heard.lock().unwrap().len(), announced);
}

// A deletion reports the change the store journalled for it: the service
// reads that change by the cursor after the document is gone, and the change
// is the deletion the service announced.
#[test]
fn a_deletion_names_the_change_the_store_journalled_for_it() {
    let (service, heard) = heard_service();
    bootstrap(&service);

    let deletion = service
        .delete(&operator(), &note("note-1"))
        .expect("delete")
        .expect("a deletion of the document");

    let named = deletion.change.expect("the deletion's change");
    let journalled = service.change(&named).expect("the journalled change");
    assert_eq!(journalled.kind, ChangeKind::Deleted);
    let heard = heard.lock().unwrap();
    assert_eq!(heard.last().and_then(ChangeEvent::cursor), Some(named));
}

#[test]
fn a_repair_announces_the_state_it_left_the_document_in() {
    let (service, heard) = heard_service();
    bootstrap(&service);
    edit(&service, "edit-once", "Once.");
    let before = heard.lock().unwrap().last().cloned().expect("the edit");

    service
        .repair(&operator(), &note("note-1"), "a test repair")
        .expect("repair");

    let repaired = service
        .summary(&note("note-1"))
        .expect("summary")
        .expect("the repaired document");
    let heard = heard.lock().unwrap();
    let announced = heard.last().expect("an announcement");
    assert_eq!(announced.kind, ChangeKind::Committed);
    assert_eq!(announced.generation, Some(repaired.generation));
    assert_eq!(announced.data.etag_before, before.data.etag_after);
    assert_eq!(announced.data.etag_after, Some(repaired.etag.clone()));
    assert_eq!(announced.data.frontier_before, before.data.frontier_after);
    assert_eq!(announced.actorid, operator().id);
}

#[test]
fn each_commit_announces_the_principal_that_made_it_and_why() {
    let (service, heard) = heard_service();
    bootstrap(&service);
    let reviewer = Principal::new("reviewer", ActorKind::Agent);
    let mut edit = edit_request(&service, &reviewer, "edit-reviewed", "Reviewed.");
    edit.intent = Some("tidy the prose".to_string());
    service.import(&NOTE_PLAN, edit, accept).expect("import");

    let heard = heard.lock().unwrap();
    let [created, edited] = heard.as_slice() else {
        panic!("a creation and an edit, not {heard:?}");
    };
    assert_eq!(created.actorkind, ActorKind::System);
    assert_eq!(created.actorid, created.source);
    assert_eq!(created.intent, None);
    assert_eq!(edited.actorid, reviewer.id);
    assert_eq!(edited.actorkind, reviewer.kind);
    assert_eq!(edited.intent.as_deref(), Some("tidy the prose"));
}

#[test]
fn each_announcement_is_timed_in_utc_to_the_millisecond() {
    let (service, heard) = heard_service();
    bootstrap(&service);
    edit(&service, "edit-timed", "Timed.");

    let heard = heard.lock().unwrap();
    assert!(!heard.is_empty(), "the bootstrap and the edit announce");
    for change in heard.iter() {
        let time: jiff::Timestamp = change.time.parse().expect("an RFC 3339 timestamp");
        assert_eq!(format!("{time:.3}"), change.time, "UTC, to the millisecond");
    }
}

#[test]
fn each_announcement_is_timed_by_the_services_clock() {
    let moment = std::time::UNIX_EPOCH + std::time::Duration::from_millis(1_700_000_000_123);
    let (service, heard) = heard_service_at(moment);
    bootstrap(&service);
    edit(&service, "edit-timed", "Timed.");
    service
        .delete(&operator(), &note("note-1"))
        .expect("deletion");

    let heard = heard.lock().unwrap();
    assert_eq!(heard.len(), 3, "the bootstrap, the edit and the deletion");
    for change in heard.iter() {
        let time: jiff::Timestamp = change.time.parse().expect("an RFC 3339 timestamp");
        assert_eq!(std::time::SystemTime::try_from(time).unwrap(), moment);
    }
}

#[tokio::test(start_paused = true)]
async fn resuming_a_watch_after_recreation_replays_through_the_old_deletion() {
    use std::num::NonZeroUsize;
    let storage = MemoryStorage::default();
    let open = || {
        CollaborationService::new(
            storage.clone(),
            PLANS,
            POLICY,
            key(),
            clerkenwell_store::WallClock::new(|| std::time::UNIX_EPOCH),
            "notes",
        )
    };
    let writer = open();
    let reader = open();
    let doc = note("note-1");
    bootstrap(&writer);
    let mut live = reader.watch(&doc, None).unwrap();
    let first = live.cursor().clone();
    edit(&writer, "one", "One");
    let one = live.next().await.unwrap().unwrap();
    drop(live);
    edit(&writer, "two", "Two");
    writer.delete(&operator(), &doc).unwrap();
    bootstrap(&writer);
    edit(&writer, "new", "New incarnation");

    let old = reader
        .history(&doc, Some(&first), None, NonZeroUsize::MAX)
        .unwrap();
    let mut resumed = open().watch(&doc, one.cursor().as_ref()).unwrap();
    let mut replayed = vec![one];
    while let Some(event) = resumed.next().await.unwrap() {
        replayed.push(event)
    }
    assert_eq!(replayed, old.records);
    assert_eq!(replayed[1].data.operation_id.as_deref(), Some("two"));
    assert_eq!(replayed.last().unwrap().kind, ChangeKind::Deleted);
    assert!(replayed
        .iter()
        .all(|event| event.data.incarnation == first.incarnation));
    let new = reader.history(&doc, None, None, NonZeroUsize::MAX).unwrap();
    assert_ne!(new.through.incarnation, first.incarnation);
    assert_eq!(
        new.records.first().unwrap().data.sequence,
        replayed.last().unwrap().data.sequence + 1
    );
    let last = old.through;
    assert!(reader
        .watch(&doc, Some(&last))
        .unwrap()
        .next()
        .await
        .unwrap()
        .is_none());
}

#[tokio::test(start_paused = true)]
async fn a_pending_watch_observes_a_commit_without_a_process_notification() {
    let storage = MemoryStorage::default();
    let open = || {
        CollaborationService::new(
            storage.clone(),
            PLANS,
            POLICY,
            key(),
            clerkenwell_store::WallClock::new(|| std::time::UNIX_EPOCH),
            "notes",
        )
    };
    let reader = open();
    let writer = open();
    let doc = note("note-1");
    bootstrap(&writer);
    let mut watch = reader.watch(&doc, None).unwrap();
    let waiting = watch.next();
    tokio::pin!(waiting);
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(10), &mut waiting)
            .await
            .is_err()
    );
    edit(&writer, "remote", "Remote");
    let event = tokio::time::timeout(std::time::Duration::from_secs(4), waiting)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(event.data.operation_id.as_deref(), Some("remote"));
}

#[test]
fn pages_hold_their_upper_bound_and_reject_another_documents_cursor() {
    use std::num::NonZeroUsize;
    let (service, _) = heard_service();
    bootstrap(&service);
    edit(&service, "first", "First");
    let doc = note("note-1");
    let first = service
        .history(&doc, None, None, NonZeroUsize::MIN)
        .unwrap();
    assert!(first.more);
    edit(&service, "late", "Later");
    let next = service
        .history(
            &doc,
            first.records[0].cursor().as_ref(),
            Some(&first.through),
            NonZeroUsize::MAX,
        )
        .unwrap();
    assert!(!next.more);
    assert_eq!(next.records.len(), 1);
    assert_eq!(next.records[0].data.operation_id.as_deref(), Some("first"));
    assert!(service.watch(&note("other"), Some(&first.through)).is_err());
}

#[test]
fn legacy_history_starts_at_an_explicit_baseline_and_earlier_attribution_is_unknown() {
    use clerkenwell_events::ChangeSegment;
    use clerkenwell_store::CollaborationStoragePort;
    use std::num::NonZeroUsize;
    let storage = MemoryStorage::default();
    let service = CollaborationService::new(
        storage.clone(),
        PLANS,
        POLICY,
        key(),
        clerkenwell_store::WallClock::new(|| std::time::UNIX_EPOCH),
        "notes",
    );
    bootstrap(&service);
    let doc = note("note-1");
    let stored = storage.read(&storage.source(&doc)).unwrap().unwrap();
    let mut legacy: Value = serde_json::from_slice(&stored.bytes).unwrap();
    legacy.as_object_mut().unwrap().remove("history");
    storage
        .compare_and_swap(
            &doc,
            Some(&stored.version),
            &serde_json::to_vec(&legacy).unwrap(),
            &[],
        )
        .unwrap()
        .unwrap();
    let writes = storage.writes();
    assert!(service
        .history(&doc, None, None, NonZeroUsize::MAX)
        .is_err());
    assert_eq!(storage.writes(), writes);
    service.initialise_history(&doc).unwrap();
    service.initialise_history(&doc).unwrap();
    let page = service
        .history(&doc, None, None, NonZeroUsize::MAX)
        .unwrap();
    assert_eq!(page.records.len(), 1);
    assert_eq!(page.records[0].kind, ChangeKind::Baseline);
    let body = vec![ChangeSegment::Field("body".into())];
    assert!(service.blame(&doc, &body, None).unwrap().is_none());
    let mut earlier = page.through.clone();
    earlier.generation -= 1;
    let refused = service
        .history(&doc, Some(&earlier), None, NonZeroUsize::MAX)
        .unwrap_err();
    assert_eq!(
        refused.data.unwrap(),
        json!({"code":"history_unavailable","earliest":page.through})
    );
    let trace = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";
    edit(&service.with_traceparent(trace), "attributed", "Changed");
    let event = service.blame(&doc, &body, None).unwrap().unwrap();
    assert_eq!(event.traceparent.as_deref(), Some(trace));
    assert_eq!(event.data.operation_id.as_deref(), Some("attributed"));
}

#[tokio::test(start_paused = true)]
async fn a_watch_opened_while_a_committer_is_announcing_catches_both_writers_in_order() {
    use std::sync::mpsc;
    let storage = MemoryStorage::default();
    let open = || {
        CollaborationService::new(
            storage.clone(),
            PLANS,
            POLICY,
            key(),
            clerkenwell_store::WallClock::new(|| std::time::UNIX_EPOCH),
            "notes",
        )
    };
    let first = open();
    bootstrap(&first);
    let doc = note("note-1");
    let start = first.watch(&doc, None).unwrap().cursor().clone();
    let (entered, committed) = mpsc::sync_channel(0);
    let (release, gate) = mpsc::sync_channel(0);
    let gate = Mutex::new(gate);
    first.changes().listen(move |_| {
        entered.send(()).unwrap();
        gate.lock().unwrap().recv().unwrap();
    });
    let committing = std::thread::spawn(move || edit(&first, "first", "First"));
    committed
        .recv_timeout(std::time::Duration::from_secs(5))
        .unwrap();
    let second = open();
    let mut watch = second.watch(&doc, Some(&start)).unwrap();
    edit(&second, "second", "Second");
    release.send(()).unwrap();
    committing.join().unwrap();
    for id in ["first", "second"] {
        assert_eq!(
            watch
                .next()
                .await
                .unwrap()
                .unwrap()
                .data
                .operation_id
                .as_deref(),
            Some(id)
        );
    }
}

#[test]
fn deletion_closes_readable_history_when_the_checkpoint_is_unreadable() {
    use clerkenwell_store::CollaborationStoragePort;
    use std::num::NonZeroUsize;
    let storage = MemoryStorage::default();
    let service = CollaborationService::new(
        storage.clone(),
        PLANS,
        POLICY,
        key(),
        clerkenwell_store::WallClock::new(|| std::time::UNIX_EPOCH),
        "notes",
    );
    bootstrap(&service);
    let doc = note("note-1");
    let before = service.watch(&doc, None).unwrap().cursor().clone();
    let stored = storage.read(&storage.source(&doc)).unwrap().unwrap();
    let mut broken: Value = serde_json::from_slice(&stored.bytes).unwrap();
    broken
        .as_object_mut()
        .unwrap()
        .remove("checkpoint_update_base64");
    storage
        .compare_and_swap(
            &doc,
            Some(&stored.version),
            &serde_json::to_vec(&broken).unwrap(),
            &[],
        )
        .unwrap()
        .unwrap();
    assert!(service.summary(&doc).is_err());
    service.reset(&operator(), &doc).unwrap();
    let tail = service
        .history(&doc, Some(&before), None, NonZeroUsize::MAX)
        .unwrap();
    assert_eq!(tail.records.len(), 1);
    assert_eq!(tail.records[0].kind, ChangeKind::Deleted);
    assert_eq!(tail.through.incarnation, before.incarnation);
    let never = vec![clerkenwell_events::ChangeSegment::Field(
        "never-present".into(),
    )];
    assert!(service.blame(&doc, &never, None).unwrap().is_none());
}

#[test]
fn corrupt_tombstones_remain_visible_and_recoverable() {
    use clerkenwell_store::CollaborationStoragePort;
    use std::num::NonZeroUsize;

    let storage = MemoryStorage::default();
    let service = CollaborationService::new(
        storage.clone(),
        PLANS,
        POLICY,
        key(),
        clerkenwell_store::WallClock::new(|| std::time::UNIX_EPOCH),
        "notes",
    );
    let doc = note("note-1");
    bootstrap(&service);
    service.delete(&operator(), &doc).unwrap();
    let stored = storage.read(&storage.source(&doc)).unwrap().unwrap();
    let tombstone: Value = serde_json::from_slice(&stored.bytes).unwrap();
    let mut version = Some(stored.version);
    for (path, property, replacement) in [
        ("", "envelope_version", Some(json!(0))),
        (
            "/deleted_history/event",
            "type",
            Some(json!(ChangeKind::Committed)),
        ),
        ("/deleted_history/event", "generation", None),
        ("/deleted_history/event/data", "incarnation", None),
        ("/deleted_history/event/data", "sequence", None),
        ("/deleted_history/event/data", "sequence", Some(json!(0))),
        (
            "/deleted_history/event/data",
            "resource_id",
            Some(json!("other")),
        ),
    ] {
        let mut damaged = tombstone.clone();
        let object = damaged.pointer_mut(path).unwrap().as_object_mut().unwrap();
        if let Some(value) = replacement {
            object.insert(property.to_owned(), value);
        } else {
            object.remove(property);
        }
        let bytes = serde_json::to_vec(&damaged).unwrap();
        storage
            .compare_and_swap(&doc, version.take().as_deref(), &bytes, &[])
            .unwrap()
            .unwrap();

        assert!(service.summary(&doc).is_err(), "{property}");
        assert!(
            service.read_document(&NOTE_PLAN, &doc).is_err(),
            "{property}"
        );
        assert!(
            service
                .history(&doc, None, None, NonZeroUsize::MIN)
                .is_err(),
            "{property}"
        );
        assert_eq!(
            service.export_for_recovery(&operator(), &doc).unwrap(),
            bytes
        );
        service
            .quarantine(&operator(), &doc, "damaged tombstone")
            .unwrap();
        assert_eq!(storage.evidence().last(), Some(&bytes));
        service.reset(&operator(), &doc).unwrap();
        assert!(storage.read(&storage.source(&doc)).unwrap().is_none());
    }
}

#[test]
fn resetting_unreadable_bytes_announces_one_deletion_without_a_cursor() {
    use clerkenwell_store::CollaborationStoragePort;
    let storage = MemoryStorage::default();
    let service = CollaborationService::new(
        storage.clone(),
        PLANS,
        POLICY,
        key(),
        clerkenwell_store::WallClock::new(|| std::time::UNIX_EPOCH),
        "notes",
    );
    let doc = note("note-1");
    bootstrap(&service);
    let source = storage.source(&doc);
    let stored = storage.read(&source).unwrap().unwrap();
    storage
        .compare_and_swap(&doc, Some(&stored.version), b"damaged", &[])
        .unwrap()
        .unwrap();
    let heard = Arc::new(Mutex::new(Vec::new()));
    let log = heard.clone();
    service.changes().listen(move |change| {
        assert!(storage.read(&source).unwrap().is_none());
        log.lock().unwrap().extend_from_slice(change);
    });
    service.reset(&operator(), &doc).unwrap();
    service.reset(&operator(), &doc).unwrap();
    let heard = heard.lock().unwrap();
    assert_eq!(heard.len(), 1);
    let event = &heard[0];
    assert_eq!(event.kind, ChangeKind::Deleted);
    assert_eq!(event.data.resource_id, doc.resource_id);
    assert_eq!(event.actorid, operator().id);
    assert!(event.cursor().is_none());
    assert!(event.generation.is_none());
}

#[test]
fn an_unindexed_journal_remains_readable_across_an_indexed_append() {
    use clerkenwell_store::CollaborationStoragePort;
    use sha2::{Digest, Sha256};
    use std::num::NonZeroUsize;
    let storage = MemoryStorage::default();
    let service = CollaborationService::new(
        storage.clone(),
        PLANS,
        POLICY,
        key(),
        clerkenwell_store::WallClock::new(|| std::time::UNIX_EPOCH),
        "notes",
    );
    let doc = note("note-1");
    bootstrap(&service);
    edit(&service, "first", "First");
    edit(&service, "second", "Second");
    let expected = service
        .history(&doc, None, None, NonZeroUsize::MAX)
        .unwrap();
    let stored = storage.read(&storage.source(&doc)).unwrap().unwrap();
    let mut envelope: Value = serde_json::from_slice(&stored.bytes).unwrap();
    let mut previous: Option<[u8; 32]> = None;
    for event in &expected.records {
        let node = json!({"event":event,"previous":previous});
        if event.cursor().as_ref() == Some(&expected.through) {
            envelope["history"] = node;
            break;
        }
        let bytes = serde_json::to_vec(&node).unwrap();
        let digest = Sha256::digest(&bytes).into();
        storage.stage_history(&doc, digest, &bytes).unwrap();
        previous = Some(digest);
    }
    storage
        .compare_and_swap(
            &doc,
            Some(&stored.version),
            &serde_json::to_vec(&envelope).unwrap(),
            &[],
        )
        .unwrap()
        .unwrap();
    let writes = storage.writes();
    assert_eq!(
        service
            .history(&doc, None, None, NonZeroUsize::MAX)
            .unwrap()
            .records,
        expected.records
    );
    assert_eq!(storage.writes(), writes);
    edit(&service, "third", "Third");
    assert_eq!(
        service
            .history(&doc, None, Some(&expected.through), NonZeroUsize::MAX)
            .unwrap()
            .records,
        expected.records
    );
    let tail = service
        .history(&doc, Some(&expected.through), None, NonZeroUsize::MIN)
        .unwrap();
    assert_eq!(tail.records[0].data.operation_id.as_deref(), Some("third"));
}

#[test]
fn blame_addresses_keyed_items_by_identity_and_positional_items_by_index() {
    use clerkenwell_events::ChangeSegment::{Field, Index, Item};
    use clerkenwell_notebook::{BOARD_COLLABORATION_SPEC as BOARD, GENERATED_COLLABORATION_SPECS};
    use clerkenwell_store::{CollaborationDocumentEdit, StoreErrorKind};

    let storage = MemoryStorage::default();
    let service = CollaborationService::new(
        storage.clone(),
        GENERATED_COLLABORATION_SPECS,
        POLICY,
        key(),
        clerkenwell_store::WallClock::new(|| std::time::UNIX_EPOCH),
        "boards",
    );
    let doc = CollaborationDocumentId::new(BOARD.name, "board-1");
    let card = json!({
        "card_id": "draft", "text": "Draft", "done": false, "labels": ["open"],
        "note": {"$mime": "text/markdown", "value": "Draft notes"}
    });
    let seed = json!({
        "board_id": "board-1", "name": "Board",
        "columns": [
            {"column_id": "todo", "title": "To do", "cards": [card]},
            {"column_id": "done", "title": "Done", "cards": []}
        ]
    });
    service.bootstrap(&BOARD, &doc, &seed, accept).unwrap();
    let initial = service.watch(&doc, None).unwrap().cursor().clone();
    let mut read = service.read_document(&BOARD, &doc).unwrap().unwrap();
    read.document["columns"][0]["title"] = json!("Pending");
    read.document["columns"][0]["cards"][0]["labels"][0] = json!("ready");
    read.document["columns"].as_array_mut().unwrap().reverse();
    let edit = service
        .edit(
            &BOARD,
            CollaborationDocumentEdit {
                document: doc.clone(),
                edited: read.document,
                etag: read.summary.etag,
                actor: writer(),
                operation_id: "edit-board".into(),
                intent: None,
            },
            accept,
        )
        .unwrap();

    for at in [Some(&initial), None] {
        let column = Field("columns".into());
        let todo = Item("todo".into());
        for path in [
            vec![column.clone(), Index(0), Field("title".into())],
            vec![
                column.clone(),
                todo.clone(),
                Field("cards".into()),
                Index(0),
            ],
        ] {
            assert_eq!(
                service.blame(&doc, &path, at).unwrap_err().kind,
                StoreErrorKind::InvalidRequest
            );
        }
        for path in [
            vec![column.clone(), todo.clone(), Field("title".into())],
            vec![
                column,
                todo,
                Field("cards".into()),
                Item("draft".into()),
                Field("labels".into()),
                Index(0),
            ],
        ] {
            let event = service.blame(&doc, &path, at).unwrap().unwrap();
            assert_eq!(
                event.generation,
                Some(at.map_or(edit.generation, |c| c.generation))
            );
        }
    }

    let archive = CollaborationService::new(
        storage,
        &[],
        POLICY,
        key(),
        clerkenwell_store::WallClock::new(|| std::time::UNIX_EPOCH),
        "boards",
    );
    let path = [Field("columns".into()), Index(0), Field("title".into())];
    assert_eq!(
        archive.blame(&doc, &path, None).unwrap_err().kind,
        StoreErrorKind::InvalidRequest
    );
}

// A tree a service wrote reads back the same from a service opened on the
// same storage afterwards. An edit that moves an item beneath another is
// recorded as the edit of the member that names the item's parent, then the
// item's place among the items of that parent. Blame for the moved item and
// for that member names the edit, and blame for an item beneath the moved
// item still names the change that created it.
#[test]
fn a_tree_reads_back_from_a_reopened_store_and_history_and_blame_report_a_move() {
    use clerkenwell_events::ChangeSegment::{Field, Item};
    use clerkenwell_events::{ChangeDelta, ChangeOperation};
    use clerkenwell_notebook::{
        GENERATED_COLLABORATION_SPECS, OUTLINE_COLLABORATION_SPEC as OUTLINE,
    };
    use clerkenwell_store::CollaborationDocumentEdit;
    use std::num::NonZeroUsize;

    let storage = MemoryStorage::default();
    let open = || {
        CollaborationService::new(
            storage.clone(),
            GENERATED_COLLABORATION_SPECS,
            POLICY,
            key(),
            clerkenwell_store::WallClock::new(|| std::time::UNIX_EPOCH),
            "outlines",
        )
    };
    let service = open();
    let doc = CollaborationDocumentId::new(OUTLINE.name, "outline-1");
    let item = |item_id: &str, parent: Option<&str>| {
        let mut item = json!({ "item_id": item_id, "text": item_id, "done": false });
        if let Some(parent) = parent {
            item["parent_id"] = json!(parent);
        }
        item
    };
    let seeded = json!([item("a", None), item("a1", Some("a")), item("b", None)]);
    service
        .bootstrap(
            &OUTLINE,
            &doc,
            &json!({ "outline_id": "outline-1", "title": "Plan", "items": seeded }),
            accept,
        )
        .unwrap();
    let created = service.watch(&doc, None).unwrap().cursor().generation;

    let mut read = open().read_document(&OUTLINE, &doc).unwrap().unwrap();
    assert_eq!(read.document["items"], seeded);

    read.document["items"][0]["parent_id"] = json!("b");
    let moved = service
        .edit(
            &OUTLINE,
            CollaborationDocumentEdit {
                document: doc.clone(),
                edited: read.document,
                etag: read.summary.etag,
                actor: writer(),
                operation_id: "move".into(),
                intent: None,
            },
            accept,
        )
        .unwrap();

    let reopened = open();
    assert_eq!(
        reopened
            .read_document(&OUTLINE, &doc)
            .unwrap()
            .unwrap()
            .document["items"],
        json!([item("b", None), item("a", Some("b")), item("a1", Some("a"))])
    );
    let a = [Field("items".into()), Item("a".into())];
    let parent = [a[0].clone(), a[1].clone(), Field("parent_id".into())];
    let records = reopened
        .history(&doc, None, None, NonZeroUsize::MAX)
        .unwrap()
        .records;
    let of_items: Vec<_> = records
        .last()
        .unwrap()
        .data
        .diff
        .iter()
        .filter(|delta| delta.path.starts_with(&a[..1]))
        .cloned()
        .collect();
    assert_eq!(
        of_items,
        [
            ChangeDelta {
                path: parent.to_vec(),
                operation: ChangeOperation::Set { value: json!("b") },
            },
            ChangeDelta {
                path: a.to_vec(),
                operation: ChangeOperation::MoveItem { index: 0 },
            },
        ]
    );
    for path in [&a[..], &parent[..]] {
        let blamed = reopened.blame(&doc, path, None).unwrap().unwrap();
        assert_eq!(blamed.generation, Some(moved.generation), "{path:?}");
    }
    let beneath = [a[0].clone(), Item("a1".into())];
    assert_eq!(
        reopened
            .blame(&doc, &beneath, None)
            .unwrap()
            .unwrap()
            .generation,
        Some(created)
    );
}

#[test]
fn reset_removes_an_invalid_journal_head_and_announces_no_resume_cursor() {
    use clerkenwell_store::CollaborationStoragePort;

    let storage = MemoryStorage::default();
    let service = CollaborationService::new(
        storage.clone(),
        PLANS,
        POLICY,
        key(),
        clerkenwell_store::WallClock::new(|| std::time::UNIX_EPOCH),
        "notes",
    );
    let doc = note("note-1");
    let source = storage.source(&doc);
    bootstrap(&service);
    let original = storage.read(&source).unwrap().unwrap();
    let envelope: Value = serde_json::from_slice(&original.bytes).unwrap();
    let mut expected_version = Some(original.version);
    let notifications = Arc::new(Mutex::new(Vec::new()));
    let heard = notifications.clone();
    service
        .changes()
        .listen(move |change| heard.lock().unwrap().extend_from_slice(change));

    for complete in [true, false] {
        for (path, value) in [
            ("/history/event/data/sequence", json!(0)),
            ("/history/event/data/incarnation", json!("")),
            (
                "/history/event/data/incarnation",
                json!("unrelated-incarnation"),
            ),
            ("/history/event/generation", Value::Null),
            ("/history/event/source", json!("another store")),
            ("/history/event/data/resource_id", json!("another note")),
            ("/history/event/type", json!(ChangeKind::Deleted)),
            ("/history/first_generation", json!(u64::MAX)),
            ("/history/event/data/sequence", json!(2)),
            ("/history/event/data/sequence", json!(u64::MAX)),
            ("/history/event/generation", json!(u64::MAX)),
        ] {
            let mut damaged = envelope.clone();
            *damaged.pointer_mut(path).unwrap() = value;
            if !complete {
                damaged
                    .as_object_mut()
                    .unwrap()
                    .remove("checkpoint_update_base64");
            }
            storage
                .compare_and_swap(
                    &doc,
                    expected_version.take().as_deref(),
                    &serde_json::to_vec(&damaged).unwrap(),
                    &[],
                )
                .unwrap()
                .unwrap();

            assert!(service.summary(&doc).is_err(), "{path}");
            assert!(!service.verify(&doc).valid, "{path}");
            service
                .reset(&operator(), &doc)
                .unwrap_or_else(|e| panic!("{path}, complete={complete}: {e}"));
            assert!(storage.read(&source).unwrap().is_none(), "{path}");
            service.reset(&operator(), &doc).unwrap();
            let events = std::mem::take(&mut *notifications.lock().unwrap());
            let [deleted] = events.as_slice() else {
                panic!("expected one deletion for {path}")
            };
            assert_eq!(deleted.kind, ChangeKind::Deleted);
            assert_eq!(deleted.actorid, operator().id);
            assert!(deleted.cursor().is_none());
        }
    }
    bootstrap(&service);
    let new = service.watch(&doc, None).unwrap().cursor().clone();
    assert_ne!(new.incarnation, envelope["incarnation"]);
}

#[test]
fn reset_preserves_a_readable_history_when_the_tombstone_write_fails() {
    use clerkenwell_store::CollaborationStoragePort;

    let storage = MemoryStorage::default();
    let service = CollaborationService::new(
        storage.clone(),
        PLANS,
        POLICY,
        key(),
        clerkenwell_store::WallClock::new(|| std::time::UNIX_EPOCH),
        "notes",
    );
    let doc = note("note-1");
    bootstrap(&service);
    let cursor = service.watch(&doc, None).unwrap().cursor().clone();
    let source = storage.source(&doc);
    let original = storage.read(&source).unwrap().unwrap();
    let notifications = Arc::new(Mutex::new(Vec::new()));
    let heard = notifications.clone();
    service
        .changes()
        .listen(move |change| heard.lock().unwrap().extend_from_slice(change));

    storage.fail_swaps(true);
    assert!(service.reset(&operator(), &doc).is_err());
    assert_eq!(
        storage.read(&source).unwrap().unwrap().bytes,
        original.bytes
    );
    assert!(notifications.lock().unwrap().is_empty());
    storage.fail_swaps(false);
    service.reset(&operator(), &doc).unwrap();
    let page = service
        .history(&doc, Some(&cursor), None, std::num::NonZeroUsize::MAX)
        .unwrap();
    assert_eq!(page.records.len(), 1);
    assert_eq!(page.records[0].kind, ChangeKind::Deleted);
    assert_eq!(page.through.incarnation, cursor.incarnation);
    assert_eq!(*notifications.lock().unwrap(), page.records);
}

#[test]
fn inspection_and_reindex_count_a_corrupt_tombstone_alongside_live_documents() {
    use clerkenwell_store::CollaborationStoragePort;

    let storage = MemoryStorage::default();
    let service = CollaborationService::new(
        storage.clone(),
        PLANS,
        POLICY,
        key(),
        clerkenwell_store::WallClock::new(|| std::time::UNIX_EPOCH),
        "notes",
    );
    for id in ["live", "deleted", "damaged"] {
        let mut document = seed();
        document["note_id"] = json!(id);
        service
            .bootstrap(&NOTE_PLAN, &note(id), &document, accept)
            .unwrap();
    }
    service.delete(&operator(), &note("deleted")).unwrap();
    let damaged = note("damaged");
    service.delete(&operator(), &damaged).unwrap();
    let source = storage.source(&damaged);
    let stored = storage.read(&source).unwrap().unwrap();
    let mut tombstone: Value = serde_json::from_slice(&stored.bytes).unwrap();
    tombstone["deleted_history"]["event"]["data"]["sequence"] = json!(0);
    let bytes = serde_json::to_vec(&tombstone).unwrap();
    storage
        .compare_and_swap(&damaged, Some(&stored.version), &bytes, &[])
        .unwrap()
        .unwrap();

    let (entries, truncated) = service.inspect(None, None, None).unwrap();
    assert!(!truncated);
    assert_eq!(entries.len(), 2);
    assert!(entries
        .iter()
        .any(|entry| entry.valid && entry.resource_id == "live"));
    assert!(entries
        .iter()
        .any(|entry| !entry.valid && entry.failure_code.is_some()));
    let (specific, _) = service
        .inspect(Some("Note"), Some("damaged"), None)
        .unwrap();
    assert_eq!(specific.len(), 1);
    assert_eq!(specific[0].resource_id, damaged.resource_id);
    assert!(!specific[0].valid);
    assert!(service
        .inspect(Some("Note"), Some("deleted"), None)
        .unwrap()
        .0
        .is_empty());
    assert_eq!(service.reindex(&operator()).unwrap().0, entries.len());
    assert_eq!(storage.read(&source).unwrap().unwrap().bytes, bytes);
}

// One edit gives a note's excerpt, a rich text, its text and an embedded
// value; a second gives it a range and a line value and replaces the embedded
// value, leaving the text as it was. A service opened on the same storage
// afterwards reads the excerpt as the second edit left it. History reports
// the second edit as a change to the excerpt's ranges, line values and
// embedded values, and to nothing else but the document's etag, and blame for
// each of them names the second edit and blame for the text the first.
#[test]
fn a_rich_text_reads_back_from_a_reopened_store_and_history_and_blame_report_a_change_to_its_marks()
{
    use clerkenwell_events::ChangeSegment::{Field, Index};
    use clerkenwell_notebook::{GENERATED_COLLABORATION_SPECS, NOTE_COLLABORATION_SPEC as NOTE};
    use clerkenwell_store::CollaborationDocumentEdit;
    use std::collections::BTreeSet;
    use std::num::NonZeroUsize;

    let storage = MemoryStorage::default();
    let open = || {
        CollaborationService::new(
            storage.clone(),
            GENERATED_COLLABORATION_SPECS,
            POLICY,
            key(),
            clerkenwell_store::WallClock::new(|| std::time::UNIX_EPOCH),
            "notes",
        )
    };
    let service = open();
    let doc = CollaborationDocumentId::new(NOTE.name, "note-1");
    let fixtures: Value = serde_json::from_str(include_str!(
        "../../clerkenwell-notebook/generated/notebook.collaboration.fixtures.json"
    ))
    .unwrap();
    let seed = fixtures["entities"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entity| entity["entity"] == "Note")
        .unwrap()["wireDocument"]
        .clone();
    service.bootstrap(&NOTE, &doc, &seed, accept).unwrap();
    let attachment = |file_name: &str| {
        json!({
            "file_name": file_name, "size_bytes": 1, "uploadedBy": "writer",
            "preview": {"mime_type": "image/png"}
        })
    };
    let edit = |operation_id: &str, excerpt: Value| {
        let mut read = service.read_document(&NOTE, &doc).unwrap().unwrap();
        read.document["excerpt"] = excerpt;
        service
            .edit(
                &NOTE,
                CollaborationDocumentEdit {
                    document: doc.clone(),
                    edited: read.document,
                    etag: read.summary.etag,
                    actor: writer(),
                    operation_id: operation_id.into(),
                    intent: None,
                },
                accept,
            )
            .unwrap()
    };
    let text = "Rain\u{FFFC} fell.\nAll night.";
    let written = edit(
        "write",
        json!({"text": text, "embeds": [{"name": "attachment", "at": 4, "value": attachment("rain.png")}]}),
    );
    let excerpt = json!({
        "text": text,
        "ranges": [{"name": "class", "value": "emphasis", "from": 0, "to": 4}],
        "lines": [{"name": "kind", "line": 1, "value": "quotation"}],
        "embeds": [{"name": "attachment", "at": 4, "value": attachment("storm.png")}]
    });
    let marked = edit("mark", excerpt.clone());
    drop(service);

    let service = open();
    let read = service.read_document(&NOTE, &doc).unwrap().unwrap();
    assert_eq!(read.document["excerpt"], excerpt);
    let history = service
        .history(&doc, None, None, NonZeroUsize::MAX)
        .unwrap();
    let change = history
        .records
        .iter()
        .find(|change| change.data.operation_id.as_deref() == Some("mark"))
        .unwrap();
    let excerpt = Field("excerpt".into());
    let changed: BTreeSet<_> = change
        .data
        .diff
        .iter()
        .filter_map(|delta| match &delta.path[..] {
            [first, Field(member), ..] if *first == excerpt => Some(member.as_str()),
            [Field(etag)] if etag == "etag" => None,
            path => panic!("the edit changed {path:?}"),
        })
        .collect();
    assert_eq!(changed, BTreeSet::from(["embeds", "lines", "ranges"]));
    for (member, generation) in [
        ("ranges", marked.generation),
        ("lines", marked.generation),
        ("embeds", marked.generation),
        ("text", written.generation),
    ] {
        let mut path = vec![excerpt.clone(), Field(member.into())];
        if member != "text" {
            path.push(Index(0));
        }
        let blamed = service.blame(&doc, &path, None).unwrap().unwrap();
        assert_eq!(blamed.generation, Some(generation), "{member}");
    }
}
