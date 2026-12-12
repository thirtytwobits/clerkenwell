//! Authorised history reads and resumable Clapham record streams.
use crate::{
    caller_of,
    documents::{declared, located, GetInput},
    host::OperationsHost,
    policies::DocumentScope,
    refusals, DOCUMENTS_READ,
};
use clapham::{Call, Contribution, Effect, Refusal};
use clerkenwell_events::{ChangeCursor, ChangeEvent, ChangeSegment};
use clerkenwell_session::AuthoringStates;
use clerkenwell_store::{ChangePage, StoreError, StoreResult};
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

async fn read<T: Send + 'static>(
    operation: impl FnOnce() -> StoreResult<T> + Send + 'static,
) -> Result<T, Refusal> {
    tokio::task::spawn_blocking(operation)
        .await
        .map_err(|e| refusals::store(StoreError::internal(e.to_string())))?
        .map_err(refusals::store)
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
                let caller = caller_of(&*host, &call)?;
                let target = input.document;
                let (_, service, doc) = located(
                    &authoring,
                    &*host,
                    &caller,
                    &target.entity,
                    &target.id,
                    &target.store,
                )?;
                let page = read(move || {
                    service.history(
                        &doc,
                        input.after.as_ref(),
                        input.through.as_ref(),
                        input.limit.unwrap_or(NonZeroUsize::new(64).unwrap()),
                    )
                })
                .await?;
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
                let caller = caller_of(&*host, &call)?;
                let actor = caller.principal().clone();
                let target = input.document;
                let (_, service, document) = located(
                    &authoring,
                    &*host,
                    &caller,
                    &target.entity,
                    &target.id,
                    &target.store,
                )?;
                let _presence = service.enter_document(&document, &actor);
                let mut watch =
                    read(move || service.watch(&document, input.after.as_ref())).await?;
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
                let caller = caller_of(&*host, &call)?;
                let target = input.document;
                let (_, service, doc) = located(
                    &authoring,
                    &*host,
                    &caller,
                    &target.entity,
                    &target.id,
                    &target.store,
                )?;
                read(move || service.blame(&doc, &input.path, input.at.as_ref())).await
            }
        },
    )
}
