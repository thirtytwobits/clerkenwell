//! Copyright (c) Scott A Dixon
//!
//! The rules of a copy of a store's log documents in another store, and of the digest of what a
//! store holds, as tests a pair of adapters runs through
//! [`log_copy_conformance!`](crate::log_copy_conformance).

use super::{commit, document, image, reason, stored, Breaker, Fixture, Harness, ENTITY};
use crate::blobs::{BlobStore, BrokenBlob, MemoryBlobStore};
use crate::fault::{BlobFault, FaultKind, LogFault};
use crate::reason_codes::LOG_HELD;
use crate::types::{BlobRef, LogCommit, LogImage, Position, Revision, StoredRecord, WriteId};
use crate::{LogChanged, LogCursor};
use clerkenwell_fs_kernel::leases::{LeaseHolder, Leases};
use clerkenwell_fs_kernel::DocumentId;
use serde_json::{json, Value};
use std::collections::HashSet;

/// What a document holds, apart from the revision its store gives it.
type Content = (u32, Value, Position, Vec<StoredRecord>);

/// The holder the suite's fixtures write under, which a copy into a fixture writes under too.
fn holder() -> LeaseHolder {
    LeaseHolder::new("conformance")
}

fn content(fixture: &Fixture, document: &DocumentId) -> Option<Content> {
    fixture
        .snapshot(document)
        .map(|(head, records)| (head.format, head.head, head.next, records))
}

fn digest(fixture: &Fixture) -> String {
    fixture.store.digest().expect("a digest")
}

/// Copies what `origin` holds into `copy`, after `after`.
fn copied(origin: &Fixture, copy: &Fixture, after: Option<&LogCursor>) -> LogCursor {
    origin
        .store
        .copy_to(copy.store.as_ref(), copy.leases.as_ref(), &holder(), after)
        .expect("a copy")
}

/// Requires `copy` to hold what `origin` holds for each of `documents`, to hold documents of
/// the same entities, and to report `origin`'s digest.
fn assert_same(origin: &Fixture, copy: &Fixture, documents: &[&DocumentId], when: &str) {
    for document in documents {
        assert_eq!(
            content(copy, document),
            content(origin, document),
            "{document} {when}"
        );
    }
    assert_eq!(
        copy.store.entities().unwrap(),
        origin.store.entities().unwrap(),
        "{when}"
    );
    assert_eq!(digest(copy), digest(origin), "{when}");
}

/// A copy holds what the store holds at each cursor: after documents are created, and after one
/// is appended to with a new head, one is shortened, one is replaced, one is created and one is
/// removed. A copy that follows a cursor over a store that has not changed writes nothing.
pub fn a_copy_holds_what_the_store_holds_at_each_cursor(from: &dyn Harness, to: &dyn Harness) {
    let (origin, copy) = (Fixture::new(from), Fixture::new(to));
    let earlier = origin.now();
    origin.advance_wall(3600);
    let [a, b, c, d] = ["a", "b", "c", "d"].map(document);
    let other = DocumentId::new("Other", "a");
    let all = [&a, &b, &c, &d, &other];

    let at_a = origin.create(&a, &[stored(0, 0, earlier)]);
    let at_a = origin.append(&a, &at_a, &[1, 2]);
    let at_b = origin.create(&b, &[stored(3, 3, earlier), stored(7, 7, earlier)]);
    let at_b = origin.append(&b, &at_b, &[8, 9]);
    let at_c = origin.create(&c, &[]);
    let at_other = origin.create(&other, &[stored(0, 0, earlier)]);
    let first = copied(&origin, &copy, None);
    assert_same(&origin, &copy, &all, "after the first copy");

    origin.advance_wall(60);
    origin
        .store
        .commit(
            &origin.lease(&a),
            &at_a,
            &LogCommit {
                head: Some(json!({ "title": "renamed", "nested": { "z": 1, "a": [1, 2] } })),
                ..commit("append", &[3])
            },
        )
        .unwrap();
    origin
        .store
        .rewind(
            &origin.lease(&b),
            &at_b,
            Position::new(7),
            &commit("shorten", &[]),
        )
        .unwrap();
    origin
        .store
        .replace(
            &origin.lease(&c),
            &at_c,
            &LogImage {
                format: 9,
                ..image("replace", vec![stored(4, 4, earlier)])
            },
        )
        .unwrap();
    origin.create(&d, &[stored(0, 0, earlier)]);
    origin
        .store
        .remove(&origin.lease(&other), &at_other, &WriteId::new("remove"))
        .unwrap();
    let second = copied(&origin, &copy, Some(&first));
    assert_ne!(second, first);
    assert_same(&origin, &copy, &all, "after the second copy");
    assert_eq!(content(&copy, &other), None);

    let revisions = |fixture: &Fixture| {
        all.map(|document| {
            fixture
                .store
                .head(document)
                .unwrap()
                .map(|head| head.revision)
        })
    };
    let before = revisions(&copy);
    assert_eq!(copied(&origin, &copy, Some(&second)), second);
    assert_eq!(copied(&origin, &copy, None), second);
    assert_eq!(revisions(&copy), before);
}

/// A copy of a document that a rewind shortened gives a record the position the document gives
/// it, so no position the document gave is given again.
pub fn a_copy_of_a_shortened_document_gives_no_position_twice(
    from: &dyn Harness,
    to: &dyn Harness,
) {
    let (origin, copy) = (Fixture::new(from), Fixture::new(to));
    let a = document("a");
    let revision = origin.create(&a, &[stored(0, 0, origin.now())]);
    let revision = origin.append(&a, &revision, &[1, 2, 3]);
    let revision = origin
        .store
        .rewind(
            &origin.lease(&a),
            &revision,
            Position::new(1),
            &commit("shorten", &[]),
        )
        .unwrap();
    copied(&origin, &copy, None);

    let appended = |fixture: &Fixture, base: &Revision| {
        let revision = fixture.append(&a, base, &[9]);
        fixture
            .all(&a, &revision)
            .iter()
            .map(|record| record.position.get())
            .collect::<Vec<_>>()
    };
    let at_copy = copy.store.head(&a).unwrap().unwrap().revision;
    assert_eq!(appended(&copy, &at_copy), [0, 4]);
    assert_eq!(appended(&origin, &revision), [0, 4]);
}

/// A copy brings a document of the target that is ahead of the store's, at a later next
/// position, to what the store holds, its next position included.
pub fn a_copy_brings_back_a_document_that_is_ahead_of_the_stores(
    from: &dyn Harness,
    to: &dyn Harness,
) {
    let (origin, copy) = (Fixture::new(from), Fixture::new(to));
    let a = document("a");
    origin.create(&a, &[stored(0, 0, origin.now())]);
    copy.store
        .create(
            &copy.lease(&a),
            &LogImage {
                next: Position::new(20),
                ..image("ahead", vec![stored(5, 5, copy.now())])
            },
        )
        .unwrap();
    copied(&origin, &copy, None);
    assert_same(&origin, &copy, &[&a], "after the copy");
    assert_eq!(copy.store.head(&a).unwrap().unwrap().next, Position::new(1));
}

/// A copy without a cursor removes from the target each document the store does not hold,
/// whatever its entity.
pub fn a_copy_without_a_cursor_removes_what_the_store_does_not_hold(
    from: &dyn Harness,
    to: &dyn Harness,
) {
    let (origin, copy) = (Fixture::new(from), Fixture::new(to));
    let [a, z] = ["a", "z"].map(document);
    let other = DocumentId::new("Other", "x");
    origin.create(&a, &[stored(0, 0, origin.now())]);
    copy.create(&z, &[stored(0, 0, copy.now())]);
    copy.create(&other, &[]);
    copied(&origin, &copy, None);
    assert_same(&origin, &copy, &[&a, &z, &other], "after the copy");
    assert_eq!(copy.store.entities().unwrap(), [ENTITY]);
}

/// A copy does not write a document another holder holds: it is refused with `log_held`, and
/// the target keeps what it held for that document.
pub fn a_copy_refuses_a_document_another_holder_holds(from: &dyn Harness, to: &dyn Harness) {
    let (origin, copy) = (Fixture::new(from), Fixture::new(to));
    let a = document("a");
    origin.create(&a, &[stored(0, 0, origin.now())]);
    copy.create(&a, &[stored(5, 5, copy.now())]);
    let before = content(&copy, &a);
    copy.lease(&a);
    let refused = origin.store.copy_to(
        copy.store.as_ref(),
        copy.leases.as_ref(),
        &LeaseHolder::new("copier"),
        None,
    );
    assert_eq!(reason(&refused), Some(LOG_HELD), "{refused:?}");
    assert_eq!(content(&copy, &a), before);

    copied(&origin, &copy, None);
    assert_same(&origin, &copy, &[&a], "under the holder's own name");
}

/// A copy that failed after it wrote a document is run again with the cursor it was given,
/// and leaves the target holding nothing the store does not hold: a document the failed copy
/// wrote, and the store removed before the copy ran again, is removed.
pub fn a_copy_run_again_after_it_failed_leaves_nothing_the_store_does_not_hold(
    from: &dyn Harness,
    to: &dyn Harness,
) {
    let (origin, copy) = (Fixture::new(from), Fixture::new(to));
    let [a, b] = ["a", "b"].map(document);
    let at_b = origin.create(&b, &[stored(0, 0, origin.now())]);
    let first = copied(&origin, &copy, None);

    let at_a = origin.create(&a, &[stored(0, 0, origin.now())]);
    origin.append(&b, &at_b, &[1]);
    let other = LeaseHolder::new("other");
    let held = copy.leases.acquire(&b, &other).unwrap().expect("a lease");
    let refused = origin.store.copy_to(
        copy.store.as_ref(),
        copy.leases.as_ref(),
        &holder(),
        Some(&first),
    );
    assert_eq!(reason(&refused), Some(LOG_HELD), "{refused:?}");
    assert_eq!(content(&copy, &a), content(&origin, &a));

    origin
        .store
        .remove(&origin.lease(&a), &at_a, &WriteId::new("remove"))
        .unwrap();
    copy.leases.release(&held).unwrap();
    copied(&origin, &copy, Some(&first));
    assert_same(&origin, &copy, &[&a, &b], "after the copy ran again");
    assert_eq!(content(&copy, &a), None);
}

/// A copy that follows a cursor brings back a document of the target that was changed or
/// removed since the copy the cursor is of, though the store holds the document as it did.
pub fn a_copy_restores_a_target_changed_since_the_copy_before(
    from: &dyn Harness,
    to: &dyn Harness,
) {
    let (origin, copy) = (Fixture::new(from), Fixture::new(to));
    let [a, b, c] = ["a", "b", "c"].map(document);
    for document in [&a, &b] {
        origin.create(document, &[stored(0, 0, origin.now())]);
    }
    let first = copied(&origin, &copy, None);

    let at = |document: &DocumentId| copy.store.head(document).unwrap().unwrap().revision;
    copy.append(&a, &at(&a), &[1]);
    copy.store
        .remove(&copy.lease(&b), &at(&b), &WriteId::new("remove"))
        .unwrap();
    copy.create(&c, &[]);
    let second = copied(&origin, &copy, Some(&first));
    assert_same(&origin, &copy, &[&a, &b, &c], "after the second copy");
    assert_eq!(content(&copy, &c), None);
    assert_eq!(copied(&origin, &copy, Some(&second)), second);
}

/// A comparison reports each document two stores hold differently and which changed it since
/// the copy between them: the store, the copy, or both. Documents the two hold alike are not
/// reported, whatever revisions they are held at. Without a cursor each difference is reported
/// as changed by both, and the reversed cursor serves the comparison the other way.
pub fn a_comparison_names_the_store_that_changed_each_document(
    from: &dyn Harness,
    to: &dyn Harness,
) {
    let (origin, copy) = (Fixture::new(from), Fixture::new(to));
    let earlier = origin.now();
    let [same, here, there, both, gone, new] =
        ["same", "here", "there", "both", "gone", "new"].map(document);
    let mut at = std::collections::BTreeMap::new();
    for document in [&same, &here, &there, &both, &gone] {
        at.insert(
            document.clone(),
            origin.create(document, &[stored(0, 0, earlier)]),
        );
    }
    let cursor = copied(&origin, &copy, None);
    let compared = |after: Option<&LogCursor>| -> Vec<(DocumentId, LogChanged)> {
        origin
            .store
            .compare(copy.store.as_ref(), after)
            .expect("a comparison")
            .into_iter()
            .map(|differing| (differing.document, differing.changed))
            .collect()
    };
    assert_eq!(compared(Some(&cursor)), []);
    assert_eq!(compared(None), []);

    let copy_head = |document: &DocumentId| copy.store.head(document).unwrap().unwrap().revision;
    origin.append(&here, &at[&here], &[1]);
    origin.append(&both, &at[&both], &[1]);
    copy.append(&there, &copy_head(&there), &[1]);
    copy.append(&both, &copy_head(&both), &[2]);
    origin
        .store
        .remove(&origin.lease(&gone), &at[&gone], &WriteId::new("remove"))
        .unwrap();
    copy.create(&new, &[stored(0, 0, earlier)]);

    let mut expected = vec![
        (both.clone(), LogChanged::Both),
        (gone.clone(), LogChanged::Store),
        (here.clone(), LogChanged::Store),
        (new.clone(), LogChanged::Copy),
        (there.clone(), LogChanged::Copy),
    ];
    assert_eq!(compared(Some(&cursor)), expected);
    for (_, changed) in &mut expected {
        *changed = LogChanged::Both;
    }
    assert_eq!(compared(None), expected);

    let back: Vec<(DocumentId, LogChanged)> = copy
        .store
        .compare(origin.store.as_ref(), Some(&cursor.reversed()))
        .unwrap()
        .into_iter()
        .map(|differing| (differing.document, differing.changed))
        .collect();
    assert_eq!(
        back,
        [
            (both, LogChanged::Both),
            (gone, LogChanged::Copy),
            (here, LogChanged::Copy),
            (new, LogChanged::Store),
            (there, LogChanged::Store),
        ]
    );
}

/// A store stands at the cursor of a copy from it until it changes a document, creates one or
/// removes one, and the copy's target stands at the reversed cursor.
pub fn a_store_stands_at_a_cursor_until_it_changes(from: &dyn Harness, to: &dyn Harness) {
    let (origin, copy) = (Fixture::new(from), Fixture::new(to));
    let earlier = origin.now();
    let [a, b] = ["a", "b"].map(document);
    assert!(origin.store.stands_at(&LogCursor::default()).unwrap());
    let at_a = origin.create(&a, &[stored(0, 0, earlier)]);
    assert!(!origin.store.stands_at(&LogCursor::default()).unwrap());
    let first = copied(&origin, &copy, None);
    assert!(origin.store.stands_at(&first).unwrap());
    assert!(copy.store.stands_at(&first.reversed()).unwrap());

    let at_a = origin.append(&a, &at_a, &[1]);
    assert!(!origin.store.stands_at(&first).unwrap());
    let second = copied(&origin, &copy, Some(&first));
    assert!(origin.store.stands_at(&second).unwrap());

    origin.create(&b, &[]);
    assert!(!origin.store.stands_at(&second).unwrap());
    let third = copied(&origin, &copy, Some(&second));
    origin
        .store
        .remove(&origin.lease(&a), &at_a, &WriteId::new("remove"))
        .unwrap();
    assert!(!origin.store.stands_at(&third).unwrap());
    assert!(copy.store.stands_at(&third.reversed()).unwrap());
}

/// A blob that a record names and a blob store lacks is reported once for its document, and a
/// blob the blob store holds for the document is not.
pub fn a_blob_a_record_names_and_a_blob_store_lacks_is_reported(
    from: &dyn Harness,
    _to: &dyn Harness,
) {
    let fixture = Fixture::new(from);
    let blobs: Box<dyn BlobStore> = Box::new(MemoryBlobStore::new(
        fixture.leases.clone(),
        super::blobs::kinds(),
    ));
    let [a, b] = ["a", "b"].map(document);
    let held = blobs.put(&fixture.lease(&a), "capture", b"held").unwrap();
    let lacked = BlobRef::new("capture", "ab".repeat(32)).unwrap();
    let records: Vec<StoredRecord> = (0..3)
        .map(|position| {
            let mut record = stored(position, 0, fixture.now());
            record.blobs = vec![lacked.clone(), held.clone()];
            record
        })
        .collect();
    fixture.create(&a, &records);
    fixture.create(&b, &records[..1]);

    let missing = |document: &DocumentId, blob: &BlobRef| BrokenBlob {
        document: document.clone(),
        fault: BlobFault::Missing(blob.clone()),
    };
    assert_eq!(
        fixture.store.blob_faults(blobs.as_ref()).unwrap(),
        [
            missing(&a, &lacked),
            missing(&b, &lacked),
            missing(&b, &held)
        ]
    );
    blobs.put(&fixture.lease(&b), "capture", b"held").unwrap();
    assert_eq!(
        fixture.store.blob_faults(blobs.as_ref()).unwrap(),
        [missing(&a, &lacked), missing(&b, &lacked)]
    );
}

/// Every change to what a store holds changes its digest: a creation, records, a head, a
/// shortening, a format, a second document and a removal. Two stores whose one document
/// differs only in its next position report different digests, and a read of the digest changes
/// nothing.
pub fn every_change_to_what_a_store_holds_changes_its_digest(from: &dyn Harness, to: &dyn Harness) {
    let (fixture, second) = (Fixture::new(from), Fixture::new(to));
    let now = fixture.now();
    let [a, b] = ["a", "b"].map(document);
    let mut digests = vec![digest(&fixture)];
    let revision = fixture.create(&a, &[stored(0, 0, now)]);
    digests.push(digest(&fixture));
    let revision = fixture.append(&a, &revision, &[1, 2]);
    digests.push(digest(&fixture));
    let headed = LogCommit {
        id: WriteId::new("head"),
        head: Some(json!("renamed")),
        records: Vec::new(),
    };
    let revision = fixture
        .store
        .commit(&fixture.lease(&a), &revision, &headed)
        .unwrap();
    digests.push(digest(&fixture));
    let revision = fixture
        .store
        .rewind(
            &fixture.lease(&a),
            &revision,
            Position::new(2),
            &commit("shorten", &[]),
        )
        .unwrap();
    digests.push(digest(&fixture));
    let (head, records) = fixture.snapshot(&a).unwrap();
    let reformatted = LogImage {
        id: WriteId::new("format"),
        format: head.format + 1,
        head: head.head,
        records,
        next: head.next,
    };
    let revision = fixture
        .store
        .replace(&fixture.lease(&a), &revision, &reformatted)
        .unwrap();
    digests.push(digest(&fixture));
    fixture.create(&b, &[]);
    digests.push(digest(&fixture));
    assert_eq!(digest(&fixture), digests[digests.len() - 1]);
    assert_eq!(
        fixture.store.head(&a).unwrap().unwrap().revision,
        revision,
        "a digest writes nothing"
    );
    fixture
        .store
        .remove(&fixture.lease(&a), &revision, &WriteId::new("remove"))
        .unwrap();
    digests.push(digest(&fixture));
    assert_eq!(
        digests.iter().collect::<HashSet<_>>().len(),
        digests.len(),
        "{digests:?}"
    );

    let beyond = LogImage {
        next: Position::new(5),
        ..image("create", Vec::new())
    };
    second.store.create(&second.lease(&b), &beyond).unwrap();
    assert_ne!(digest(&second), digest(&fixture));
}

/// A store that holds a document it cannot read reports the document as unreadable with its
/// fault, and refuses its digest and a copy with that fault. The target keeps what it held.
pub fn a_document_a_store_cannot_read_is_reported_and_never_copied(
    from: &dyn Breaker,
    to: &dyn Harness,
) {
    for kind in [
        FaultKind::Missing,
        FaultKind::Invalid,
        FaultKind::Inaccessible,
    ] {
        let (origin, copy) = (Fixture::new(from), Fixture::new(to));
        let [a, b] = ["a", "b"].map(document);
        origin.create(&a, &[stored(0, 0, origin.now())]);
        origin.create(&b, &[stored(0, 0, origin.now())]);
        let first = copied(&origin, &copy, None);
        assert_eq!(origin.store.unreadable().unwrap(), []);
        let before = digest(&copy);

        let revision = origin.store.head(&a).unwrap().unwrap().revision;
        origin.append(&a, &revision, &[1]);
        from.break_document(&b, kind);
        let unreadable = origin.store.unreadable().unwrap();
        assert_eq!(
            unreadable
                .iter()
                .map(|unreadable| (&unreadable.document, unreadable.fault.kind()))
                .collect::<Vec<_>>(),
            [(&b, kind)]
        );
        let fault = |error| LogFault::of(&error).map(|fault| fault.kind());
        assert_eq!(origin.store.digest().map_err(fault), Err(Some(kind)));
        for after in [None, Some(&first)] {
            let refused =
                origin
                    .store
                    .copy_to(copy.store.as_ref(), copy.leases.as_ref(), &holder(), after);
            assert_eq!(refused.map_err(fault), Err(Some(kind)));
        }
        assert_eq!(digest(&copy), before);
    }
}
