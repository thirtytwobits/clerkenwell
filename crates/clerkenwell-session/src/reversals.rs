//! A principal's reversal of journalled changes, as one authorised request.
//!
//! One request names the changes of a group, which may be of several
//! documents in several stores. The changes are reversed newest first, each
//! by a reversal of its own: a change whose reversal is refused leaves the
//! others reversed, and the result reports what became of each.

use std::collections::BTreeMap;

use clerkenwell_events::{ChangeCursor, Principal};
use clerkenwell_store::{
    CollaborationCandidate, CollaborationDocumentId, CollaborationRevert, CollaborationService,
    StoreError,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

pub const REVERT: &str = "document.revert";

/// A journalled change, and the parameters that choose the store keeping its
/// document.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RevertTarget {
    pub change: ChangeCursor,
    /// The parameters that choose the store keeping the change's document,
    /// where its entity declares any.
    #[serde(default)]
    pub store: BTreeMap<String, String>,
}

impl RevertTarget {
    /// The document the change is of.
    pub fn document(&self) -> CollaborationDocumentId {
        CollaborationDocumentId::new(&self.change.entity, &self.change.resource_id)
    }
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RevertRequest {
    /// The changes to reverse, in the order they were made.
    pub changes: Vec<RevertTarget>,
    /// Names the request: a retry under it is answered with the changes the
    /// first was journalled as, while each document retains its reversal.
    #[schemars(length(min = 1))]
    pub operation_id: String,
    /// Why the changes are reversed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intent: Option<String>,
}

/// What became of one change a request names.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum Reversal {
    /// The store journalled the reversal of `change` as the change `by`.
    Reversed {
        change: ChangeCursor,
        by: ChangeCursor,
    },
    /// The document already stood as the reversal of `change` leaves it.
    Unchanged { change: ChangeCursor },
    /// `change` was not reversed.
    Refused {
        change: ChangeCursor,
        code: String,
        message: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        details: Option<Value>,
    },
}

/// What became of each change a request names, in the order it names them.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct Reversals {
    pub reversals: Vec<Reversal>,
}

/// Reverses the changes `request` names as `actor`, newest first, and
/// reports what became of each. `store` routes a change to the store that
/// keeps its document, once `actor` may write the document. `validate`
/// judges the document a reversal would leave. `refused` gives the code,
/// message and details a refusal is reported with.
///
/// The reversal of the change at `position` in the request is the operation
/// `{operation_id}/{position}` of the change's document. A request with a
/// blank operation id is refused whole.
pub fn revert<E: From<StoreError>>(
    request: &RevertRequest,
    actor: &Principal,
    store: impl Fn(&RevertTarget) -> Result<CollaborationService, E>,
    validate: impl Fn(&RevertTarget, &CollaborationCandidate<'_>) -> Result<(), E>,
    refused: impl Fn(E) -> (String, String, Option<Value>),
) -> Result<Reversals, E> {
    if request.operation_id.trim().is_empty() {
        return Err(StoreError::invalid_request(
            "A reversal requires a stable non-empty operation_id.",
        )
        .with_data(json!({ "code": "invalid_collaboration_operation_id" }))
        .into());
    }
    let mut reversals: Vec<Reversal> = request
        .changes
        .iter()
        .enumerate()
        .rev()
        .map(|(position, target)| {
            let change = target.change.clone();
            let reversed = store(target).and_then(|service| {
                service.revert(
                    CollaborationRevert {
                        change: change.clone(),
                        operation_id: format!("{}/{position}", request.operation_id),
                        actor: actor.clone(),
                        intent: request.intent.clone(),
                    },
                    |candidate| validate(target, candidate),
                )
            });
            match reversed.map_err(&refused) {
                Ok(Some(by)) => Reversal::Reversed { change, by },
                Ok(None) => Reversal::Unchanged { change },
                Err((code, message, details)) => Reversal::Refused {
                    change,
                    code,
                    message,
                    details,
                },
            }
        })
        .collect();
    reversals.reverse();
    Ok(Reversals { reversals })
}
