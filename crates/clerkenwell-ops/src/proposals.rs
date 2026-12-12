//! Clapham operations over a document's proposals resource.
use super::*;
use crate::documents::{declared, located, EditFailure};
use crate::refusals::VALIDATION_FAILED;
use clapham::{Effect, TypedOperation};
use clerkenwell_events::Principal;
use clerkenwell_session::proposals::{
    ProposalRequest, ProposalTarget, ProposeRequest, RejectRequest,
};
use clerkenwell_store::{CollaborationDocumentId, CollaborationService, Proposal};
use serde::{de::DeserializeOwned, Serialize};

pub(crate) const PROPOSE: &str = "clerkenwell.document.propose";
pub(crate) const ACCEPT: &str = "clerkenwell.document.accept";
pub(crate) const REJECT: &str = "clerkenwell.document.reject";
pub(crate) const WITHDRAW: &str = "clerkenwell.document.withdraw";
pub(crate) const GET: &str = "clerkenwell.document.proposal";
pub(crate) const LIST: &str = "clerkenwell.document.proposals";

pub(crate) trait Target {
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

struct Authority<'a> {
    states: &'a AuthoringStates,
    host: &'a Arc<dyn OperationsHost>,
}

impl Authority<'_> {
    fn register<I, O>(
        &self,
        c: Contribution,
        op: TypedOperation<I, O>,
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
    ) -> Contribution
    where
        I: Target + DeserializeOwned + Send + 'static,
        O: Serialize + Send + 'static,
    {
        let (states, host) = (self.states.clone(), self.host.clone());
        c.typed_operation(op, move |call: Call, input: I| {
            let (states, host) = (states.clone(), host.clone());
            async move {
                let caller = caller_of(&*host, &call)?;
                let actor = caller.principal().clone();
                let t = input.target();
                let (_, service, doc) =
                    located(&states, &*host, &caller, &t.entity, &t.id, &t.store)?;
                tokio::task::spawn_blocking(move || run(input, service, doc, actor, &*host))
                    .await
                    .map_err(|e| {
                        refusals::store(clerkenwell_store::StoreError::internal(e.to_string()))
                    })?
                    .map_err(Refusal::from)
            }
        })
    }
}

pub(crate) fn contribute(
    c: Contribution,
    states: &AuthoringStates,
    host: &Arc<dyn OperationsHost>,
) -> Contribution {
    let authority = Authority { states, host };
    let c = authority.register(
        c,
        declared::<ProposalTarget, Vec<Proposal>>(
            LIST,
            "Reads the proposals of a document.",
            Effect::Query,
            DOCUMENTS_READ,
        ),
        |_, service, doc, _, _| Ok(service.proposals(&doc)?),
    );
    let c = authority.register(
        c,
        declared::<ProposalRequest, Proposal>(
            GET,
            "Reads a proposal and its decision.",
            Effect::Query,
            DOCUMENTS_READ,
        ),
        |req, service, doc, _, _| Ok(service.proposal(&doc, &req.proposal_id)?),
    );
    let c = authority.register(
        c,
        declared::<ProposeRequest, Proposal>(
            PROPOSE,
            "Branches an edit from the frontier read by the proposer.",
            Effect::Mutation,
            DOCUMENTS_WRITE,
        )
        .refusal(VALIDATION_FAILED.0, VALIDATION_FAILED.1)
        .idempotent(false),
        |req, service, doc, actor, host| {
            let scope = req.scope();
            service.propose(&doc, &actor, req.draft, |candidate| {
                host.validate(&scope, candidate)
                    .map_err(EditFailure::Invalid)
            })
        },
    );
    let c = authority.register(
        c,
        declared::<ProposalRequest, Proposal>(
            ACCEPT,
            "Accepts an open proposal into the document.",
            Effect::Mutation,
            DOCUMENTS_WRITE,
        )
        .refusal(VALIDATION_FAILED.0, VALIDATION_FAILED.1),
        |req, service, doc, actor, host| {
            let scope = req.scope();
            service.accept_proposal(&doc, &req.proposal_id, &actor, |candidate| {
                host.validate(&scope, candidate)
                    .map_err(EditFailure::Invalid)
            })
        },
    );
    let c = authority.register(
        c,
        declared::<RejectRequest, Proposal>(
            REJECT,
            "Rejects an open proposal with a reason.",
            Effect::Mutation,
            DOCUMENTS_WRITE,
        ),
        |req, service, doc, actor, _| {
            Ok(service.reject_proposal(&doc, &req.proposal_id, &actor, req.reason)?)
        },
    );
    authority.register(
        c,
        declared::<ProposalRequest, Proposal>(
            WITHDRAW,
            "Withdraws the caller's open proposal.",
            Effect::Mutation,
            DOCUMENTS_WRITE,
        ),
        |req, service, doc, actor, _| {
            Ok(service.withdraw_proposal(&doc, &req.proposal_id, &actor)?)
        },
    )
}
