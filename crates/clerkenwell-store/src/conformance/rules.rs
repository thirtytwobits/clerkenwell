//! Each rule of the storage port's contract, as a test an adapter runs through
//! [`collaboration_storage_conformance!`](crate::collaboration_storage_conformance).

use super::{
    digest, logged, note, position, recovery, refusal, task, Fixture, Harness, NOTE, NO_VERSION,
    TASK,
};
use crate::{
    CollaborationAuditQuery, CollaborationAuditRecord, CollaborationDocumentId, EnvelopeWrite,
    LoggedChange, StoredEnvelope,
};
use std::collections::{BTreeSet, HashMap};
use std::sync::Barrier;

fn envelope(version: &str, bytes: &[u8]) -> Option<StoredEnvelope> {
    Some(StoredEnvelope {
        version: version.to_owned(),
        bytes: bytes.to_vec(),
    })
}

/// `sources` without `source`, in the order given.
fn without(sources: &[String], source: &str) -> Vec<String> {
    sources
        .iter()
        .filter(|named| *named != source)
        .cloned()
        .collect()
}

/// A port that was given nothing keeps no envelope and no audit record, and
/// its change log holds no entry.
pub fn a_port_given_nothing_keeps_nothing(harness: &dyn Harness) {
    let fixture = Fixture::new(harness);
    assert!(fixture.sources(NOTE).is_empty());
    assert!(fixture.kept(&note("a")).is_none());
    assert!(fixture.audit().is_empty());
    assert!(fixture.log().is_empty());
}

/// An envelope is read at the source the port names for its document, as the
/// bytes its swap kept under the version its swap gave. A document's source
/// is the same before and after its envelope is written.
pub fn an_envelope_is_read_at_the_source_the_port_names_for_its_document(harness: &dyn Harness) {
    let fixture = Fixture::new(harness);
    let document = note("a");
    let source = fixture.port.source(&document);
    let version = fixture
        .port
        .compare_and_swap(&document, None, b"first", &[])
        .unwrap()
        .expect("a swap over nothing is kept where nothing is");
    assert_eq!(fixture.port.source(&document), source);
    assert_eq!(
        fixture.port.read(&source).unwrap(),
        envelope(&version, b"first")
    );
}

/// `sources` names each envelope an entity has, once, as `source` names it,
/// and names no envelope of another entity or one that was removed.
pub fn sources_names_each_stored_envelope_of_an_entity_once(harness: &dyn Harness) {
    let fixture = Fixture::new(harness);
    let notes = [note("b"), note("a"), note("c")];
    for document in &notes {
        fixture.write(document, document.resource_id.as_bytes());
    }
    fixture.write(&task("a"), b"task");
    let named = |documents: &[CollaborationDocumentId]| -> BTreeSet<String> {
        documents
            .iter()
            .map(|document| fixture.port.source(document))
            .collect()
    };

    let sources = fixture.sources(NOTE);
    assert_eq!(sources.len(), notes.len(), "each envelope is named once");
    assert_eq!(sources.into_iter().collect::<BTreeSet<_>>(), named(&notes));
    assert_eq!(fixture.sources(TASK), vec![fixture.port.source(&task("a"))]);
    assert!(
        fixture.sources("Board").is_empty(),
        "an entity with no envelope has no sources"
    );

    fixture.remove(&notes[0]);
    assert_eq!(
        fixture.sources(NOTE).into_iter().collect::<BTreeSet<_>>(),
        named(&notes[1..])
    );
}

/// The sources an entity keeps stay in one order: two listings agree, and a
/// source keeps its place among the others when an envelope is replaced,
/// written or removed.
pub fn sources_keep_their_order_as_envelopes_come_and_go(harness: &dyn Harness) {
    let fixture = Fixture::new(harness);
    for resource in ["d", "b", "e", "a"] {
        fixture.write(&note(resource), resource.as_bytes());
    }
    let first = fixture.sources(NOTE);
    assert_eq!(fixture.sources(NOTE), first);

    fixture.write(&note("b"), b"replaced");
    assert_eq!(fixture.sources(NOTE), first);

    fixture.write(&note("c"), b"c");
    let grown = fixture.sources(NOTE);
    assert_eq!(without(&grown, &fixture.port.source(&note("c"))), first);

    fixture.remove(&note("d"));
    assert_eq!(
        fixture.sources(NOTE),
        without(&grown, &fixture.port.source(&note("d")))
    );
}

/// Documents whose resource ids differ are kept apart, whatever the ids hold:
/// separators, dots, spaces, letters outside ASCII, or the letters of another
/// id in another case. A resource id names a document of its own under each
/// entity.
pub fn documents_are_kept_apart_whatever_their_resource_ids_hold(harness: &dyn Harness) {
    let fixture = Fixture::new(harness);
    let resources = [
        "a", "A", "a/b", "a\\b", "a b", "a.b", "..", "a:b", "é", "a%2Fb",
    ];
    for (index, resource) in resources.iter().enumerate() {
        fixture.write(&note(resource), &[index as u8]);
    }
    for (index, resource) in resources.iter().enumerate() {
        assert_eq!(
            fixture.kept(&note(resource)).map(|kept| kept.bytes),
            Some(vec![index as u8]),
            "the envelope of {resource:?}"
        );
        assert!(
            fixture.kept(&task(resource)).is_none(),
            "{resource:?} under another entity"
        );
    }
    assert_eq!(
        fixture
            .sources(NOTE)
            .into_iter()
            .collect::<BTreeSet<_>>()
            .len(),
        resources.len()
    );
}

/// A port keeps an envelope's bytes as given: none, every byte value, and
/// more than a buffer of them.
pub fn bytes_are_kept_as_given(harness: &dyn Harness) {
    let fixture = Fixture::new(harness);
    let document = note("a");
    let every: Vec<u8> = (0..=u8::MAX).collect();
    let long: Vec<u8> = (0..200_000u32).map(|index| (index % 251) as u8).collect();
    for bytes in [&[][..], &every, &long] {
        let version = fixture.write(&document, bytes);
        assert_eq!(fixture.kept(&document), envelope(&version, bytes));
        assert_eq!(
            fixture.sources(NOTE),
            vec![fixture.port.source(&document)],
            "an envelope of {} bytes is an envelope",
            bytes.len()
        );
    }
}

/// A swap keeps its bytes only when the version it expects is the one stored,
/// and nothing when it expects nothing. A refused swap changes nothing.
pub fn a_swap_keeps_bytes_only_over_the_version_the_writer_read(harness: &dyn Harness) {
    let fixture = Fixture::new(harness);
    let port = &fixture.port;
    let document = note("a");

    assert_eq!(
        port.compare_and_swap(&document, Some(NO_VERSION), b"lost", &[])
            .unwrap(),
        None,
        "a swap over a version where nothing is stored"
    );
    assert!(fixture.kept(&document).is_none());

    let first = port
        .compare_and_swap(&document, None, b"first", &[])
        .unwrap()
        .expect("a swap over nothing is kept where nothing is");
    for stale in [None, Some(NO_VERSION)] {
        assert_eq!(
            port.compare_and_swap(&document, stale, b"lost", &[])
                .unwrap(),
            None,
            "a swap over {stale:?}"
        );
        assert_eq!(fixture.kept(&document), envelope(&first, b"first"));
    }

    let second = port
        .compare_and_swap(&document, Some(&first), b"second", &[])
        .unwrap()
        .expect("a swap over the stored version is kept");
    assert_eq!(fixture.kept(&document), envelope(&second, b"second"));

    assert_eq!(
        port.compare_and_swap(&document, Some(&first), b"lost", &[])
            .unwrap(),
        None,
        "a swap over the version another swap replaced"
    );
    assert_eq!(fixture.kept(&document), envelope(&second, b"second"));
}

/// A removal removes the envelope only when the version it expects is the one
/// stored. A refused removal changes nothing, a swap over a removed version
/// is refused, and a swap over nothing keeps the document again.
pub fn a_removal_takes_only_the_version_the_writer_read(harness: &dyn Harness) {
    let fixture = Fixture::new(harness);
    let port = &fixture.port;
    let document = note("a");

    assert!(
        !port.compare_and_remove(&document, NO_VERSION).unwrap(),
        "a removal where nothing is stored"
    );
    let first = fixture.write(&document, b"first");
    let second = fixture.write(&document, b"second");
    for stale in [first.as_str(), NO_VERSION] {
        assert!(
            !port.compare_and_remove(&document, stale).unwrap(),
            "a removal of {stale:?}"
        );
        assert_eq!(fixture.kept(&document), envelope(&second, b"second"));
    }

    assert!(port.compare_and_remove(&document, &second).unwrap());
    assert!(fixture.kept(&document).is_none());
    assert!(fixture.sources(NOTE).is_empty());
    assert!(
        !port.compare_and_remove(&document, &second).unwrap(),
        "a removal of what is gone"
    );

    assert_eq!(
        port.compare_and_swap(&document, Some(&second), b"lost", &[])
            .unwrap(),
        None,
        "a swap over a removed version"
    );
    assert!(fixture.kept(&document).is_none());
    let third = port
        .compare_and_swap(&document, None, b"third", &[])
        .unwrap()
        .expect("a swap over nothing is kept after a removal");
    assert_eq!(fixture.kept(&document), envelope(&third, b"third"));
}

/// A version names one run of bytes of its document: a swap that changes the
/// bytes gives a version no other bytes of the document were given, across
/// replacement, removal and creation.
pub fn a_version_is_never_given_to_other_bytes_of_its_document(harness: &dyn Harness) {
    let fixture = Fixture::new(harness);
    let document = note("a");
    let mut given: HashMap<String, &[u8]> = HashMap::new();
    for _ in 0..3 {
        for bytes in [&b"one"[..], b"two", b"one", b"three"] {
            let version = fixture.write(&document, bytes);
            let named = *given.entry(version.clone()).or_insert(bytes);
            assert_eq!(named, bytes, "version {version:?} names two envelopes");
        }
        fixture.remove(&document);
    }
}

/// A swap or removal, kept or refused, changes no envelope but its
/// document's: not one of the same entity, and not one of the same resource
/// id under another entity.
pub fn a_write_changes_only_its_document(harness: &dyn Harness) {
    let fixture = Fixture::new(harness);
    let port = &fixture.port;
    let document = note("a");
    let others = [note("b"), task("a")];
    let kept: Vec<_> = others
        .iter()
        .map(|other| {
            let bytes = format!("{}/{}", other.entity, other.resource_id);
            envelope(&fixture.write(other, bytes.as_bytes()), bytes.as_bytes())
        })
        .collect();
    let unchanged = |after: &str| {
        for (other, kept) in others.iter().zip(&kept) {
            assert_eq!(&fixture.kept(other), kept, "{other:?} after {after}");
        }
    };

    let first = fixture.write(&document, b"first");
    unchanged("a first swap");
    let second = fixture.write(&document, b"second");
    unchanged("a second swap");
    assert_eq!(
        port.compare_and_swap(&document, Some(&first), b"lost", &[])
            .unwrap(),
        None
    );
    unchanged("a refused swap");
    assert!(!port.compare_and_remove(&document, &first).unwrap());
    unchanged("a refused removal");
    assert!(port.compare_and_remove(&document, &second).unwrap());
    unchanged("a removal");
}

/// Of the swaps several writers make at once over one version, one is kept
/// and the rest are refused, when the writers create the document and when
/// they replace it. The envelope then read is the kept swap's, under the
/// version that swap was given.
///
/// Each round starts its writers together from a barrier. The rule holds
/// however the writers are scheduled.
pub fn of_swaps_racing_over_one_version_one_is_kept(harness: &dyn Harness) {
    const WRITERS: usize = 8;
    let fixture = Fixture::new(harness);
    let port = &*fixture.port;
    let document = &note("a");
    for round in ["creating", "replacing"] {
        let expected = fixture.kept(document).map(|kept| kept.version);
        let expected = expected.as_deref();
        let barrier = &Barrier::new(WRITERS);
        let outcomes: Vec<Option<String>> = std::thread::scope(|scope| {
            let writers: Vec<_> = (0..WRITERS)
                .map(|writer| {
                    scope.spawn(move || {
                        barrier.wait();
                        port.compare_and_swap(
                            document,
                            expected,
                            format!("{round} {writer}").as_bytes(),
                            &[],
                        )
                        .unwrap()
                    })
                })
                .collect();
            writers
                .into_iter()
                .map(|writer| writer.join().expect("a writer"))
                .collect()
        });
        let kept: Vec<(usize, &String)> = outcomes
            .iter()
            .enumerate()
            .filter_map(|(writer, version)| Some((writer, version.as_ref()?)))
            .collect();
        let [(writer, version)] = kept[..] else {
            panic!("{round}: one swap is kept, not {outcomes:?}");
        };
        assert_eq!(
            fixture.kept(document),
            envelope(version, format!("{round} {writer}").as_bytes())
        );
    }
}

/// A stamp the port gives for a source is never one it gave while the source
/// kept other bytes, or kept none: across replacement, removal and creation,
/// two stamps that are equal were taken over the same bytes. A port that
/// gives no stamp passes.
pub fn a_stamp_is_never_given_again_for_other_bytes(harness: &dyn Harness) {
    let fixture = Fixture::new(harness);
    let document = note("a");
    let source = fixture.port.source(&document);
    let mut given: HashMap<String, Option<&[u8]>> = HashMap::new();
    let mut take = |kept: Option<&'static [u8]>| {
        for _ in 0..2 {
            if let Some(stamp) = fixture.port.stamp(&source).unwrap() {
                let vouched = *given.entry(stamp.clone()).or_insert(kept);
                assert_eq!(vouched, kept, "stamp {stamp:?} vouches for two envelopes");
            }
        }
    };
    take(None);
    for _ in 0..3 {
        for bytes in [&b"one"[..], b"two", b"one", b"three"] {
            fixture.write(&document, bytes);
            take(Some(bytes));
        }
        fixture.remove(&document);
        take(None);
    }
}

/// A history block staged for a document is read for that document by its
/// digest, the SHA-256 of its bytes: before the document has an envelope, as
/// its envelope is replaced, when the block is staged again, and when another
/// document stages the same block. A block is no envelope.
pub fn a_staged_history_block_is_read_by_its_digest(harness: &dyn Harness) {
    let fixture = Fixture::new(harness);
    let port = &fixture.port;
    let (document, other) = (note("a"), task("a"));
    let blocks = [&b"block one"[..], b"block two", b"block three"];
    let read = |document: &CollaborationDocumentId, block: &[u8], when: &str| {
        assert_eq!(
            port.history_block(document, digest(block))
                .unwrap()
                .as_deref(),
            Some(block),
            "{when}"
        );
    };

    for block in blocks {
        port.stage_history(&document, digest(block), block).unwrap();
        read(&document, block, "once staged");
    }
    assert!(fixture.sources(NOTE).is_empty());
    assert!(fixture.kept(&document).is_none());

    port.stage_history(&document, digest(blocks[0]), blocks[0])
        .unwrap();
    port.stage_history(&other, digest(blocks[0]), blocks[0])
        .unwrap();
    fixture.write(&document, b"head");
    fixture.write(&document, b"next head");
    for block in blocks {
        read(&document, block, "after later writes");
    }
    read(&other, blocks[0], "staged for another document");
}

/// A history block that was never staged reads as none, on a port that keeps
/// no block and on one that keeps others.
pub fn a_history_block_never_staged_reads_as_none(harness: &dyn Harness) {
    let fixture = Fixture::new(harness);
    let port = &fixture.port;
    let document = note("a");
    let missing = digest(b"never staged");
    assert_eq!(port.history_block(&document, missing).unwrap(), None);
    port.stage_history(&document, digest(b"staged"), b"staged")
        .unwrap();
    assert_eq!(port.history_block(&document, missing).unwrap(), None);
}

/// A history block is refused when its digest is not the SHA-256 of its
/// bytes, and nothing is then kept under that digest. A staged block stays as
/// staged: other bytes offered under its digest are refused.
pub fn a_history_block_whose_bytes_are_not_its_digests_is_refused(harness: &dyn Harness) {
    let fixture = Fixture::new(harness);
    let port = &fixture.port;
    let document = note("a");

    let wrong = digest(b"other bytes");
    assert!(port.stage_history(&document, wrong, b"block").is_err());
    assert_eq!(
        port.history_block(&document, wrong).unwrap(),
        None,
        "a refused block is not kept"
    );

    port.stage_history(&document, digest(b"block"), b"block")
        .unwrap();
    assert!(port
        .stage_history(&document, digest(b"block"), b"changed")
        .is_err());
    assert_eq!(
        port.history_block(&document, digest(b"block")).unwrap(),
        Some(b"block".to_vec())
    );
}

/// Evidence is kept where `preserve` says, apart from the envelopes: for a
/// document with no envelope and for one with, preserving leaves the envelope
/// and the entity's sources as they were, and the evidence outlives the
/// envelope's removal.
pub fn preserved_evidence_is_kept_apart_from_the_envelopes(harness: &dyn Harness) {
    let fixture = Fixture::new(harness);
    let port = &fixture.port;
    let document = note("a");

    let orphan = port
        .preserve(&document, "quarantine", b"unreadable")
        .unwrap();
    assert_eq!(
        fixture.evidence(&orphan).as_deref(),
        Some(&b"unreadable"[..])
    );
    assert!(fixture.kept(&document).is_none());
    assert!(fixture.sources(NOTE).is_empty());

    let version = fixture.write(&document, b"envelope");
    let place = port.preserve(&document, "repair", b"evidence").unwrap();
    assert_eq!(fixture.evidence(&place).as_deref(), Some(&b"evidence"[..]));
    assert_eq!(fixture.kept(&document), envelope(&version, b"envelope"));
    assert_eq!(fixture.sources(NOTE), vec![port.source(&document)]);

    fixture.remove(&document);
    assert_eq!(
        fixture.evidence(&orphan).as_deref(),
        Some(&b"unreadable"[..])
    );
    assert_eq!(fixture.evidence(&place).as_deref(), Some(&b"evidence"[..]));
}

/// Each preservation is kept at a place of its own, under one label or
/// several and with the same bytes or others. A label names evidence and
/// chooses no place: one that reads as a path is kept like any other.
pub fn evidence_preserved_twice_is_kept_twice(harness: &dyn Harness) {
    let fixture = Fixture::new(harness);
    let document = note("a");
    let preserved = [
        ("quarantine", &b"one"[..]),
        ("quarantine", b"one"),
        ("quarantine", b"two"),
        ("repair", b"one"),
        ("../../outside", b"three"),
    ];
    let places: Vec<String> = preserved
        .iter()
        .map(|(label, bytes)| fixture.port.preserve(&document, label, bytes).unwrap())
        .collect();
    assert_eq!(
        places.iter().collect::<BTreeSet<_>>().len(),
        places.len(),
        "each preservation has a place of its own: {places:?}"
    );
    for (place, (label, bytes)) in places.iter().zip(preserved) {
        assert_eq!(
            fixture.evidence(place).as_deref(),
            Some(bytes),
            "the evidence under {label:?}"
        );
    }
    assert!(fixture.kept(&document).is_none());
    assert!(fixture.sources(NOTE).is_empty());
}

/// The audit answers its records whole and in the order they were appended,
/// which is oldest first: recoveries and refusals, of several principals and
/// documents, some recorded at one moment.
pub fn audit_records_are_answered_as_appended_oldest_first(harness: &dyn Harness) {
    let fixture = Fixture::new(harness);
    let records = [
        recovery("ada", &note("a"), 10),
        refusal("bob", &note("b"), 10),
        refusal("ada", &task("a"), 20),
        recovery("bob", &note("a"), 30),
    ];
    for (appended, record) in records.iter().enumerate() {
        fixture.port.append_audit(record).unwrap();
        assert_eq!(fixture.audit(), records[..=appended]);
    }
}

/// A query answers the records it selects, in the order they were appended:
/// those of its document, by its actor, from its lower bound and before its
/// upper bound, and all of them when it names none.
pub fn an_audit_query_answers_the_records_it_selects(harness: &dyn Harness) {
    let fixture = Fixture::new(harness);
    let records = [
        recovery("ada", &note("a"), 10),
        refusal("bob", &note("a"), 20),
        recovery("ada", &task("a"), 20),
        refusal("ada", &note("b"), 30),
        recovery("bob", &note("a"), 40),
    ];
    for record in &records {
        fixture.port.append_audit(record).unwrap();
    }
    let query = CollaborationAuditQuery::default;
    let selections: [(&str, CollaborationAuditQuery, &[usize]); 9] = [
        ("every record", query(), &[0, 1, 2, 3, 4]),
        (
            "a document",
            CollaborationAuditQuery {
                document: Some(note("a")),
                ..query()
            },
            &[0, 1, 4],
        ),
        (
            "the same resource id under another entity",
            CollaborationAuditQuery {
                document: Some(task("a")),
                ..query()
            },
            &[2],
        ),
        (
            "an actor",
            CollaborationAuditQuery {
                actor_id: Some("ada".into()),
                ..query()
            },
            &[0, 2, 3],
        ),
        (
            "from a moment, which it includes",
            CollaborationAuditQuery {
                from_unix_ms: Some(20),
                ..query()
            },
            &[1, 2, 3, 4],
        ),
        (
            "until a moment, which it excludes",
            CollaborationAuditQuery {
                until_unix_ms: Some(20),
                ..query()
            },
            &[0],
        ),
        (
            "between two moments",
            CollaborationAuditQuery {
                from_unix_ms: Some(20),
                until_unix_ms: Some(40),
                ..query()
            },
            &[1, 2, 3],
        ),
        (
            "a document, an actor and a span",
            CollaborationAuditQuery {
                document: Some(note("a")),
                actor_id: Some("bob".into()),
                from_unix_ms: Some(20),
                until_unix_ms: Some(41),
            },
            &[1, 4],
        ),
        (
            "a document nothing was recorded of",
            CollaborationAuditQuery {
                document: Some(note("c")),
                ..query()
            },
            &[],
        ),
    ];
    for (selection, query, selected) in selections {
        let selected: Vec<CollaborationAuditRecord> = selected
            .iter()
            .map(|index| records[*index].clone())
            .collect();
        assert_eq!(fixture.port.audit(&query).unwrap(), selected, "{selection}");
    }
}

/// The audit keeps the records of a document whose envelope is removed, and
/// of a document that never had one.
pub fn audit_records_outlive_the_envelope_they_are_about(harness: &dyn Harness) {
    let fixture = Fixture::new(harness);
    let records = [
        recovery("ada", &note("a"), 10),
        refusal("bob", &note("never written"), 20),
    ];
    fixture.write(&note("a"), b"envelope");
    for record in &records {
        fixture.port.append_audit(record).unwrap();
    }
    fixture.remove(&note("a"));
    assert_eq!(fixture.audit(), records);
}

/// A discard drops the records from before its cutoff, says how many it
/// dropped, and keeps those from the cutoff on in their order. The audit
/// takes records after a discard, including one that left it empty.
pub fn discarding_audit_records_keeps_those_from_the_cutoff_on(harness: &dyn Harness) {
    let fixture = Fixture::new(harness);
    let port = &fixture.port;
    assert_eq!(port.discard_audit_before(100).unwrap(), 0);

    let records = [
        recovery("ada", &note("a"), 10),
        refusal("bob", &note("a"), 20),
        recovery("ada", &note("b"), 20),
        refusal("ada", &note("a"), 30),
    ];
    for record in &records {
        port.append_audit(record).unwrap();
    }
    assert_eq!(port.discard_audit_before(20).unwrap(), 1);
    assert_eq!(fixture.audit(), records[1..]);
    assert_eq!(port.discard_audit_before(20).unwrap(), 0);
    assert_eq!(fixture.audit(), records[1..]);

    let later = recovery("bob", &note("b"), 40);
    port.append_audit(&later).unwrap();
    let mut kept = records[1..].to_vec();
    kept.push(later.clone());
    assert_eq!(fixture.audit(), kept);

    assert_eq!(port.discard_audit_before(41).unwrap(), kept.len());
    assert!(fixture.audit().is_empty());
    port.append_audit(&later).unwrap();
    assert_eq!(fixture.audit(), [later]);
}

/// A kept swap appends one entry to the change log for each change it names,
/// in the order it names them, and a swap that names none appends one entry
/// that names no position. Each entry names the swap's document. The first
/// entry's sequence is 1 and each later entry's is one more than the entry's
/// before it, whichever documents the entries are of.
pub fn a_kept_swap_logs_each_change_it_names_in_order(harness: &dyn Harness) {
    let fixture = Fixture::new(harness);
    let (document, other) = (note("a"), task("a"));

    fixture.write_logging(&document, b"first", &[position("one", 1)]);
    let mut log = vec![logged(1, &document, Some(position("one", 1)))];
    assert_eq!(fixture.log(), log);

    fixture.write_logging(
        &document,
        b"second",
        &[position("one", 2), position("two", 1)],
    );
    log.push(logged(2, &document, Some(position("one", 2))));
    log.push(logged(3, &document, Some(position("two", 1))));
    assert_eq!(fixture.log(), log);

    fixture.write(&document, b"third");
    log.push(logged(4, &document, None));
    assert_eq!(fixture.log(), log, "a swap that names no change");

    // Another document's changes may name the positions this one's did.
    fixture.write_logging(&other, b"first", &[position("one", 1)]);
    log.push(logged(5, &other, Some(position("one", 1))));
    fixture.write_logging(&document, b"fourth", &[position("two", 2)]);
    log.push(logged(6, &document, Some(position("two", 2))));
    assert_eq!(fixture.log(), log);
}

/// A write of several envelopes keeps, replaces and removes each of them,
/// and answers the version each envelope it keeps was given and none for the
/// one it removes. A write whose every document stands at the version its
/// part expects is kept whole.
pub fn a_write_of_several_envelopes_makes_each_of_its_writes(harness: &dyn Harness) {
    let fixture = Fixture::new(harness);
    let (replaced, made, removed) = (note("a"), note("b"), task("a"));
    let first = fixture.write(&replaced, b"first");
    let held = fixture.write(&removed, b"held");

    let versions = fixture
        .port
        .compare_and_write(&[
            EnvelopeWrite::Keep {
                history: &[],
                document: &replaced,
                expected: Some(&first),
                bytes: b"second",
                changes: &[],
            },
            EnvelopeWrite::Keep {
                history: &[],
                document: &made,
                expected: None,
                bytes: b"made",
                changes: &[],
            },
            EnvelopeWrite::Remove {
                document: &removed,
                expected: &held,
            },
        ])
        .unwrap()
        .expect("a write over the versions just read is kept");
    let [Some(second), Some(made_at), None] = versions.as_slice() else {
        panic!("a version for each envelope kept and none for the one removed: {versions:?}");
    };
    assert_eq!(fixture.kept(&replaced), envelope(second, b"second"));
    assert_eq!(fixture.kept(&made), envelope(made_at, b"made"));
    assert_eq!(fixture.kept(&removed), None);
}

/// A write of several envelopes changes none of them, and logs nothing, when
/// any of its documents does not stand at the version its part expects:
/// whichever part is stale, and whether it keeps or removes.
pub fn a_write_of_several_envelopes_with_a_stale_part_changes_nothing(harness: &dyn Harness) {
    let fixture = Fixture::new(harness);
    let (stale, current, absent) = (note("a"), note("b"), task("a"));
    let first = fixture.write(&stale, b"first");
    fixture.write(&stale, b"second");
    let held = fixture.write(&current, b"held");
    let log = fixture.log();
    let before =
        |fixture: &Fixture<'_>| [&stale, &current, &absent].map(|document| fixture.kept(document));
    let kept = before(&fixture);

    let stale_keep = EnvelopeWrite::Keep {
        history: &[],
        document: &stale,
        expected: Some(&first),
        bytes: b"lost",
        changes: &[],
    };
    let current_keep = EnvelopeWrite::Keep {
        history: &[],
        document: &current,
        expected: Some(&held),
        bytes: b"lost",
        changes: &[position("one", 1)],
    };
    let absent_keep = EnvelopeWrite::Keep {
        history: &[],
        document: &absent,
        expected: None,
        bytes: b"lost",
        changes: &[],
    };
    let current_removal = EnvelopeWrite::Remove {
        document: &current,
        expected: &held,
    };
    let stale_removal = EnvelopeWrite::Remove {
        document: &stale,
        expected: &first,
    };
    for writes in [
        vec![stale_keep, current_keep, absent_keep],
        vec![absent_keep, current_keep, stale_keep],
        vec![current_removal, stale_keep],
        vec![absent_keep, stale_removal],
    ] {
        assert_eq!(fixture.port.compare_and_write(&writes).unwrap(), None);
        assert_eq!(before(&fixture), kept, "no envelope changed");
        assert_eq!(fixture.log(), log, "nothing was logged");
    }
}

/// A kept write of several envelopes logs the entries of each of its parts,
/// in the order of its parts, after the entries already logged: the entry of
/// each change a part that keeps names, one that names no position for a part
/// that names none, and one that names no position for a removal.
pub fn a_kept_write_of_several_envelopes_logs_its_parts_in_order(harness: &dyn Harness) {
    let fixture = Fixture::new(harness);
    let (first, second, third) = (note("a"), task("a"), note("b"));
    fixture.write_logging(&first, b"first", &[position("one", 1)]);
    let removed = fixture.write(&third, b"removed");

    fixture
        .port
        .compare_and_write(&[
            EnvelopeWrite::Keep {
                history: &[],
                document: &second,
                expected: None,
                bytes: b"made",
                changes: &[position("two", 1), position("two", 2)],
            },
            EnvelopeWrite::Remove {
                document: &third,
                expected: &removed,
            },
            EnvelopeWrite::Keep {
                history: &[],
                document: &first,
                expected: fixture.kept(&first).map(|kept| kept.version).as_deref(),
                bytes: b"second",
                changes: &[],
            },
        ])
        .unwrap()
        .expect("a write over the versions just read is kept");
    assert_eq!(
        fixture.log(),
        vec![
            logged(1, &first, Some(position("one", 1))),
            logged(2, &third, None),
            logged(3, &second, Some(position("two", 1))),
            logged(4, &second, Some(position("two", 2))),
            logged(5, &third, None),
            logged(6, &first, None),
        ]
    );
}

/// A swap that is not kept appends nothing to the change log: one over a
/// version where nothing is stored, one over nothing where an envelope is
/// stored, and one over a version another swap replaced.
pub fn a_swap_that_is_not_kept_logs_nothing(harness: &dyn Harness) {
    let fixture = Fixture::new(harness);
    let port = &fixture.port;
    let document = note("a");
    let lost = [position("one", 9)];

    assert_eq!(
        port.compare_and_swap(&document, Some(NO_VERSION), b"lost", &lost)
            .unwrap(),
        None
    );
    assert!(fixture.log().is_empty());

    let first = fixture.write_logging(&document, b"first", &[position("one", 1)]);
    fixture.write_logging(&document, b"second", &[position("one", 2)]);
    let log = fixture.log();
    for stale in [None, Some(first.as_str()), Some(NO_VERSION)] {
        assert_eq!(
            port.compare_and_swap(&document, stale, b"lost", &lost)
                .unwrap(),
            None,
            "a swap over {stale:?}"
        );
        assert_eq!(fixture.log(), log, "after a swap over {stale:?}");
    }
}

/// A removal appends one entry to the change log, which names its document
/// and no position, and a removal that removes nothing appends none. The log
/// keeps the entries of a document whose envelope is removed, and takes the
/// entries of the document when it is written again.
pub fn a_removal_logs_an_entry_that_names_its_document_and_no_position(harness: &dyn Harness) {
    let fixture = Fixture::new(harness);
    let port = &fixture.port;
    let document = note("a");

    assert!(!port.compare_and_remove(&document, NO_VERSION).unwrap());
    assert!(
        fixture.log().is_empty(),
        "a removal where nothing is stored"
    );

    let first = fixture.write_logging(&document, b"first", &[position("one", 1)]);
    let second = fixture.write_logging(&document, b"second", &[position("one", 2)]);
    let mut log = vec![
        logged(1, &document, Some(position("one", 1))),
        logged(2, &document, Some(position("one", 2))),
    ];
    for stale in [first.as_str(), NO_VERSION] {
        assert!(!port.compare_and_remove(&document, stale).unwrap());
        assert_eq!(fixture.log(), log, "after a removal of {stale:?}");
    }

    assert!(port.compare_and_remove(&document, &second).unwrap());
    log.push(logged(3, &document, None));
    assert_eq!(fixture.log(), log);
    assert!(!port.compare_and_remove(&document, &second).unwrap());
    assert_eq!(fixture.log(), log, "after a removal of what is gone");

    fixture.write_logging(&document, b"again", &[position("two", 1)]);
    log.push(logged(4, &document, Some(position("two", 1))));
    fixture.remove(&document);
    log.push(logged(5, &document, None));
    assert_eq!(fixture.log(), log);
}

/// A read of the change log answers the entries whose sequence is greater
/// than the one it names, oldest first, and no more of them than its limit:
/// from before the first entry, from each entry, from the last entry and from
/// past it, under limits of none, fewer than remain, as many and more.
pub fn the_change_log_is_read_after_a_sequence_up_to_a_limit(harness: &dyn Harness) {
    let fixture = Fixture::new(harness);
    let (document, other) = (note("a"), task("a"));
    fixture.write_logging(&document, b"one", &[position("one", 1)]);
    fixture.write_logging(&other, b"one", &[position("one", 1), position("one", 2)]);
    fixture.write_logging(&document, b"two", &[position("one", 2)]);
    fixture.remove(&other);
    fixture.write(&other, b"two");
    fixture.write_logging(
        &document,
        b"three",
        &[position("one", 3), position("two", 1)],
    );
    let log = fixture.log();
    assert_eq!(log.len(), 8);

    for after in 0..log.len() + 3 {
        for limit in [0, 1, 2, log.len(), log.len() + 5, usize::MAX] {
            let expected: Vec<LoggedChange> = log.iter().skip(after).take(limit).cloned().collect();
            assert_eq!(
                fixture.port.change_log(after as u64, limit).unwrap(),
                expected,
                "after {after}, up to {limit}"
            );
        }
    }
    assert!(
        fixture
            .port
            .change_log(u64::MAX, usize::MAX)
            .unwrap()
            .is_empty(),
        "after the greatest sequence"
    );
}

/// When several writers write at once, the change log holds one entry for
/// each change of each swap the port kept and none for a swap it refused,
/// under sequences that run from 1 with none missing. The entries of one
/// document stand in the order its swaps were kept.
///
/// Each writer writes a document of its own, and all of them replace one
/// shared document, whose envelope counts the swaps kept over it: a writer
/// reads the count, and swaps in the next over the version it read, logging
/// the count it writes as a generation. A swap is kept only over the count
/// before it, so the shared document's entries must count up from 1. The
/// writers start together from a barrier, and the rule holds however they
/// are scheduled.
pub fn writers_at_once_log_an_entry_for_each_write_the_port_keeps(harness: &dyn Harness) {
    const WRITERS: usize = 4;
    const OWN: u64 = 12;
    const SHARED: u64 = 24;
    let fixture = Fixture::new(harness);
    let port = &*fixture.port;
    let shared = &task("shared");
    let barrier = &Barrier::new(WRITERS);
    std::thread::scope(|scope| {
        for writer in 0..WRITERS {
            scope.spawn(move || {
                let own = note(&format!("writer {writer}"));
                let mut version = None;
                barrier.wait();
                for generation in 1..=OWN {
                    version = port
                        .compare_and_swap(
                            &own,
                            version.as_deref(),
                            &generation.to_le_bytes(),
                            &[position("own", generation)],
                        )
                        .unwrap();
                    assert!(version.is_some(), "a swap no other writer contends for");
                    let kept = port.read(&port.source(shared)).unwrap();
                    let count = kept.as_ref().map_or(0, |kept| {
                        u64::from_le_bytes(kept.bytes[..].try_into().expect("a count"))
                    });
                    if count < SHARED {
                        port.compare_and_swap(
                            shared,
                            kept.as_ref().map(|kept| kept.version.as_str()),
                            &(count + 1).to_le_bytes(),
                            &[position("shared", count + 1)],
                        )
                        .unwrap();
                    }
                }
            });
        }
    });

    let log = fixture.log();
    assert_eq!(
        log.iter().map(|entry| entry.sequence).collect::<Vec<_>>(),
        (1..=log.len() as u64).collect::<Vec<_>>()
    );
    let generations = |document: &CollaborationDocumentId| -> Vec<u64> {
        log.iter()
            .filter(|entry| entry.document == *document)
            .map(|entry| entry.position.as_ref().expect("a swap's entry").generation)
            .collect()
    };
    let count = fixture.kept(shared).map_or(0, |kept| {
        u64::from_le_bytes(kept.bytes[..].try_into().expect("a count"))
    });
    assert_eq!(generations(shared), (1..=count).collect::<Vec<_>>());
    for writer in 0..WRITERS {
        assert_eq!(
            generations(&note(&format!("writer {writer}"))),
            (1..=OWN).collect::<Vec<_>>(),
            "writer {writer}"
        );
    }
    assert_eq!(log.len() as u64, WRITERS as u64 * OWN + count);
}

/// `entities` names each entity the port keeps an envelope of, once, and no
/// entity whose envelopes were all removed.
pub fn entities_names_each_entity_the_port_keeps_an_envelope_of(harness: &dyn Harness) {
    let fixture = Fixture::new(harness);
    let entities = || -> BTreeSet<String> {
        let named = fixture.port.entities().unwrap();
        let once: BTreeSet<String> = named.iter().cloned().collect();
        assert_eq!(once.len(), named.len(), "{named:?}");
        once
    };
    assert!(entities().is_empty());

    for document in [note("a"), note("b"), task("a")] {
        fixture.write(&document, b"kept");
    }
    assert_eq!(entities(), [NOTE, TASK].map(String::from).into());

    fixture.remove(&task("a"));
    assert_eq!(entities(), [NOTE].map(String::from).into());
}

/// Settling a document changes nothing the port holds, whether the port
/// keeps an envelope for the document, has removed one or never kept one:
/// every envelope and every change log entry reads afterwards as it did
/// before.
pub fn settling_a_document_changes_nothing_the_port_holds(harness: &dyn Harness) {
    let fixture = Fixture::new(harness);
    let (kept, removed, absent) = (note("kept"), note("removed"), note("absent"));
    fixture.write_logging(&kept, b"kept", &[position("one", 1)]);
    fixture.write(&removed, b"removed");
    fixture.remove(&removed);
    let documents = [kept, removed, absent];
    let state = || {
        (
            fixture.sources(NOTE),
            documents.clone().map(|document| fixture.kept(&document)),
            fixture.log(),
        )
    };
    let before = state();

    for document in &documents {
        fixture.port.settle(document).unwrap();
    }

    assert_eq!(state(), before);
}

/// `source`, `sources`, `read`, `stamp`, `history_block`, `audit` and
/// `change_log` change nothing, whether what they are asked for is kept or
/// not: every envelope, history block, piece of evidence, audit record and
/// change log entry reads afterwards as it did before, and a document that
/// was only read has no envelope.
pub fn reads_change_nothing(harness: &dyn Harness) {
    let fixture = Fixture::new(harness);
    let port = &fixture.port;
    let documents = [note("a"), note("b"), task("a")];
    let absent = note("absent");
    for document in &documents {
        fixture.write_logging(
            document,
            document.resource_id.as_bytes(),
            &[position("one", 1)],
        );
    }
    port.stage_history(&documents[0], digest(b"block"), b"block")
        .unwrap();
    let place = port
        .preserve(&documents[0], "quarantine", b"evidence")
        .unwrap();
    port.append_audit(&recovery("ada", &documents[0], 10))
        .unwrap();
    port.append_audit(&refusal("bob", &absent, 20)).unwrap();

    let state = || {
        (
            [NOTE, TASK, "Board"].map(|entity| fixture.sources(entity)),
            documents.clone().map(|document| fixture.kept(&document)),
            fixture.kept(&absent),
            port.history_block(&documents[0], digest(b"block")).unwrap(),
            fixture.evidence(&place),
            fixture.audit(),
            fixture.log(),
        )
    };
    let before = state();
    for _ in 0..3 {
        for document in documents.iter().chain([&absent]) {
            let source = port.source(document);
            port.read(&source).unwrap();
            port.stamp(&source).unwrap();
        }
        for entity in [NOTE, TASK, "Board"] {
            port.sources(entity).unwrap();
        }
        port.history_block(&documents[0], digest(b"block")).unwrap();
        port.history_block(&absent, digest(b"never staged"))
            .unwrap();
        port.audit(&CollaborationAuditQuery {
            document: Some(absent.clone()),
            actor_id: Some("ada".into()),
            from_unix_ms: Some(5),
            until_unix_ms: Some(50),
        })
        .unwrap();
        for (after, limit) in [(0, 2), (1, usize::MAX), (9, 1)] {
            port.change_log(after, limit).unwrap();
        }
    }
    assert_eq!(state(), before);
}

/// Batch reads preserve request order and repetitions, including absent documents.
pub fn a_batch_keeps_history_with_its_heads(harness: &dyn Harness) {
    let fixture = Fixture::new(harness);
    let (a, b, c) = (note("a"), task("b"), note("missing"));
    let left = [(digest(b"left"), b"left".to_vec())];
    let right = [(digest(b"right"), b"right".to_vec())];
    let port = &fixture.port;
    port.compare_and_write(&[
        EnvelopeWrite::Keep {
            document: &a,
            expected: None,
            bytes: b"A",
            changes: &[],
            history: &left,
        },
        EnvelopeWrite::Keep {
            document: &b,
            expected: None,
            bytes: b"B",
            changes: &[],
            history: &right,
        },
    ])
    .unwrap()
    .expect("both heads");
    let sources = [&b, &c, &a, &b].map(|doc| port.source(doc));
    assert_eq!(
        port.read_many(&sources).unwrap(),
        [fixture.kept(&b), None, fixture.kept(&a), fixture.kept(&b)]
    );
    assert_eq!(
        port.history_blocks(&[(&b, right[0].0), (&a, left[0].0), (&b, right[0].0)])
            .unwrap(),
        [b"right".to_vec(), b"left".to_vec(), b"right".to_vec()]
    );
    assert!(port
        .history_blocks(&[(&b, right[0].0), (&a, digest(b"missing"))])
        .is_err());
}

/// A late conflict or a bad digest leaves every head, log entry and block untouched.
pub fn a_refused_batch_stages_no_history(harness: &dyn Harness) {
    let fixture = Fixture::new(harness);
    let (a, b) = (note("a"), task("b"));
    let v = fixture.write(&b, b"old");
    let before = fixture.log();
    let left = [(digest(b"left"), b"left".to_vec())];
    for invalid in [false, true] {
        let right = [(
            digest(b"right"),
            if invalid {
                b"wrong".to_vec()
            } else {
                b"right".to_vec()
            },
        )];
        let result = fixture.port.compare_and_write(&[
            EnvelopeWrite::Keep {
                document: &a,
                expected: None,
                bytes: b"A",
                changes: &[],
                history: &left,
            },
            EnvelopeWrite::Keep {
                document: &b,
                expected: invalid.then_some(v.as_str()),
                bytes: b"B",
                changes: &[],
                history: &right,
            },
        ]);
        if invalid {
            assert!(result.is_err());
        } else {
            assert!(result.unwrap().is_none());
        }
        assert_eq!(fixture.kept(&a), None);
        assert_eq!(fixture.kept(&b), envelope(&v, b"old"));
        assert_eq!(fixture.log(), before);
        assert_eq!(fixture.port.history_block(&a, left[0].0).unwrap(), None);
        assert_eq!(fixture.port.history_block(&b, right[0].0).unwrap(), None);
    }
}
