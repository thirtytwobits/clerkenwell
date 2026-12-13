//! The Clapham operation that reverses journalled changes.

use std::sync::Arc;

use clapham::{Call, Contribution, Effect, Refusal};
use clerkenwell_session::reversals::{self, Reversals, RevertRequest, RevertTarget};
use clerkenwell_session::AuthoringStates;
use clerkenwell_store::StoreError;

use crate::documents::{declared, located};
use crate::host::OperationsHost;
use crate::policies::DocumentScope;
use crate::refusals::{self as refused, VALIDATION_FAILED};
use crate::{caller_of, DOCUMENTS_WRITE};

pub(crate) const REVERT: &str = "clerkenwell.document.revert";

/// Why a change was not reversed, or a request was not run.
struct Refused(Refusal);

impl From<StoreError> for Refused {
    fn from(error: StoreError) -> Self {
        Self(refused::store(error))
    }
}

/// The document each change `request` names is of.
pub(crate) fn scopes(request: &RevertRequest) -> Vec<DocumentScope> {
    request.changes.iter().map(scope).collect()
}

fn scope(target: &RevertTarget) -> DocumentScope {
    DocumentScope::new(
        &target.change.entity,
        Some(&target.change.resource_id),
        &target.store,
    )
}

pub(crate) fn contribute(
    contribution: Contribution,
    authoring: &AuthoringStates,
    host: &Arc<dyn OperationsHost>,
) -> Contribution {
    let (states, identity) = (authoring.clone(), host.clone());
    contribution.typed_operation(
        declared::<RevertRequest, Reversals>(
            REVERT,
            "Reverses journalled changes of collaborative documents as new changes by the caller: takes the changes in the order they were made and reverses them newest first, the changes of each store as one change of the store. Reports each change as reversed, unchanged or refused.",
            Effect::Mutation,
            DOCUMENTS_WRITE,
        )
        .refusal(VALIDATION_FAILED.0, VALIDATION_FAILED.1),
        move |call: Call, input: RevertRequest| {
            let (authoring, host) = (states.clone(), identity.clone());
            async move {
                let caller = caller_of(&*host, &call)?;
                let actor = caller.principal().clone();
                tokio::task::spawn_blocking(move || {
                    reversals::revert(
                        &input,
                        &actor,
                        |target| {
                            let change = &target.change;
                            located(&authoring, &*host, &caller, &change.entity, &change.resource_id, &target.store)
                                .map(|(_, service, _)| service)
                                .map_err(Refused)
                        },
                        |target, candidate| {
                            host.validate(&scope(target), candidate)
                                .map_err(|invalid| Refused(refused::invalid(invalid)))
                        },
                        |target| {
                            host.validate_deletion(&scope(target))
                                .map_err(|invalid| Refused(refused::invalid(invalid)))
                        },
                        |Refused(refusal)| (refusal.code, refusal.message, refusal.details),
                    )
                })
                .await
                .map_err(|e| refused::store(StoreError::internal(e.to_string())))?
                .map_err(|Refused(refusal)| refusal)
            }
        },
    )
}
