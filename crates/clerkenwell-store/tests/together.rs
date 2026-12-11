//! A change to several documents of one store is one write: the store keeps
//! every document the change writes or none of them, and the change feed
//! announces the change's events together.

mod support;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use clerkenwell_store::testing::MemoryStorage;
use clerkenwell_store::{CollaborationService, StoreError, StoreResult};
use support::{create, edit, note, open, writer, NOTE_PLAN, POLICY};

/// The body of the note `resource_id` as `service` reads it, or `None` when
/// it reads no such note.
fn body(service: &CollaborationService, resource_id: &str) -> Option<String> {
    let read = service
        .read_document(&NOTE_PLAN, &note(resource_id))
        .expect("read")?;
    Some(read.document["body"].as_str().expect("a body").to_owned())
}

/// Each change `service`'s feed announces from now, as the resource ids of
/// its events.
fn heard(service: &CollaborationService) -> Arc<Mutex<Vec<Vec<String>>>> {
    let heard: Arc<Mutex<Vec<Vec<String>>>> = Arc::default();
    let log = Arc::clone(&heard);
    service.changes().listen(move |change| {
        let ids = change
            .iter()
            .map(|event| event.data.resource_id.clone())
            .collect();
        log.lock().unwrap().push(ids);
    });
    heard
}

fn code(error: &StoreError) -> Option<&str> {
    error.data.as_ref().and_then(|data| data["code"].as_str())
}

// A change that edits one note and creates another leaves the store holding
// both, and the feed announces it once, with the events of both notes.
#[test]
fn a_change_that_edits_one_document_and_creates_another_keeps_both_and_is_announced_once() {
    let storage = MemoryStorage::default();
    let service = open(&storage);
    create(&service, "note-1");
    let heard = heard(&service);

    let changed: StoreResult<()> = service.together(|within| {
        edit(within, "note-1", "edit", "Edited.");
        create(within, "note-2");
        Ok(())
    });

    changed.expect("the change");
    let reopened = open(&storage);
    assert_eq!(body(&reopened, "note-1").as_deref(), Some("Edited."));
    assert_eq!(body(&reopened, "note-2").as_deref(), Some("Seeded."));
    let heard = heard.lock().unwrap();
    let [change] = heard.as_slice() else {
        panic!("one announcement, not {heard:?}")
    };
    assert!(change.contains(&"note-1".to_owned()), "{change:?}");
    assert!(change.contains(&"note-2".to_owned()), "{change:?}");
}

// The work of a change reads what it has committed, while the store holds
// none of it until the work returns. A second service over the same storage
// stands for every other reader.
#[test]
fn the_store_holds_nothing_of_a_change_until_its_work_returns() {
    let storage = MemoryStorage::default();
    let service = open(&storage);
    create(&service, "note-1");

    let changed: StoreResult<()> = service.together(|within| {
        edit(within, "note-1", "edit", "Edited.");
        create(within, "note-2");
        assert_eq!(body(within, "note-1").as_deref(), Some("Edited."));
        assert_eq!(body(within, "note-2").as_deref(), Some("Seeded."));
        let other = open(&storage);
        assert_eq!(body(&other, "note-1").as_deref(), Some("Seeded."));
        assert_eq!(body(&other, "note-2"), None);
        Ok(())
    });

    changed.expect("the change");
}

// A change whose work refuses after committing writes nothing to the
// storage and announces nothing. The storage counts every write it is asked
// to make.
#[test]
fn a_change_its_work_refuses_writes_nothing() {
    let storage = MemoryStorage::default();
    let service = open(&storage);
    create(&service, "note-1");
    let heard = heard(&service);
    let writes = storage.writes();

    let refused: StoreResult<()> = service.together(|within| {
        edit(within, "note-1", "edit", "Edited.");
        create(within, "note-2");
        Err(StoreError::invalid_request("The work refuses the change."))
    });

    assert!(refused.is_err());
    assert_eq!(storage.writes(), writes);
    assert_eq!(body(&service, "note-1").as_deref(), Some("Seeded."));
    assert_eq!(body(&service, "note-2"), None);
    assert!(heard.lock().unwrap().is_empty());
}

// A change the storage fails to keep leaves every document as it stood and
// announces nothing. The storage fails each write that keeps an envelope.
#[test]
fn a_change_the_storage_fails_to_keep_changes_nothing() {
    let storage = MemoryStorage::default();
    let service = open(&storage);
    create(&service, "note-1");
    let heard = heard(&service);
    storage.fail_swaps(true);

    let failed: StoreResult<()> = service.together(|within| {
        edit(within, "note-1", "edit", "Edited.");
        create(within, "note-2");
        Ok(())
    });

    assert!(failed.is_err());
    storage.fail_swaps(false);
    let reopened = open(&storage);
    assert_eq!(body(&reopened, "note-1").as_deref(), Some("Seeded."));
    assert_eq!(body(&reopened, "note-2"), None);
    assert!(heard.lock().unwrap().is_empty());
}

// Another writer commits to a note the change read before the change is
// written. The change's work runs again over the note as the other writer
// left it. The other writer commits through a second service over the same
// storage, during the work's first run.
#[test]
fn a_change_outpaced_by_another_writer_runs_again_over_the_store_as_it_then_stands() {
    let storage = MemoryStorage::default();
    let service = open(&storage);
    create(&service, "note-1");
    let other = open(&storage);
    let heard = heard(&service);
    let runs = AtomicUsize::new(0);

    let changed: StoreResult<()> = service.together(|within| {
        let read = body(within, "note-1").expect("the note");
        edit(within, "note-1", "ours", &format!("{read} Ours."));
        if runs.fetch_add(1, Ordering::SeqCst) == 0 {
            edit(&other, "note-1", "theirs", "Theirs.");
        }
        Ok(())
    });

    changed.expect("the change");
    assert_eq!(runs.load(Ordering::SeqCst), 2);
    assert_eq!(
        body(&open(&storage), "note-1").as_deref(),
        Some("Theirs. Ours.")
    );
    assert_eq!(heard.lock().unwrap().len(), 1);
}

// A change outpaced at every attempt the commit policy allows is refused as
// contended and writes nothing. The storage reports each write that keeps an
// envelope as lost to another writer.
#[test]
fn a_change_outpaced_at_every_attempt_is_refused_as_contended() {
    let storage = MemoryStorage::default();
    let service = open(&storage);
    create(&service, "note-1");
    let heard = heard(&service);
    let runs = AtomicUsize::new(0);
    storage.lose_swaps(true);

    let contended: StoreResult<()> = service.together(|within| {
        runs.fetch_add(1, Ordering::SeqCst);
        edit(within, "note-1", "edit", "Edited.");
        Ok(())
    });

    let error = contended.expect_err("a contended change");
    assert_eq!(code(&error), Some("collaboration_commit_contended"));
    assert_eq!(runs.load(Ordering::SeqCst), POLICY.attempts.get() as usize);
    storage.lose_swaps(false);
    assert_eq!(body(&open(&storage), "note-1").as_deref(), Some("Seeded."));
    assert!(heard.lock().unwrap().is_empty());
}

// A change that deletes one note and edits another leaves the first deleted
// and the second edited.
#[test]
fn a_change_that_deletes_one_document_and_edits_another_makes_both() {
    let storage = MemoryStorage::default();
    let service = open(&storage);
    create(&service, "note-1");
    create(&service, "note-2");

    let changed: StoreResult<()> = service.together(|within| {
        within.delete(&writer(), &note("note-2"))?;
        edit(within, "note-1", "edit", "Edited.");
        Ok(())
    });

    changed.expect("the change");
    let reopened = open(&storage);
    assert_eq!(body(&reopened, "note-1").as_deref(), Some("Edited."));
    assert_eq!(body(&reopened, "note-2"), None);
}
