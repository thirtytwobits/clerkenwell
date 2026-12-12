//! A replica reads the version an update reaches, and exports the operations
//! a peer holding a version lacks, and the operations between two of its
//! frontiers.

mod support;

use std::collections::BTreeMap;

use clerkenwell_doc::{CollaborationReplica, CollaborationReplicaError};
use serde_json::json;
use support::*;

#[test]
fn an_update_reaches_a_counter_for_each_peer_it_holds_operations_of() {
    let created = seed(NOTE, &wire_document(NOTE));
    let update = created.export_update_base64().expect("export");

    let version = CollaborationReplica::version_of_update(&update).expect("version");

    assert_eq!(
        version.keys().copied().collect::<Vec<_>>(),
        CollaborationReplica::peers_in_update(&update).expect("peers")
    );
    assert!(version.values().all(|counter| *counter > 0));
}

#[test]
fn an_edit_advances_the_counter_of_the_peer_that_wrote_it() {
    let created = seed(NOTE, &wire_document(NOTE));
    let before =
        CollaborationReplica::version_of_update(&created.export_update_base64().expect("export"))
            .expect("version");
    let mut edited = hydrate(NOTE, &created.export_update_base64().expect("export"));
    let writer = peer();
    edited.set_peer(writer).expect("peer");
    edited
        .replace_document(&with(&wire_document(NOTE), "/title", json!("Renamed")))
        .expect("edit");

    let after =
        CollaborationReplica::version_of_update(&edited.export_update_base64().expect("export"))
            .expect("version");

    assert!(after.get(&writer).is_some_and(|counter| *counter > 0));
    assert!(before
        .iter()
        .all(|(peer, counter)| after.get(peer) == Some(counter)));
}

#[test]
fn an_export_since_a_version_brings_a_replica_at_that_version_up_to_date() {
    let created = seed(NOTE, &wire_document(NOTE));
    let held = created.export_update_base64().expect("export");
    let version = CollaborationReplica::version_of_update(&held).expect("version");
    let mut behind = hydrate(NOTE, &held);
    let mut ahead = hydrate(NOTE, &held);
    ahead.set_peer(peer()).expect("peer");
    ahead
        .replace_document(&with(&wire_document(NOTE), "/title", json!("Renamed")))
        .expect("edit");

    let lacking = ahead
        .export_update_since_version_base64(&version)
        .expect("export since");

    assert!(CollaborationReplica::version_of_update(&lacking)
        .expect("version")
        .keys()
        .all(|peer| !version.contains_key(peer)));
    behind
        .adopt_versioned_update_base64(NOTE.schema_version, &lacking)
        .expect("adopt");
    assert_eq!(read(&behind), read(&ahead));
}

#[test]
fn an_export_since_a_version_naming_unseen_peers_holds_what_the_replica_has_beyond_it() {
    let created = seed(NOTE, &wire_document(NOTE));
    let held = created.export_update_base64().expect("export");
    let mut version = CollaborationReplica::version_of_update(&held).expect("version");
    let behind = hydrate(NOTE, &held);
    let mut ahead = hydrate(NOTE, &held);
    ahead.set_peer(peer()).expect("peer");
    ahead
        .replace_document(&with(&wire_document(NOTE), "/title", json!("Renamed")))
        .expect("edit");
    let unseen = u64::MAX >> 1;
    version.insert(unseen, 40);

    let lacking = ahead
        .export_update_since_version_base64(&version)
        .expect("export since");

    let mut behind = behind;
    behind
        .adopt_versioned_update_base64(NOTE.schema_version, &lacking)
        .expect("adopt");
    assert_eq!(read(&behind), read(&ahead));
}

#[test]
fn an_export_since_a_counter_no_operation_reaches_is_refused() {
    let created = seed(NOTE, &wire_document(NOTE));
    let version = BTreeMap::from([(peer(), u64::MAX)]);

    let refused = created
        .export_update_since_version_base64(&version)
        .expect_err("a counter beyond any operation");

    assert!(matches!(
        refused,
        CollaborationReplicaError::InvalidVersion { .. }
    ));
}

// The operations a replica holds between two of its frontiers bring a
// replica at the first frontier to the second, and hold no operation from
// before the first. Two edits are made under two peers, so the export's
// peers show which edit's operations it holds.
#[test]
fn an_export_between_two_frontiers_holds_the_changes_from_one_to_the_other() {
    let mut replica = seed(NOTE, &wire_document(NOTE));
    let (first, second) = (peer(), peer());
    replica.set_peer(first).expect("peer");
    replica
        .replace_document(&with(&wire_document(NOTE), "/title", json!("Renamed")))
        .expect("edit");
    let before = replica.accepted_frontier_base64();
    let mut behind = hydrate(NOTE, &replica.export_update_base64().expect("export"));
    replica.set_peer(second).expect("peer");
    replica
        .replace_document(&with(
            &wire_document(NOTE),
            "/title",
            json!("Renamed again"),
        ))
        .expect("edit");
    let after = replica.accepted_frontier_base64();

    let between = replica
        .export_update_between_base64(&before, &after)
        .expect("export between");

    assert_eq!(
        CollaborationReplica::peers_in_update(&between).expect("peers"),
        vec![second]
    );
    behind
        .adopt_versioned_update_base64(NOTE.schema_version, &between)
        .expect("adopt");
    assert_eq!(read(&behind), read(&replica));
}

// A frontier the replica holds no operation of is refused.
#[test]
fn an_export_between_frontiers_refuses_one_the_replica_does_not_hold() {
    let created = seed(NOTE, &wire_document(NOTE));
    let unknown = seed(NOTE, &wire_document(NOTE)).accepted_frontier_base64();

    let refused = created
        .export_update_between_base64(&unknown, &created.accepted_frontier_base64())
        .expect_err("an unknown frontier");

    assert!(matches!(
        refused,
        CollaborationReplicaError::UnknownFrontier
    ));
}
