//! A document's history, a watch of its changes, and the last change of a
//! path.
use crate::{
    documents::{declared, located, GetInput},
    host::OperationsHost,
    operation::{Call, Effect, Records, Refusal, Visit},
    refusals,
    scope::{DocumentInput, DocumentScope, VisitInputs},
    CatalogueError, DOCUMENTS_READ,
};
use clerkenwell_events::{ChangeCursor, ChangeEvent, ChangeSegment};
use clerkenwell_session::AuthoringStates;
use clerkenwell_store::{ChangePage, StoreError, StoreResult};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::{num::NonZeroUsize, sync::Arc};

pub(crate) const HISTORY: &str = "clerkenwell.document.history";
pub(crate) const WATCH: &str = "clerkenwell.document.watch";
pub(crate) const BLAME: &str = "clerkenwell.document.blame";

/// A page of a document's changes.
#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct History {
    #[serde(flatten)]
    pub document: GetInput,
    /// The change the page starts after.
    pub after: Option<ChangeCursor>,
    /// The change the page ends at.
    pub through: Option<ChangeCursor>,
    pub limit: Option<NonZeroUsize>,
}

/// A watch of a document's changes.
#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Watch {
    #[serde(flatten)]
    pub document: GetInput,
    /// The change the watch starts after.
    pub after: Option<ChangeCursor>,
}

/// The last change of a path of a document.
#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Blame {
    #[serde(flatten)]
    pub document: GetInput,
    pub path: Vec<ChangeSegment>,
    /// The change the document is read at.
    pub at: Option<ChangeCursor>,
}

impl DocumentInput for History {
    fn documents(&self) -> Vec<DocumentScope> {
        self.document.documents()
    }
}

impl DocumentInput for Watch {
    fn documents(&self) -> Vec<DocumentScope> {
        self.document.documents()
    }
}

impl DocumentInput for Blame {
    fn documents(&self) -> Vec<DocumentScope> {
        self.document.documents()
    }
}

pub(crate) fn inputs(visit: &mut impl VisitInputs) {
    visit.input::<History>(HISTORY);
    visit.input::<Watch>(WATCH);
    visit.input::<Blame>(BLAME);
}

async fn read<T: Send + 'static>(
    operation: impl FnOnce() -> StoreResult<T> + Send + 'static,
) -> Result<T, Refusal> {
    tokio::task::spawn_blocking(operation)
        .await
        .map_err(|e| refusals::store(StoreError::internal(e.to_string())))?
        .map_err(refusals::store)
}

async fn send(records: &Records, event: &ChangeEvent) -> Result<(), Refusal> {
    records.send(serde_json::json!(event)).await
}

pub(crate) fn visit(
    visit: &mut impl Visit,
    authoring: &AuthoringStates,
    host: &Arc<dyn OperationsHost>,
) -> Result<(), CatalogueError> {
    let (states, identity) = (authoring.clone(), host.clone());
    visit.operation(
        declared(
            HISTORY,
            "Reads an ordered page of document changes.",
            Effect::Query,
            DOCUMENTS_READ,
            move |call: Call, input: History| {
                let (authoring, host) = (states.clone(), identity.clone());
                async move {
                    let target = input.document;
                    let (_, service, doc) = located(
                        &authoring,
                        &*host,
                        call.caller()?,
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
                        send(&call.records, event).await?;
                    }
                    Ok::<ChangePage, Refusal>(page)
                }
            },
        )
        .streams(),
    )?;
    let (states, identity) = (authoring.clone(), host.clone());
    visit.operation(
        declared(
            WATCH,
            "Follows changes until cancellation or deletion of this incarnation.",
            Effect::Query,
            DOCUMENTS_READ,
            move |call: Call, input: Watch| {
                let (authoring, host) = (states.clone(), identity.clone());
                async move {
                    let caller = call.caller()?.clone();
                    let Call {
                        records,
                        mut cancelled,
                        ..
                    } = call;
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
                            _ = &mut cancelled => break,
                            result = watch.next() => result.map_err(refusals::store)?,
                        };
                        let Some(event) = event else { break };
                        tokio::select! {
                            _ = &mut cancelled => break,
                            result = send(&records, &event) => result?,
                        }
                        delivered = watch.cursor().clone();
                    }
                    Ok::<ChangeCursor, Refusal>(delivered)
                }
            },
        )
        .streams(),
    )?;
    let (states, identity) = (authoring.clone(), host.clone());
    visit.operation(declared(
        BLAME,
        "Reads the last attributed change affecting a document path.",
        Effect::Query,
        DOCUMENTS_READ,
        move |call: Call, input: Blame| {
            let (authoring, host) = (states.clone(), identity.clone());
            async move {
                let target = input.document;
                let (_, service, doc) = located(
                    &authoring,
                    &*host,
                    call.caller()?,
                    &target.entity,
                    &target.id,
                    &target.store,
                )?;
                read::<Option<ChangeEvent>>(move || {
                    service.blame(&doc, &input.path, input.at.as_ref())
                })
                .await
            }
        },
    ))?;
    Ok(())
}
