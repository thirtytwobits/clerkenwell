//! Authorised history reads and resumable Clapham record streams.
use crate::{
    documents::{declared, located, GetInput},
    host::OperationsHost,
    policies::DocumentScope,
    principal, refusals, DOCUMENTS_READ,
};
use clapham::{Call, Contribution, Effect, Refusal};
use clerkenwell_events::{ChangeCursor, ChangeEvent, ChangeSegment};
use clerkenwell_session::AuthoringStates;
use clerkenwell_store::ChangePage;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::{num::NonZeroUsize, sync::Arc};

pub(crate) const HISTORY: &str = "clerkenwell.document.history";
pub(crate) const WATCH: &str = "clerkenwell.document.watch";
pub(crate) const BLAME: &str = "clerkenwell.document.blame";

#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct History {
    #[serde(flatten)]
    document: GetInput,
    after: Option<ChangeCursor>,
    through: Option<ChangeCursor>,
    limit: Option<NonZeroUsize>,
}
#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct Watch {
    #[serde(flatten)]
    document: GetInput,
    after: Option<ChangeCursor>,
}
#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct Blame {
    #[serde(flatten)]
    document: GetInput,
    path: Vec<ChangeSegment>,
    at: Option<ChangeCursor>,
}

pub(crate) fn history_scope(v: &History) -> DocumentScope {
    v.document.scope()
}
pub(crate) fn watch_scope(v: &Watch) -> DocumentScope {
    v.document.scope()
}
pub(crate) fn blame_scope(v: &Blame) -> DocumentScope {
    v.document.scope()
}

async fn send(call: &Call, event: &ChangeEvent) -> Result<(), Refusal> {
    call.records.send(serde_json::json!(event)).await
}

pub(crate) fn contribute(
    contribution: Contribution,
    authoring: &AuthoringStates,
    host: &Arc<dyn OperationsHost>,
) -> Contribution {
    let (states, identity) = (authoring.clone(), host.clone());
    let contribution = contribution.typed_operation(
        declared::<History, ChangePage>(
            HISTORY,
            "Reads an ordered page of document changes.",
            Effect::Query,
            DOCUMENTS_READ,
        )
        .streams(true),
        move |call: Call, input: History| {
            let (authoring, host) = (states.clone(), identity.clone());
            async move {
                principal(&*host, &call)?;
                let target = input.document;
                let (_, service, doc) =
                    located(&authoring, &target.entity, &target.id, &target.store)?;
                let page = service
                    .history(
                        &doc,
                        input.after.as_ref(),
                        input.through.as_ref(),
                        input.limit.unwrap_or(NonZeroUsize::new(64).unwrap()),
                    )
                    .map_err(refusals::store)?;
                for event in &page.records {
                    send(&call, event).await?;
                }
                Ok(page)
            }
        },
    );
    let (states, identity) = (authoring.clone(), host.clone());
    let contribution = contribution.typed_operation(
        declared::<Watch, ChangeCursor>(
            WATCH,
            "Follows changes until cancellation or deletion of this incarnation.",
            Effect::Query,
            DOCUMENTS_READ,
        )
        .streams(true),
        move |call: Call, input: Watch| {
            let (authoring, host) = (states.clone(), identity.clone());
            async move {
                principal(&*host, &call)?;
                let target = input.document;
                let (_, service, document) =
                    located(&authoring, &target.entity, &target.id, &target.store)?;
                let mut watch = service
                    .watch(&document, input.after.as_ref())
                    .map_err(refusals::store)?;
                let mut delivered = watch.cursor().clone();
                loop {
                    let event = tokio::select! {
                        _ = call.cancel.cancelled() => break,
                        result = watch.next() => result.map_err(refusals::store)?,
                    };
                    let Some(event) = event else { break };
                    tokio::select! {
                        _ = call.cancel.cancelled() => break,
                        result = send(&call,&event) => result?,
                    }
                    delivered = watch.cursor().clone();
                }
                Ok(delivered)
            }
        },
    );
    let (states, identity) = (authoring.clone(), host.clone());
    contribution.typed_operation(
        declared::<Blame, Option<ChangeEvent>>(
            BLAME,
            "Reads the last attributed change affecting a document path.",
            Effect::Query,
            DOCUMENTS_READ,
        ),
        move |call: Call, input: Blame| {
            let (authoring, host) = (states.clone(), identity.clone());
            async move {
                principal(&*host, &call)?;
                let target = input.document;
                let (_, service, doc) =
                    located(&authoring, &target.entity, &target.id, &target.store)?;
                service
                    .blame(&doc, &input.path, input.at.as_ref())
                    .map_err(refusals::store)
            }
        },
    )
}
