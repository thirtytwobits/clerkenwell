//! The feed an application announces its own changes on.

use std::sync::{Arc, Mutex};

use clerkenwell_session::{Announced, AnnouncementFeed};

/// Each announcement a listener heard, with the listener that heard it.
type Heard = Arc<Mutex<Vec<(usize, Announced<u32>)>>>;

#[test]
fn every_listener_hears_every_announcement_in_the_order_it_was_made() {
    let feed = AnnouncementFeed::<u32>::default();
    let heard: Heard = Arc::default();
    for listener in 0..2 {
        let heard = Arc::clone(&heard);
        feed.listen(move |announced| {
            heard
                .lock()
                .expect("heard")
                .push((listener, Announced::clone(announced)));
        });
    }

    let announcements = [
        (&["Note"][..], 1, 10),
        (&["Note", "Board"][..], 2, 20),
        (&[][..], 3, 30),
    ];
    for (touches, modification, announcement) in announcements {
        feed.announce(touches, modification, announcement);
    }

    let heard = heard.lock().expect("heard");
    for listener in 0..2 {
        let by_listener: Vec<_> = heard
            .iter()
            .filter(|(by, _)| *by == listener)
            .map(|(_, announced)| {
                (
                    announced.touches,
                    announced.modification,
                    announced.announcement,
                )
            })
            .collect();
        assert_eq!(by_listener, announcements);
    }
}

#[test]
fn an_announcement_made_before_a_listener_listens_is_not_heard_by_it() {
    let feed = AnnouncementFeed::<u32>::default();
    feed.announce(&["Note"], 1, 10);
    let heard: Arc<Mutex<Vec<u32>>> = Arc::default();
    let recorder = Arc::clone(&heard);
    feed.listen(move |announced| recorder.lock().expect("heard").push(announced.announcement));

    feed.announce(&["Note"], 2, 20);

    assert_eq!(*heard.lock().expect("heard"), [20]);
}

#[test]
fn only_described_changes_to_registered_entities_are_numbered_and_announced() {
    use clerkenwell_events::{
        ActorKind, ChangeData, ChangeEvent, ChangeFeed, ChangeKind, Principal,
    };
    use clerkenwell_session::{announce_store_changes, ModificationCounter};

    let changes = ChangeFeed::default();
    let modifications = Arc::new(ModificationCounter::default());
    let announcements = Arc::new(AnnouncementFeed::default());
    let (sent, received) = std::sync::mpsc::channel();
    announcements.listen(move |announcement| sent.send(Arc::clone(announcement)).unwrap());
    announce_store_changes(
        &changes,
        &["Note", "Board"],
        modifications.clone(),
        announcements,
        |event| {
            assert_ne!(
                event.data.entity, "Task",
                "unregistered entities never reach describe"
            );
            (event.data.resource_id != "skip").then(|| event.data.resource_id.clone())
        },
    );
    let change = |entity: &str, id: &str, kind| {
        changes.announce(&ChangeEvent::new(
            id,
            "workspace",
            kind,
            "2026-01-01T00:00:00Z",
            None,
            &Principal::new("writer", ActorKind::Human),
            ChangeData {
                accepted_by: None,
                incarnation: "fixture".into(),
                sequence: 1,
                diff: vec![],
                entity: entity.into(),
                resource_id: id.into(),
                etag_before: None,
                etag_after: None,
                frontier_before: None,
                frontier_after: None,
                operation_id: None,
            },
        ));
    };
    let before = modifications.last();
    change("Task", "unregistered", ChangeKind::Committed);
    change("Note", "skip", ChangeKind::Committed);
    assert_eq!(modifications.last(), before);
    assert!(received.try_recv().is_err());

    for (entity, id, kind) in [
        ("Board", "board-1", ChangeKind::Committed),
        ("Note", "note-2", ChangeKind::Deleted),
    ] {
        let previous = modifications.last();
        change(entity, id, kind);
        let announcement = received.try_recv().expect("announced");
        assert_eq!(announcement.touches, [entity]);
        assert_eq!(announcement.announcement, id);
        assert_eq!(announcement.modification, previous + 1);
        assert_eq!(modifications.last(), announcement.modification);
        assert!(received.try_recv().is_err(), "one announcement per change");
    }
}
