//! A store reports a digest of its state: one value that two stores report
//! exactly when they hold the same envelopes. A service keeps the digest as
//! its store changes, and computes it from storage on demand.

mod support;

use std::collections::HashSet;
use std::num::NonZeroUsize;

use clerkenwell_events::{ActorKind, Principal};
use clerkenwell_store::testing::MemoryStorage;
use clerkenwell_store::{CollaborationService, ProposalDraft, StoreDigest};
use serde_json::{json, Value};
use support::{
    accept, create, edit, key, note, open, operator, rewrite, Renamed, NOTE_PLAN, PLANS, POLICY,
};

/// The digest `service` keeps, which the test requires to be of the end of
/// the store's change log: a read of the log after the digest's cursor is
/// answered, and with no entry.
fn kept(service: &CollaborationService) -> String {
    let StoreDigest { digest, cursor } = service.digest().expect("a digest");
    let later = service.change_log(Some(&cursor), NonZeroUsize::MAX);
    assert_eq!(later.expect("a position in the log"), []);
    digest
}

/// Opens a proposal to set the body of the note `resource_id`, and returns
/// the proposal's id.
fn propose(service: &CollaborationService, resource_id: &str, body: &str) -> String {
    let document = note(resource_id);
    let read = service
        .read_document(&NOTE_PLAN, &document)
        .unwrap()
        .expect("the note");
    let mut edited = read.document;
    edited["body"] = json!(body);
    let draft = ProposalDraft {
        base_frontier_base64: read.accepted_frontier_base64,
        edited,
        intent: None,
    };
    let proposer = Principal::new("assistant", ActorKind::Agent);
    service
        .propose(&document, &proposer, draft, accept)
        .expect("a proposal")
        .id
}

/// Every change to what a store holds changes its digest: a creation, a
/// commit, a proposal opened and withdrawn, a deletion, a creation over a
/// deleted document, and the reset of an unreadable envelope. The digest a
/// service reports is of the position of the log's last entry.
///
/// The test takes the digest the service keeps after each change, the empty
/// store's among them, and requires every one to differ from every other.
#[test]
fn every_change_to_what_a_store_holds_changes_its_digest() {
    let storage = MemoryStorage::default();
    let service = open(&storage);
    let proposer = Principal::new("assistant", ActorKind::Agent);
    let mut digests = vec![service.digest().expect("a digest").digest];
    let mut changed = |what: &str| {
        let digest = kept(&service);
        assert!(
            !digests.contains(&digest),
            "{what} left the digest as it was"
        );
        digests.push(digest);
    };

    create(&service, "a");
    changed("a creation");
    edit(&service, "a", "first", "First.");
    changed("a commit");
    create(&service, "b");
    changed("a second creation");
    let proposal = propose(&service, "a", "Proposed.");
    changed("a proposal");
    service
        .withdraw_proposal(&note("a"), &proposal, &proposer)
        .expect("withdraw");
    changed("a withdrawal");
    service.delete(&operator(), &note("b")).expect("delete");
    changed("a deletion");
    create(&service, "b");
    changed("a creation over a deleted document");
    rewrite(&storage, "a", |_| b"damaged".to_vec());
    service.reset(&operator(), &note("a")).expect("reset");
    changed("a reset");

    assert_eq!(digests.iter().collect::<HashSet<_>>().len(), digests.len());
}

/// The digest a service keeps is the digest computed from its storage: after
/// each change made through the service, after changes made through another
/// service over the same storage, and when a service built later, as the
/// service of a restarted process is, first reports it.
#[test]
fn the_digest_a_service_keeps_is_the_digest_computed_from_its_storage() {
    let storage = MemoryStorage::default();
    let service = open(&storage);
    let agrees = |service: &CollaborationService, when: &str| {
        let computed = service.digest_of_storage().expect("a digest from storage");
        assert_eq!(kept(service), computed, "{when}");
        computed
    };

    agrees(&service, "an empty store");
    create(&service, "a");
    agrees(&service, "after a creation");
    for turn in 0..5 {
        edit(
            &service,
            "a",
            &format!("a-{turn}"),
            &format!("Turn {turn}."),
        );
        create(&service, &format!("n-{turn}"));
    }
    agrees(&service, "after commits and creations");
    service.delete(&operator(), &note("n-0")).expect("delete");
    propose(&service, "a", "Proposed.");
    agrees(&service, "after a deletion and a proposal");

    let elsewhere = open(&storage);
    edit(
        &elsewhere,
        "a",
        "elsewhere",
        "Written through another service.",
    );
    create(&elsewhere, "z");
    let before = agrees(&service, "after changes through another service");

    let restarted = open(&storage);
    assert_eq!(agrees(&restarted, "after a restart"), before);
}

/// A service that last reported its digest many changes ago reports the
/// digest of the log's end, which is the digest computed from its storage.
///
/// The store takes 600 changes between two reports, more than a service
/// reads from the log at once.
#[test]
fn a_service_brings_its_digest_up_over_many_changes() {
    let storage = MemoryStorage::default();
    let service = open(&storage);
    create(&service, "a");
    kept(&service);

    for turn in 0..300 {
        create(&service, &format!("n-{turn}"));
        edit(
            &service,
            "a",
            &format!("a-{turn}"),
            &format!("Turn {turn}."),
        );
    }

    let computed = service.digest_of_storage().expect("a digest from storage");
    assert_eq!(kept(&service), computed);
}

/// A store and its copy report the same digest, whatever the storage that
/// keeps each names its sources and versions, and two stores that hold
/// different documents report different digests.
#[test]
fn a_store_and_its_copy_report_the_same_digest() {
    let origin = MemoryStorage::default();
    let service = open(&origin);
    create(&service, "a");
    edit(&service, "a", "first", "First.");
    create(&service, "b");
    service.delete(&operator(), &note("b")).expect("delete");
    propose(&service, "a", "Proposed.");

    let copy = Renamed(MemoryStorage::default());
    let reached = service.copy_to(&copy, None).expect("a copy");
    let copied = CollaborationService::new(
        copy.clone(),
        PLANS,
        POLICY,
        key(),
        clerkenwell_store::WallClock::new(|| std::time::UNIX_EPOCH),
        "notes",
    );
    let digest = kept(&service);
    assert_eq!(copied.digest().expect("a digest").digest, digest);
    assert_eq!(copied.digest_of_storage().expect("a digest"), digest);

    edit(&service, "a", "second", "Second.");
    assert_ne!(kept(&service), digest);
    assert_eq!(copied.digest_of_storage().expect("a digest"), digest);
    service.copy_to(&copy, Some(&reached)).expect("a copy");
    assert_eq!(copied.digest().expect("a digest").digest, kept(&service));
}

/// A stored envelope changed outside the service changes the digest computed
/// from storage, though the envelope still holds the same document.
///
/// The envelope is written again as the same JSON, indented.
#[test]
fn an_envelope_changed_outside_the_service_changes_the_digest_computed_from_storage() {
    let storage = MemoryStorage::default();
    let service = open(&storage);
    create(&service, "a");
    let digest = service.digest_of_storage().expect("a digest");
    let read = service.read_document(&NOTE_PLAN, &note("a")).unwrap();

    rewrite(&storage, "a", |bytes| {
        let envelope: Value = serde_json::from_slice(bytes).unwrap();
        serde_json::to_vec_pretty(&envelope).unwrap()
    });

    let restarted = open(&storage);
    assert_eq!(
        restarted.read_document(&NOTE_PLAN, &note("a")).unwrap(),
        read
    );
    assert_ne!(restarted.digest_of_storage().expect("a digest"), digest);
}

/// A digest reports an envelope that does not name its document, and gives
/// no digest of the rest: the digest computed from storage, the digest a
/// service keeps by following the change log, and the first digest of a
/// service built later.
///
/// The service reports its digest before the envelope is damaged, so its
/// next report reads the damaged envelope because the change log names it.
#[test]
fn an_envelope_that_names_no_document_is_reported() {
    let storage = MemoryStorage::default();
    let service = open(&storage);
    create(&service, "a");
    create(&service, "b");
    service.digest().expect("a digest");

    rewrite(&storage, "a", |_| b"damaged".to_vec());

    let refusals = [
        service.digest_of_storage().map(|_| ()),
        service.digest().map(|_| ()),
        open(&storage).digest().map(|_| ()),
    ];
    for refused in refusals {
        let refusal = refused.expect_err("a damaged envelope is reported");
        let code = refusal.data.as_ref().and_then(|data| data["code"].as_str());
        assert_eq!(code, Some("collaboration_state_corrupt"), "{refusal:?}");
    }
}
