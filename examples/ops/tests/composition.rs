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
    );
    AuthoringStates::new(stores, &[], |_, _| None)
}

#[tokio::test]
async fn a_process_holding_the_workspace_composes_both_pieces_operations() {
    let set = clapham::compose(
        [
            ops_example::operations(Lease::in_process_memory(MemoryLock::new())).contribution(),
            clerkenwell_clapham::contribute_held(authoring(), Arc::new(Host)),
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
