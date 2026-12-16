//! A document's proposals: reading, opening, accepting, rejecting and
//! withdrawing them.
use std::sync::Arc;

use crate::documents::{declared, located, EditFailure};
use crate::host::OperationsHost;
use crate::operation::{Call, Effect, Refusal, TypedOperation, Visit};
use crate::refusals::{self, VALIDATION_FAILED};
use crate::scope::{DocumentInput, DocumentScope, VisitInputs};
use crate::CatalogueError;
use crate::{DOCUMENTS_READ, DOCUMENTS_WRITE};
use clerkenwell_events::Principal;
use clerkenwell_session::proposals::{
    ProposalRequest, ProposalTarget, ProposeRequest, RejectRequest,
};
use clerkenwell_session::AuthoringStates;
use clerkenwell_store::{CollaborationDocumentId, CollaborationService, Proposal};
use schemars::JsonSchema;
use serde::{de::DeserializeOwned, Serialize};

pub(crate) const PROPOSE: &str = "clerkenwell.document.propose";
pub(crate) const ACCEPT: &str = "clerkenwell.document.accept";
pub(crate) const REJECT: &str = "clerkenwell.document.reject";
pub(crate) const WITHDRAW: &str = "clerkenwell.document.withdraw";
pub(crate) const GET: &str = "clerkenwell.document.proposal";
pub(crate) const LIST: &str = "clerkenwell.document.proposals";

trait Target {
    fn target(&self) -> &ProposalTarget;
    fn scope(&self) -> DocumentScope {
        let t = self.target();
        DocumentScope::new(&t.entity, Some(&t.id), &t.store)
    }
}

impl Target for ProposalTarget {
    fn target(&self) -> &ProposalTarget {
        self
    }
}
impl Target for ProposalRequest {
    fn target(&self) -> &ProposalTarget {
        &self.target
    }
}
impl Target for ProposeRequest {
    fn target(&self) -> &ProposalTarget {
        &self.target
    }
}
impl Target for RejectRequest {
    fn target(&self) -> &ProposalTarget {
        &self.target
    }
}

macro_rules! reaches_its_target {
    ($($input:ty),*) => {$(
        impl DocumentInput for $input {
            fn documents(&self) -> Vec<DocumentScope> {
                vec![self.scope()]
            }
        }
    )*};
}

reaches_its_target!(
    ProposalTarget,
    ProposalRequest,
    ProposeRequest,
    RejectRequest
);

pub(crate) fn inputs(visit: &mut impl VisitInputs) {
    visit.input::<ProposalTarget>(LIST);
    visit.input::<ProposalRequest>(GET);
    visit.input::<ProposeRequest>(PROPOSE);
    visit.input::<ProposalRequest>(ACCEPT);
    visit.input::<RejectRequest>(REJECT);
    visit.input::<ProposalRequest>(WITHDRAW);
}

struct Authority<'a> {
    states: &'a AuthoringStates,
    host: &'a Arc<dyn OperationsHost>,
}

impl Authority<'_> {
    /// The proposal operation `name`, which runs `run` off the async
    /// runtime's threads against the store that keeps the document.
    fn operation<I, O>(
        &self,
        name: &str,
        description: &str,
        effect: Effect,
        scope: &str,
        run: impl Fn(
                I,
                CollaborationService,
                CollaborationDocumentId,
                Principal,
                &dyn OperationsHost,
            ) -> Result<O, EditFailure>
            + Copy
            + Send
            + Sync
            + 'static,
    ) -> TypedOperation<I, O>
    where
        I: Target + DocumentInput + JsonSchema + DeserializeOwned + Send + 'static,
        O: JsonSchema + Serialize + Send + 'static,
    {
        let (states, host) = (self.states.clone(), self.host.clone());
        declared(
            name,
            description,
            effect,
            scope,
            move |call: Call, input: I| {
                let (states, host) = (states.clone(), host.clone());
                async move {
                    let actor = call.caller()?.principal().clone();
                    let t = input.target();
                    let (_, service, doc) =
                        located(&states, &*host, call.caller()?, &t.entity, &t.id, &t.store)?;
                    tokio::task::spawn_blocking(move || run(input, service, doc, actor, &*host))
                        .await
                        .map_err(|e| {
                            refusals::store(clerkenwell_store::StoreError::internal(e.to_string()))
                        })?
                        .map_err(Refusal::from)
                }
            },
        )
    }
}

pub(crate) fn visit(
    visit: &mut impl Visit,
    states: &AuthoringStates,
    host: &Arc<dyn OperationsHost>,
) -> Result<(), CatalogueError> {
    let authority = Authority { states, host };
    visit.operation(authority.operation::<ProposalTarget, Vec<Proposal>>(
        LIST,
        "Reads the proposals of a document.",
        Effect::Query,
        DOCUMENTS_READ,
        |_, service, doc, _, _| Ok(service.proposals(&doc)?),
    ))?;
    visit.operation(authority.operation::<ProposalRequest, Proposal>(
        GET,
        "Reads a proposal and its decision.",
        Effect::Query,
        DOCUMENTS_READ,
        |req, service, doc, _, _| Ok(service.proposal(&doc, &req.proposal_id)?),
    ))?;
    visit.operation(
        authority
            .operation::<ProposeRequest, Proposal>(
                PROPOSE,
                "Branches an edit from the frontier read by the proposer.",
                Effect::Mutation,
                DOCUMENTS_WRITE,
                |req, service, doc, actor, host| {
                    let scope = req.scope();
                    service.propose(&doc, &actor, req.draft, |candidate| {
                        host.validate(&scope, candidate)
                            .map_err(EditFailure::Invalid)
                    })
                },
            )
            .refusal(VALIDATION_FAILED.0, VALIDATION_FAILED.1)
            .idempotent(false),
    )?;
    visit.operation(
        authority
            .operation::<ProposalRequest, Proposal>(
                ACCEPT,
                "Accepts an open proposal into the document.",
                Effect::Mutation,
                DOCUMENTS_WRITE,
                |req, service, doc, actor, host| {
                    let scope = req.scope();
                    service.accept_proposal(&doc, &req.proposal_id, &actor, |candidate| {
                        host.validate(&scope, candidate)
                            .map_err(EditFailure::Invalid)
                    })
                },
            )
            .refusal(VALIDATION_FAILED.0, VALIDATION_FAILED.1),
    )?;
    visit.operation(authority.operation::<RejectRequest, Proposal>(
        REJECT,
        "Rejects an open proposal with a reason.",
        Effect::Mutation,
        DOCUMENTS_WRITE,
        |req, service, doc, actor, _| {
            Ok(service.reject_proposal(&doc, &req.proposal_id, &actor, req.reason)?)
        },
    ))?;
    visit.operation(authority.operation::<ProposalRequest, Proposal>(
        WITHDRAW,
        "Withdraws the caller's open proposal.",
        Effect::Mutation,
        DOCUMENTS_WRITE,
        |req, service, doc, actor, _| {
            Ok(service.withdraw_proposal(&doc, &req.proposal_id, &actor)?)
        },
    ))?;
    Ok(())
}
