//! Copyright (c) Scott A Dixon
//!
//! A process holding the workspace composes filesystem operations and collaboration recovery
//! operations in one Clapham set.

use clapham::{Bounds, Cancellation, OAuthContext, RecordSink};
use clerkenwell_clapham::GrantHost;
use clerkenwell_events::{ActorKind, Principal};
use clerkenwell_fs_ops::{Lease, MemoryLock};
use clerkenwell_operations::{DocumentScope, Invalid, OperationsHost};
use clerkenwell_session::{AuthoringStates, Caller};
use clerkenwell_store::{CollaborationCandidate, CollaborationStores, CommitPolicy, PeerKey};
use ops_example::operator;
use serde_json::json;
use std::num::NonZeroU32;
use std::sync::Arc;
use std::time::Duration;

/// The operator, as Clerkenwell's principal.
struct Host;

impl GrantHost for Host {
    fn caller(&self, auth: &OAuthContext) -> Option<Caller> {
        let principal = Principal::new(auth.subject(), ActorKind::Human);
        Some(Caller::new(principal, None))
    }
}

impl OperationsHost for Host {
    fn validate(
        &self,
        _scope: &DocumentScope,
        _candidate: &CollaborationCandidate<'_>,
    ) -> Result<(), Invalid> {
        Ok(())
    }
}

fn authoring() -> AuthoringStates {
    let stores = CollaborationStores::new(
        &[],
        CommitPolicy {
            retained_operations: 8,
            attempts: NonZeroU32::MIN,
            backoff: Duration::ZERO,
            proposals: clerkenwell_store::ProposalPolicy::WhenHumanPresent,
        },
        PeerKey::new([7; 32]).unwrap(),
        clerkenwell_store::WallClock::new(|| std::time::UNIX_EPOCH),
    );
    AuthoringStates::new(stores, &[], |_, _| None)
}

#[tokio::test]
async fn a_process_holding_the_workspace_composes_both_pieces_operations() {
    let set = clapham::compose(
        [
            ops_example::contribution(ops_example::operations(Lease::in_process_memory(
                MemoryLock::new(),
            ))),
            clerkenwell_clapham::contribute_held(authoring(), Arc::new(Host)).unwrap(),
        ],
        Bounds::default(),
    )
    .unwrap();
    let namespaces: Vec<_> = set
        .operations()
        .filter_map(|operation| operation.name.namespace())
        .collect();
    assert!(namespaces.contains(&"filesystem"));
    assert!(namespaces.contains(&"clerkenwell"));

    let outcome = set
        .call(
            &set.all(),
            operator(),
            "filesystem.workspace.status",
            json!({}),
            RecordSink::default(),
            Cancellation::new(),
            false,
        )
        .await
        .unwrap();
    assert_eq!(outcome.result.unwrap()["holder"], "process");
}

#[test]
fn clapham_is_contributed_each_filesystem_operation_as_a_catalogue_describes_it() {
    let mut catalogue = clerkenwell_operations::Catalogue::new();
    ops_example::operations(Lease::in_process_memory(MemoryLock::new()))
        .operations(&mut catalogue)
        .unwrap();

    let contribution = ops_example::contribution(ops_example::operations(
        Lease::in_process_memory(MemoryLock::new()),
    ));

    assert_eq!(contribution.operations.len(), catalogue.entries().len());
    for ((contributed, _), entry) in contribution.operations.iter().zip(catalogue.entries()) {
        let described = entry.operation();
        assert_eq!(contributed.name.to_string(), described.name);
        assert_eq!(contributed.description, described.description);
        assert_eq!(contributed.input, described.input, "{}", described.name);
        assert_eq!(
            contributed
                .output
                .as_ref()
                .and_then(|output| output.as_object()),
            Some(&described.output),
            "{}",
            described.name
        );
        assert_eq!(contributed.scopes, std::slice::from_ref(&described.scope));
        assert_eq!(contributed.idempotent, described.idempotent);
        assert_eq!(contributed.preview, described.preview);
        assert_eq!(contributed.positional, described.positional);
        assert_eq!(contributed.locality, clapham::Locality::Workspace);
        assert_eq!(
            contributed.refusals.keys().collect::<Vec<_>>(),
            described.refusals.keys().collect::<Vec<_>>(),
            "{}",
            described.name
        );
        assert!(contributed.policies.is_empty(), "{}", described.name);
    }
}

#[tokio::test]
async fn clapham_refuses_an_upgrade_and_a_recovery_to_a_grant_without_the_admin_scope() {
    let set = clapham::compose(ops_example::contributions(), Bounds::default()).unwrap();
    let reader = OAuthContext::from_verified(
        ops_example::ISSUER,
        ops_example::AUDIENCE,
        "reader",
        [
            clerkenwell_fs_ops::operations::WORKSPACE_READ,
            clerkenwell_fs_ops::operations::JOURNALS_READ,
        ],
    );
    let all = set.all();
    let call = |name: &'static str, input: serde_json::Value| {
        set.call(
            &all,
            reader.clone(),
            name,
            input,
            RecordSink::default(),
            Cancellation::new(),
            false,
        )
    };

    for (name, input) in [
        (
            "filesystem.workspace.upgrade",
            json!({ "upgrade": ops_example::UPGRADE }),
        ),
        ("filesystem.workspace.recover", json!({})),
    ] {
        let refused = call(name, input).await.unwrap_err();
        assert_eq!(refused.code, "insufficient_scope", "{name}");
    }
    let documents = call("filesystem.workspace.documents", json!({}))
        .await
        .unwrap()
        .result
        .unwrap();
    let old = documents["documents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|document| document["path"] == "notes/old.json")
        .expect("the seeded note");
    assert_eq!(
        old["format"],
        json!({ "status": "upgradable", "upgrade": ops_example::UPGRADE }),
        "the refused upgrade changed nothing"
    );
}
