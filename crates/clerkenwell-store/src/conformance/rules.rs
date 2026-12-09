//! Each rule of the storage port's contract, as a test an adapter runs through
//! [`collaboration_storage_conformance!`](crate::collaboration_storage_conformance).

use super::{digest, note, recovery, refusal, task, Fixture, Harness, NOTE, NO_VERSION, TASK};
use crate::{
    CollaborationAuditQuery, CollaborationAuditRecord, CollaborationDocumentId, StoredEnvelope,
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

/// A port that was given nothing keeps no envelope and no audit record.
pub fn a_port_given_nothing_keeps_nothing(harness: &dyn Harness) {
    let fixture = Fixture::new(harness);
    assert!(fixture.sources(NOTE).is_empty());
    assert!(fixture.kept(&note("a")).is_none());
    assert!(fixture.audit().is_empty());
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
        .compare_and_swap(&document, None, b"first")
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
        port.compare_and_swap(&document, Some(NO_VERSION), b"lost")
            .unwrap(),
        None,
        "a swap over a version where nothing is stored"
    );
    assert!(fixture.kept(&document).is_none());

    let first = port
        .compare_and_swap(&document, None, b"first")
        .unwrap()
        .expect("a swap over nothing is kept where nothing is");
    for stale in [None, Some(NO_VERSION)] {
        assert_eq!(
            port.compare_and_swap(&document, stale, b"lost").unwrap(),
            None,
            "a swap over {stale:?}"
        );
        assert_eq!(fixture.kept(&document), envelope(&first, b"first"));
    }

    let second = port
        .compare_and_swap(&document, Some(&first), b"second")
        .unwrap()
        .expect("a swap over the stored version is kept");
    assert_eq!(fixture.kept(&document), envelope(&second, b"second"));

    assert_eq!(
        port.compare_and_swap(&document, Some(&first), b"lost")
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
        port.compare_and_swap(&document, Some(&second), b"lost")
            .unwrap(),
        None,
        "a swap over a removed version"
    );
    assert!(fixture.kept(&document).is_none());
    let third = port
        .compare_and_swap(&document, None, b"third")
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
        port.compare_and_swap(&document, Some(&first), b"lost")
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
            port.history_block(document, digest(block)).unwrap(),
            block,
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

/// Reading a history block that was never staged is an error, on a port that
/// keeps no block and on one that keeps others.
pub fn a_history_block_never_staged_is_an_error(harness: &dyn Harness) {
    let fixture = Fixture::new(harness);
    let port = &fixture.port;
    let document = note("a");
    let missing = digest(b"never staged");
    assert!(port.history_block(&document, missing).is_err());
    port.stage_history(&document, digest(b"staged"), b"staged")
        .unwrap();
    assert!(port.history_block(&document, missing).is_err());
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
    assert!(
        port.history_block(&document, wrong).is_err(),
        "a refused block is not kept"
    );

    port.stage_history(&document, digest(b"block"), b"block")
        .unwrap();
    assert!(port
        .stage_history(&document, digest(b"block"), b"changed")
        .is_err());
    assert_eq!(
        port.history_block(&document, digest(b"block")).unwrap(),
        b"block"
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

/// `source`, `sources`, `read`, `stamp`, `history_block` and `audit` change
/// nothing, whether what they are asked for is kept or not: every envelope,
/// history block, piece of evidence and audit record reads afterwards as it
/// did before, and a document that was only read has no envelope.
pub fn reads_change_nothing(harness: &dyn Harness) {
    let fixture = Fixture::new(harness);
    let port = &fixture.port;
    let documents = [note("a"), note("b"), task("a")];
    let absent = note("absent");
    for document in &documents {
        fixture.write(document, document.resource_id.as_bytes());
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
        assert!(port
            .history_block(&absent, digest(b"never staged"))
            .is_err());
        port.audit(&CollaborationAuditQuery {
            document: Some(absent.clone()),
            actor_id: Some("ada".into()),
            from_unix_ms: Some(5),
            until_unix_ms: Some(50),
        })
        .unwrap();
    }
    assert_eq!(state(), before);
}
