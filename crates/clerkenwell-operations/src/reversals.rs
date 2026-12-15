//! The operation that reverses journalled changes.

use std::sync::Arc;

use clerkenwell_session::reversals::{self, Reversals, RevertRequest, RevertTarget};
use clerkenwell_session::AuthoringStates;
use clerkenwell_store::StoreError;

use crate::documents::{declared, located};
use crate::host::OperationsHost;
use crate::operation::{Call, Effect, Refusal, Visit};
use crate::refusals::{self as refused, VALIDATION_FAILED};
use crate::scope::{DocumentInput, DocumentScope, VisitInputs};
use crate::CatalogueError;
use crate::DOCUMENTS_WRITE;

pub(crate) const REVERT: &str = "clerkenwell.document.revert";

/// Why a change was not reversed, or a request was not run.
struct Refused(Refusal);

impl From<StoreError> for Refused {
    fn from(error: StoreError) -> Self {
        Self(refused::store(error))
    }
}

impl DocumentInput for RevertRequest {
    /// The document each change the request names is of.
    fn documents(&self) -> Vec<DocumentScope> {
        self.changes.iter().map(scope).collect()
    }
}

pub(crate) fn inputs(visit: &mut impl VisitInputs) {
    visit.input::<RevertRequest>(REVERT);
}

fn scope(target: &RevertTarget) -> DocumentScope {
    DocumentScope::new(
        &target.change.entity,
        Some(&target.change.resource_id),
        &target.store,
    )
}

pub(crate) fn visit(
    visit: &mut impl Visit,
    authoring: &AuthoringStates,
    host: &Arc<dyn OperationsHost>,
) -> Result<(), CatalogueError> {
    let (states, identity) = (authoring.clone(), host.clone());
    visit.operation(
        declared(
            REVERT,
            "Reverses journalled changes of collaborative documents as new changes by the caller: takes the changes in the order they were made and reverses them newest first, the changes of each store as one change of the store. Reports each change as reversed, unchanged or refused.",
            Effect::Mutation,
            DOCUMENTS_WRITE,
            move |call: Call, input: RevertRequest| {
                let (authoring, host) = (states.clone(), identity.clone());
                async move {
                    let caller = call.caller()?.clone();
                    let actor = caller.principal().clone();
                    tokio::task::spawn_blocking(move || {
                        reversals::revert(
                            &input,
                            &actor,
                            |target| {
                                let change = &target.change;
                                located(
                                    &authoring,
                                    &*host,
                                    &caller,
                                    &change.entity,
                                    &change.resource_id,
                                    &target.store,
                                )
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
                        as Result<Reversals, Refusal>
                }
            },
        )
        .refusal(VALIDATION_FAILED.0, VALIDATION_FAILED.1),
    )?;
    Ok(())
}
