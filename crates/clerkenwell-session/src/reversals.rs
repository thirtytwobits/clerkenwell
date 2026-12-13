//! A principal's reversal of journalled changes, as one authorised request.
//!
//! One request names the changes of a group, which may be of several
//! documents in several stores. The changes of one store are reversed newest
//! first, as one change of that store: every one of them or none. The result
//! reports what became of each.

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
/// judges the document a reversal would leave, and `validate_deletion` the
/// deletion of the document the reversal of a creation makes. `refused` gives
/// the code, message and details a refusal is reported with.
///
/// The changes of one store are reversed as one change of the store. When
/// the reversal of one of them is refused, none of them is reversed: each
/// other change of the store is refused as
/// `collaboration_reversal_withheld`, naming the refused change.
///
/// The reversal of the change at `position` in the request is the operation
/// `{operation_id}/{position}` of the change's document. A request with a
/// blank operation id is refused whole.
pub fn revert<E: From<StoreError>>(
    request: &RevertRequest,
    actor: &Principal,
    store: impl Fn(&RevertTarget) -> Result<CollaborationService, E>,
    validate: impl Fn(&RevertTarget, &CollaborationCandidate<'_>) -> Result<(), E>,
    validate_deletion: impl Fn(&RevertTarget) -> Result<(), E>,
    refused: impl Fn(E) -> (String, String, Option<Value>),
) -> Result<Reversals, E> {
    if request.operation_id.trim().is_empty() {
        return Err(StoreError::invalid_request(
            "A reversal requires a stable non-empty operation_id.",
        )
        .with_data(json!({ "code": "invalid_collaboration_operation_id" }))
        .into());
    }
    let refusal = |change: &ChangeCursor, error: E| {
        let (code, message, details) = refused(error);
        Reversal::Refused {
            change: change.clone(),
            code,
            message,
            details,
        }
    };
    let mut reversals: Vec<Option<Reversal>> = vec![None; request.changes.len()];
    // Each store, and the position of each of its changes in the request, newest first.
    let mut stores: Vec<(CollaborationService, Vec<usize>)> = Vec::new();
    for (position, target) in request.changes.iter().enumerate().rev() {
        match store(target) {
            Ok(service) => match stores.iter_mut().find(|(_, positions)| {
                request.changes[positions[0]].change.store == target.change.store
            }) {
                Some((_, positions)) => positions.push(position),
                None => stores.push((service, vec![position])),
            },
            Err(error) => reversals[position] = Some(refusal(&target.change, error)),
        }
    }
    for (service, positions) in stores {
        let reversed = service.together(|within| {
            positions
                .iter()
                .map(|&position| {
                    let target = &request.changes[position];
                    within
                        .revert(
                            CollaborationRevert {
                                change: target.change.clone(),
                                operation_id: format!("{}/{position}", request.operation_id),
                                actor: actor.clone(),
                                intent: request.intent.clone(),
                            },
                            |candidate| validate(target, candidate),
                            |_| validate_deletion(target),
                        )
                        .map(|by| (position, by))
                        .map_err(|error| Stopped::At(position, error))
                })
                .collect::<Result<Vec<_>, _>>()
        });
        match reversed {
            Ok(reversed) => {
                for (position, by) in reversed {
                    let change = request.changes[position].change.clone();
                    reversals[position] = Some(match by {
                        Some(by) => Reversal::Reversed { change, by },
                        None => Reversal::Unchanged { change },
                    });
                }
            }
            Err(Stopped::At(stopped, error)) => {
                let stopping = &request.changes[stopped].change;
                for &position in positions.iter().filter(|&&position| position != stopped) {
                    reversals[position] =
                        Some(withheld(&request.changes[position].change, stopping));
                }
                reversals[stopped] = Some(refusal(stopping, error));
            }
            Err(Stopped::Store(error)) => {
                for &position in &positions {
                    let change = &request.changes[position].change;
                    reversals[position] = Some(refusal(change, E::from(error.clone())));
                }
            }
        }
    }
    Ok(Reversals {
        reversals: reversals.into_iter().flatten().collect(),
    })
}

/// Why the reversals of one store's changes stopped: the reversal of the
/// change at a position was refused, or the store could not write them.
enum Stopped<E> {
    At(usize, E),
    Store(StoreError),
}

impl<E> From<StoreError> for Stopped<E> {
    fn from(error: StoreError) -> Self {
        Self::Store(error)
    }
}

/// The refusal of `change`, whose reversal was withheld because the reversal
/// of `stopping`, another change of its store, was refused.
fn withheld(change: &ChangeCursor, stopping: &ChangeCursor) -> Reversal {
    Reversal::Refused {
        change: change.clone(),
        code: "collaboration_reversal_withheld".to_owned(),
        message: format!(
            "The change to {} \"{}\" was not reversed: the reversal of the change to {} \"{}\" was refused.",
            change.entity, change.resource_id, stopping.entity, stopping.resource_id
        ),
        details: Some(json!({ "refused": stopping })),
    }
}
