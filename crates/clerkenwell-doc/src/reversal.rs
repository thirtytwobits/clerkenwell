//! The reversal of an edit, made in the document as it stands.
//!
//! An edit took the document from an earlier state to a later one, and the
//! document has since become its present state. The reversal is a three-way
//! merge: the changes from the later state to the earlier, made in the
//! present state. A member the edit did not change keeps its present value. A
//! member changed since the edit merges where its storage merges concurrent
//! changes, and otherwise takes its earlier value.

use clerkenwell_schema::GeneratedCollaborationEntitySpec;
use loro::LoroDoc;
use serde_json::Value;

use crate::{update_error, CollaborationReplica, CollaborationReplicaError, REPLICA_REVISION};

/// The peers the merge's three replicas write under. The replicas are built
/// for the merge and exchange nothing with another document.
const LATER: u64 = 1;
const PRESENT: u64 = 2;
const EARLIER: u64 = 3;

/// A container the merge writes to order its replicas' operations. No plan
/// declares it, so no materialised document holds it.
const PRECEDENCE: &str = "clerkenwell:reversal:precedence";

/// What `present` holds once the changes from `later` to `earlier` are made
/// in it.
pub(crate) fn merged(
    plan: &'static GeneratedCollaborationEntitySpec,
    later: &Value,
    earlier: &Value,
    present: &Value,
) -> Result<Value, CollaborationReplicaError> {
    let base = CollaborationReplica::from_document(plan, later, LATER)?;
    let frontier = base.accepted_frontier_base64();
    let mut theirs = base.branch(&frontier, PRESENT)?;
    theirs.replace_document(present)?;
    let mut ours = base.branch(&frontier, EARLIER)?;
    follow(&ours.doc, &theirs.doc)?;
    ours.replace_document(earlier)?;
    theirs.adopt_versioned_update_base64(
        plan.schema_version,
        &ours.export_incremental_update_base64(&frontier)?,
    )?;
    theirs.materialized_document(REPLICA_REVISION)
}

/// Orders every operation `ours` writes from here after every operation
/// `theirs` holds, without making either depend on the other: where one value
/// replaces another, the later operation's value is kept.
fn follow(ours: &LoroDoc, theirs: &LoroDoc) -> Result<(), CollaborationReplicaError> {
    let written = theirs.oplog_vv().get(&PRESENT).copied().unwrap_or(0);
    if let Ok(written @ 1..) = usize::try_from(written) {
        let precedence = ours.get_text(PRECEDENCE);
        precedence
            .insert(0, &" ".repeat(written))
            .map_err(update_error)?;
        ours.commit();
    }
    Ok(())
}
