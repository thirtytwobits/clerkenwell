mod support;

use clerkenwell_events::{ActorKind, Principal};
use clerkenwell_store::{
    testing::MemoryStorage, CollaborationCandidate, CollaborationDocumentEdit,
    CollaborationDocumentId, CollaborationService, CommitPolicy, ProposalDraft, ProposalPolicy,
    ProposalStatus, StoreError, StoreResult,
};
use serde_json::json;
use std::sync::{Barrier, Mutex};
use support::{accept, bodies, key, operator, NOTE_PLAN, PLANS, POLICY};

fn service(storage: MemoryStorage) -> CollaborationService {
    CollaborationService::new(
        storage,
        PLANS,
        POLICY,
        key(),
        clerkenwell_store::WallClock::new(|| std::time::UNIX_EPOCH),
        "notes",
    )
}

fn seeded() -> (MemoryStorage, CollaborationService, CollaborationDocumentId) {
    let storage = MemoryStorage::default();
    let s = service(storage.clone());
    let doc = CollaborationDocumentId::new("Note", "note-1");
    s.bootstrap(
        &NOTE_PLAN,
        &doc,
        &json!({"note_id":"note-1","body":"Seed","etag":""}),
        accept,
    )
    .unwrap();
    (storage, s, doc)
}

fn agent() -> Principal {
    Principal::new("assistant", ActorKind::Agent)
}

fn draft(s: &CollaborationService, doc: &CollaborationDocumentId, body: &str) -> ProposalDraft {
    let read = s.read_document(&NOTE_PLAN, doc).unwrap().unwrap();
    let mut edited = read.document;
    edited["body"] = json!(body);
    ProposalDraft {
        base_frontier_base64: read.accepted_frontier_base64,
        edited,
        intent: Some("revise note".into()),
    }
}

#[test]
fn acceptance_after_restart_commits_the_branch_and_both_principals_together() {
    let (storage, s, doc) = seeded();
    let read = s.read_document(&NOTE_PLAN, &doc).unwrap().unwrap();
    let old = draft(&s, &doc, "Seed plus a branch");
    let mut concurrent = read.document;
    concurrent["body"] = json!("Prefix Seed");
    s.edit(
        &NOTE_PLAN,
        CollaborationDocumentEdit {
            document: doc.clone(),
            actor: operator(),
            edited: concurrent,
            operation_id: "prefix".into(),
            etag: read.summary.etag,
            intent: None,
        },
        accept,
    )
    .unwrap();
    let proposed = s.propose(&doc, &agent(), old, accept).unwrap();
    assert_eq!(
        s.read_document(&NOTE_PLAN, &doc).unwrap().unwrap().document["body"],
        "Prefix Seed"
    );
    drop(s);
    let s = service(storage.clone());
    assert_eq!(s.proposal(&doc, &proposed.id).unwrap(), proposed);
    assert!(s
        .accept_proposal(&doc, &proposed.id, &agent(), accept)
        .is_err());
    assert!(s
        .accept_proposal(&doc, &proposed.id, &operator(), |_| Err(
            StoreError::invalid_request("invalid candidate")
        ))
        .is_err());
    assert_eq!(
        s.proposal(&doc, &proposed.id).unwrap().status,
        ProposalStatus::Open
    );
    let _present = s.enter_document(&doc, &operator());
    let accepted = s
        .accept_proposal(&doc, &proposed.id, &operator(), accept)
        .unwrap();
    let fresh = service(storage);
    let now = fresh.read_document(&NOTE_PLAN, &doc).unwrap().unwrap();
    assert_eq!(now.document["body"], "Prefix Seed plus a branch");
    assert_eq!(
        accepted.status,
        ProposalStatus::Accepted {
            by: operator(),
            generation: now.summary.generation
        }
    );
    assert_eq!(fresh.proposal(&doc, &proposed.id).unwrap(), accepted);
    let history = fresh
        .history(&doc, None, None, 8.try_into().unwrap())
        .unwrap();
    let event = history.records.last().unwrap();
    assert_eq!(event.actorid, agent().id);
    assert_eq!(event.data.accepted_by, Some(operator()));
    assert_eq!(event.proposalstate.as_deref(), Some("accepted"));
    assert_eq!(
        event.data.operation_id.as_deref(),
        Some(proposed.id.as_str())
    );
    assert_eq!(event.intent, proposed.intent);
}

#[test]
fn a_proposal_s_validator_is_given_the_document_the_store_holds() {
    let (_, s, doc) = seeded();
    let seen = Mutex::new(Vec::new());

    let proposed = s
        .propose(&doc, &agent(), draft(&s, &doc, "Proposed"), bodies(&seen))
        .unwrap();
    s.accept_proposal(&doc, &proposed.id, &operator(), bodies(&seen))
        .unwrap();

    assert_eq!(
        *seen.lock().unwrap(),
        [
            (Some("Seed".to_owned()), "Proposed".to_owned()),
            (Some("Seed".to_owned()), "Proposed".to_owned()),
        ]
    );
}

/// Refuses a note whose body drops any of the body the store holds.
fn keeps_the_stored_body(candidate: &CollaborationCandidate<'_>) -> StoreResult<()> {
    let body = |note: &serde_json::Value| note["body"].as_str().expect("a body").to_owned();
    match candidate.accepted.map(body) {
        Some(held) if !body(candidate.document).contains(&held) => Err(
            StoreError::invalid_request("The body drops what the store holds."),
        ),
        _ => Ok(()),
    }
}

#[test]
fn a_proposal_drafted_from_an_earlier_frontier_is_judged_merged_with_what_was_accepted_since() {
    let (_, s, doc) = seeded();
    let read = s.read_document(&NOTE_PLAN, &doc).unwrap().unwrap();
    let earlier = draft(&s, &doc, "Seed plus a branch");
    let mut concurrent = read.document;
    concurrent["body"] = json!("Prefix Seed");
    s.edit(
        &NOTE_PLAN,
        CollaborationDocumentEdit {
            document: doc.clone(),
            actor: operator(),
            edited: concurrent,
            operation_id: "prefix".into(),
            etag: read.summary.etag,
            intent: None,
        },
        accept,
    )
    .unwrap();
    let seen = Mutex::new(Vec::new());

    s.propose(&doc, &agent(), earlier.clone(), bodies(&seen))
        .unwrap();
    let proposed = s
        .propose(&doc, &agent(), earlier, keeps_the_stored_body)
        .unwrap();
    s.accept_proposal(&doc, &proposed.id, &operator(), keeps_the_stored_body)
        .unwrap();

    assert_eq!(
        *seen.lock().unwrap(),
        [(
            Some("Prefix Seed".to_owned()),
            "Prefix Seed plus a branch".to_owned()
        )]
    );
    assert_eq!(
        s.read_document(&NOTE_PLAN, &doc).unwrap().unwrap().document["body"],
        "Prefix Seed plus a branch"
    );
}

#[test]
fn rejection_and_withdrawal_are_durable_and_terminal() {
    let (storage, s, doc) = seeded();
    let create = || {
        s.propose(&doc, &agent(), draft(&s, &doc, "Proposed"), accept)
            .unwrap()
            .id
    };
    let id = create();
    assert!(s.withdraw_proposal(&doc, &id, &operator()).is_err());
    let withdrawn = s.withdraw_proposal(&doc, &id, &agent()).unwrap();
    assert_eq!(withdrawn.status, ProposalStatus::Withdrawn { by: agent() });
    assert!(s.accept_proposal(&doc, &id, &operator(), accept).is_err());
    let id = create();
    let rejected = s
        .reject_proposal(&doc, &id, &operator(), "Needs a source".into())
        .unwrap();
    assert_eq!(
        rejected.status,
        ProposalStatus::Rejected {
            by: operator(),
            reason: "Needs a source".into()
        }
    );
    assert!(s.withdraw_proposal(&doc, &id, &agent()).is_err());
    let retained = service(storage).proposals(&doc).unwrap();
    assert!(retained.contains(&withdrawn) && retained.contains(&rejected));
}

#[test]
fn competing_decisions_commit_once() {
    let (_, s, doc) = seeded();
    let id = s
        .propose(&doc, &agent(), draft(&s, &doc, "Decided"), accept)
        .unwrap()
        .id;
    let barrier = Barrier::new(2);
    std::thread::scope(|scope| {
        let acceptor = scope.spawn(|| {
            s.accept_proposal(&doc, &id, &operator(), |_| {
                barrier.wait();
                barrier.wait();
                Ok::<(), StoreError>(())
            })
        });
        barrier.wait();
        s.reject_proposal(&doc, &id, &operator(), "Superseded".into())
            .unwrap();
        barrier.wait();
        assert!(acceptor.join().unwrap().is_err());
    });
    assert_eq!(
        s.read_document(&NOTE_PLAN, &doc).unwrap().unwrap().document["body"],
        "Seed"
    );
}

#[test]
fn agent_edits_follow_document_policy_and_live_human_subscriptions() {
    let (_, s, doc) = seeded();
    let edit = |body: &str| {
        let read = s.read_document(&NOTE_PLAN, &doc).unwrap().unwrap();
        let mut edited = read.document;
        edited["body"] = json!(body);
        s.edit(
            &NOTE_PLAN,
            CollaborationDocumentEdit {
                document: doc.clone(),
                actor: agent(),
                edited,
                etag: read.summary.etag,
                intent: None,
                operation_id: body.into(),
            },
            accept,
        )
    };
    let first = s.enter_document(&doc, &operator());
    let second = s.enter_document(&doc, &operator());
    drop(first);
    assert_eq!(
        edit("Blocked").unwrap_err().data.unwrap()["code"],
        "proposal_required"
    );
    drop(second);
    edit("Allowed").unwrap();
    s.set_proposal_policy(&doc, ProposalPolicy::AgentsMustPropose)
        .unwrap();
    assert!(edit("Requires review").is_err());
    s.set_proposal_policy(&doc, ProposalPolicy::Direct).unwrap();
    let _human = s.enter_document(&doc, &operator());
    edit("Direct").unwrap();
}

#[test]
fn a_document_starts_with_the_proposal_policy_of_the_service_that_creates_it() {
    let storage = MemoryStorage::default();
    let direct = CommitPolicy {
        proposals: ProposalPolicy::Direct,
        ..POLICY
    };
    let s = CollaborationService::new(
        storage.clone(),
        PLANS,
        direct,
        key(),
        clerkenwell_store::WallClock::new(|| std::time::UNIX_EPOCH),
        "notes",
    );
    let doc = CollaborationDocumentId::new("Note", "note-1");
    let seed = json!({"note_id":"note-1","body":"Seed","etag":""});
    s.bootstrap(&NOTE_PLAN, &doc, &seed, accept).unwrap();
    let edit = |s: &CollaborationService, body: &str| {
        let read = s.read_document(&NOTE_PLAN, &doc).unwrap().unwrap();
        let mut edited = read.document;
        edited["body"] = json!(body);
        let edit = CollaborationDocumentEdit {
            document: doc.clone(),
            actor: agent(),
            edited,
            etag: read.summary.etag,
            intent: None,
            operation_id: body.into(),
        };
        s.edit(&NOTE_PLAN, edit, accept)
    };

    let _human = s.enter_document(&doc, &operator());
    edit(&s, "Direct").unwrap();

    // The document keeps the policy it started with under a service of another policy.
    let other = service(storage);
    let _present = other.enter_document(&doc, &operator());
    edit(&other, "Still direct").unwrap();

    // A document's own policy replaces the policy the document started with.
    s.set_proposal_policy(&doc, ProposalPolicy::WhenHumanPresent)
        .unwrap();
    let refused = edit(&s, "Blocked").unwrap_err();
    assert_eq!(refused.data.unwrap()["code"], "proposal_required");
}

#[test]
fn a_writer_override_requires_review_and_acceptance_preserves_the_field_conflict_policy() {
    use clerkenwell_schema::{
        GeneratedCollaborationConflict as Conflict, GeneratedCollaborationEntitySpec,
        GeneratedCollaborationFieldSpec, GeneratedWriterConflict, GeneratedWriterPolicy,
    };
    static FIELDS: &[GeneratedCollaborationFieldSpec] = &[
        NOTE_PLAN.fields[0],
        GeneratedCollaborationFieldSpec {
            conflict: Conflict::Explicit,
            writers: &[GeneratedWriterConflict {
                kind: ActorKind::Agent,
                conflict: GeneratedWriterPolicy::Propose,
            }],
            ..NOTE_PLAN.fields[1]
        },
        NOTE_PLAN.fields[2],
    ];
    static PLAN: GeneratedCollaborationEntitySpec = GeneratedCollaborationEntitySpec {
        fields: FIELDS,
        ..NOTE_PLAN
    };
    static REVIEW_PLANS: &[GeneratedCollaborationEntitySpec] = &[PLAN];
    let s = CollaborationService::new(
        MemoryStorage::default(),
        REVIEW_PLANS,
        POLICY,
        key(),
        clerkenwell_store::WallClock::new(|| std::time::UNIX_EPOCH),
        "notes",
    );
    let doc = CollaborationDocumentId::new("Note", "note-1");
    s.bootstrap(
        &PLAN,
        &doc,
        &json!({"note_id":"note-1","body":"Initial","etag":""}),
        accept,
    )
    .unwrap();
    let read = s.read_document(&PLAN, &doc).unwrap().unwrap();
    let edit = |body: &str, actor: Principal| {
        let mut edited = read.document.clone();
        edited["body"] = json!(body);
        CollaborationDocumentEdit {
            document: doc.clone(),
            operation_id: body.into(),
            edited,
            etag: read.summary.etag.clone(),
            actor,
            intent: None,
        }
    };
    let refused = s.edit(&PLAN, edit("Draft", agent()), accept).unwrap_err();
    assert_eq!(refused.data.as_ref().unwrap()["code"], "proposal_required");
    let make = |body: &str| {
        s.propose(
            &doc,
            &agent(),
            ProposalDraft {
                base_frontier_base64: read.accepted_frontier_base64.clone(),
                edited: edit(body, agent()).edited,
                intent: None,
            },
            accept,
        )
        .unwrap()
    };
    let first = make("First");
    let second = make("Second");
    s.accept_proposal(&doc, &first.id, &operator(), accept)
        .unwrap();
    let refused = s
        .accept_proposal(&doc, &second.id, &operator(), accept)
        .unwrap_err();
    assert_eq!(refused.data.unwrap()["conflict_paths"], json!(["body"]));
    assert_eq!(
        s.proposal(&doc, &second.id).unwrap().status,
        ProposalStatus::Open
    );
}

#[tokio::test(start_paused = true)]
async fn the_proposals_projection_observes_changes_after_its_snapshot_and_ends_at_recreation() {
    use std::time::Duration;
    let (_, s, doc) = seeded();
    let mut watch = s.watch_proposals(&doc).unwrap();
    assert!(watch.snapshot().is_empty());
    let open = s
        .propose(&doc, &agent(), draft(&s, &doc, "Suggested"), accept)
        .unwrap();
    let timeout = Duration::from_secs(3);
    assert_eq!(
        tokio::time::timeout(timeout, watch.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap(),
        std::slice::from_ref(&open)
    );
    let rejected = s
        .reject_proposal(&doc, &open.id, &operator(), "Already fixed".into())
        .unwrap();
    assert_eq!(
        tokio::time::timeout(timeout, watch.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap(),
        std::slice::from_ref(&rejected)
    );
    s.delete(&operator(), &doc).unwrap();
    s.bootstrap(
        &NOTE_PLAN,
        &doc,
        &json!({"note_id":"note-1","body":"Different history","etag":""}),
        accept,
    )
    .unwrap();
    assert!(tokio::time::timeout(timeout, watch.next())
        .await
        .unwrap()
        .unwrap()
        .is_none());
    assert!(s.proposals(&doc).unwrap().is_empty());
    assert!(s
        .accept_proposal(&doc, &open.id, &operator(), accept)
        .is_err());
}

#[test]
fn an_open_proposal_remains_reviewable_after_the_authority_rotates_its_peer_key() {
    let (storage, s, doc) = seeded();
    let proposed = s
        .propose(&doc, &agent(), draft(&s, &doc, "Survived restart"), accept)
        .unwrap();
    s.set_proposal_policy(&doc, ProposalPolicy::AgentsMustPropose)
        .unwrap();
    drop(s);
    let service = CollaborationService::new(
        storage,
        PLANS,
        POLICY,
        clerkenwell_store::PeerKey::new([8; 32]).unwrap(),
        clerkenwell_store::WallClock::new(|| std::time::UNIX_EPOCH),
        "notes",
    );
    let read = service.read_document(&NOTE_PLAN, &doc).unwrap().unwrap();
    let edit = CollaborationDocumentEdit {
        document: doc.clone(),
        operation_id: "direct".into(),
        edited: draft(&service, &doc, "Direct").edited,
        etag: read.summary.etag,
        actor: agent(),
        intent: None,
    };
    assert_eq!(
        service
            .edit(&NOTE_PLAN, edit, accept)
            .unwrap_err()
            .data
            .unwrap()["code"],
        "proposal_required"
    );
    service
        .accept_proposal(&doc, &proposed.id, &operator(), accept)
        .unwrap();
    assert_eq!(
        service
            .read_document(&NOTE_PLAN, &doc)
            .unwrap()
            .unwrap()
            .document["body"],
        "Survived restart"
    );
}

#[test]
fn an_unrelated_edit_cannot_claim_the_operation_id_of_an_open_proposal() {
    let (_, s, doc) = seeded();
    let proposed = s
        .propose(&doc, &agent(), draft(&s, &doc, "Suggestion"), accept)
        .unwrap();
    let read = s.read_document(&NOTE_PLAN, &doc).unwrap().unwrap();
    let edit = CollaborationDocumentEdit {
        document: doc.clone(),
        operation_id: proposed.id.clone(),
        edited: draft(&s, &doc, "Unrelated").edited,
        etag: read.summary.etag,
        actor: operator(),
        intent: None,
    };
    assert_eq!(
        s.edit(&NOTE_PLAN, edit, accept).unwrap_err().data.unwrap()["code"],
        "collaboration_operation_id_collision"
    );
    s.accept_proposal(&doc, &proposed.id, &operator(), accept)
        .unwrap();
    assert_eq!(
        s.read_document(&NOTE_PLAN, &doc).unwrap().unwrap().document["body"],
        "Suggestion"
    );
}
