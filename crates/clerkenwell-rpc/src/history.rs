//! Per-connection watch state. The outgoing sink pulls one durable record at a time.
use super::*;
use clerkenwell_session::documents as d;
use clerkenwell_session::history::{
    self, WatchAccepted, WatchRequest, WatchSubscription, WatchUpdate,
};
use clerkenwell_session::proposals::{self as p, ProposalAccess, ProposalUpdate};
use clerkenwell_session::reversals as r;
use clerkenwell_store::{CollaborationDocumentId, DocumentPresence, StoreError};
use futures_util::future::{AbortHandle, Abortable};
use futures_util::stream::{self, BoxStream, SelectAll};

#[derive(Default)]
pub(super) struct Watches {
    next_id: u64,
    active: HashMap<u64, (AbortHandle, Option<DocumentPresence>)>,
    streams: SelectAll<BoxStream<'static, (u64, bool, String)>>,
}

impl Watches {
    fn handles(method: &str) -> bool {
        matches!(
            method,
            history::WATCH
                | history::UNWATCH
                | p::WATCH
                | p::LIST
                | p::PROPOSE
                | p::GET
                | p::ACCEPT
                | p::REJECT
                | p::WITHDRAW
                | r::REVERT
                | d::CREATE
                | d::DELETE
        )
    }

    pub(super) async fn request<A: ProjectionHost + Send + 'static>(
        &mut self,
        host: &Arc<A>,
        caller: &Caller,
        request: &Request,
    ) -> Option<Result<Value, ErrorObject>> {
        if !Self::handles(&request.method) {
            return None;
        }
        let params = request.params.clone().unwrap_or(Value::Null);
        let result = match request.method.as_str() {
            history::WATCH => self.start(host.as_ref(), caller, params).await,
            history::UNWATCH => serde_json::from_value::<WatchSubscription>(params)
                .map_err(invalid)
                .and_then(|s| {
                    self.active
                        .remove(&s.subscription_id)
                        .ok_or_else(|| ErrorObject::framing(-32602, "Unknown watch."))?
                        .0
                        .abort();
                    Ok(serde_json::json!(s))
                }),
            p::WATCH => self.proposal_watch(host.as_ref(), caller, params).await,
            r::REVERT => revert_request(host.clone(), caller.clone(), params).await,
            d::CREATE | d::DELETE => {
                document_request(host.clone(), caller.clone(), &request.method, params).await
            }
            method => proposal_request(host.clone(), caller.clone(), method, params).await,
        };
        Some(result)
    }

    async fn start<A: ProjectionHost>(
        &mut self,
        host: &A,
        caller: &Caller,
        params: Value,
    ) -> Result<Value, ErrorObject> {
        let input: WatchRequest = serde_json::from_value(params).map_err(invalid)?;
        let service = host.history_store(caller, &input).ok_or_else(|| {
            RpcFailure::new(
                ProjectionErrorCode::NotFound,
                "Document history is unavailable.",
                None,
            )
            .error_object()
        })?;
        let doc = CollaborationDocumentId::new(input.entity, input.id);
        let presence = service.enter_document(&doc, caller.principal());
        let watch = tokio::task::spawn_blocking(move || service.watch(&doc, input.after.as_ref()))
            .await
            .map_err(|e| ErrorObject::framing(-32603, e.to_string()))?
            .map_err(|e| {
                let mut refusal = ProjectionRefusal::from(e);
                refusal.details = refusal
                    .details
                    .map(|details| serde_json::json!({"history":details}));
                RpcFailure::refused(refusal).error_object()
            })?;
        self.next_id += 1;
        let id = self.next_id;
        let accepted = WatchAccepted {
            subscription_id: id,
            cursor: watch.cursor().clone(),
        };
        let updates = stream::unfold(Some(watch), move |state| async move {
            let mut watch = state?;
            let (update, next) = match watch.next().await {
                Ok(Some(event)) => (
                    WatchUpdate::Record {
                        subscription_id: id,
                        event: Box::new(event),
                    },
                    Some(watch),
                ),
                Ok(None) => (
                    WatchUpdate::End {
                        subscription_id: id,
                    },
                    None,
                ),
                Err(e) => (
                    WatchUpdate::Error {
                        subscription_id: id,
                        message: e.message,
                        details: e.data,
                    },
                    None,
                ),
            };
            Some(((id, next.is_none(), notify(history::UPDATE, &update)), next))
        });
        let (abort, registration) = AbortHandle::new_pair();
        self.streams
            .push(Abortable::new(updates, registration).boxed());
        self.active.insert(id, (abort, presence));
        Ok(serde_json::json!(accepted))
    }

    async fn proposal_watch<A: ProjectionHost>(
        &mut self,
        host: &A,
        caller: &Caller,
        params: Value,
    ) -> Result<Value, ErrorObject> {
        let target: p::ProposalTarget = serde_json::from_value(params).map_err(invalid)?;
        let service = routed(host, caller, &target, ProposalAccess::Read)?;
        let doc = target.document();
        let presence = service.enter_document(&doc, caller.principal());
        let watch = tokio::task::spawn_blocking(move || service.watch_proposals(&doc))
            .await
            .map_err(|e| ErrorObject::framing(-32603, e.to_string()))?
            .map_err(store_error)?;
        self.next_id += 1;
        let id = self.next_id;
        let snapshot = p::ProposalSnapshot {
            subscription_id: id,
            proposals: watch.snapshot().to_vec(),
        };
        let updates = stream::unfold(Some(watch), move |state| async move {
            let mut watch = state?;
            let (update, next) = match watch.next().await {
                Ok(Some(records)) => (
                    ProposalUpdate::Snapshot(p::ProposalSnapshot {
                        subscription_id: id,
                        proposals: records.to_vec(),
                    }),
                    Some(watch),
                ),
                Ok(None) => (
                    ProposalUpdate::End {
                        subscription_id: id,
                    },
                    None,
                ),
                Err(e) => (
                    ProposalUpdate::Error {
                        subscription_id: id,
                        message: e.message,
                        details: e.data,
                    },
                    None,
                ),
            };
            Some(((id, next.is_none(), notify(p::UPDATE, &update)), next))
        });
        let (abort, registration) = AbortHandle::new_pair();
        self.streams
            .push(Abortable::new(updates, registration).boxed());
        self.active.insert(id, (abort, presence));
        Ok(serde_json::json!(snapshot))
    }

    pub(super) async fn next(&mut self) -> String {
        let Some((id, ended, frame)) = self.streams.next().await else {
            return std::future::pending().await;
        };
        if ended {
            self.active.remove(&id);
        }
        frame
    }
}

fn invalid(error: serde_json::Error) -> ErrorObject {
    ErrorObject::framing(-32602, error.to_string())
}

fn notify(method: &'static str, params: &impl Serialize) -> String {
    serde_json::to_string(&Notification {
        jsonrpc: Version::V2,
        method,
        params,
    })
    .expect("the notification serialises")
}

fn routed<A: ProjectionHost>(
    host: &A,
    caller: &Caller,
    target: &p::ProposalTarget,
    access: ProposalAccess,
) -> Result<clerkenwell_store::CollaborationService, ErrorObject> {
    host.proposal_store(caller, target, access).ok_or_else(|| {
        RpcFailure::new(
            ProjectionErrorCode::NotFound,
            "The proposals resource is unavailable.",
            None,
        )
        .error_object()
    })
}

fn store_error(e: StoreError) -> ErrorObject {
    RpcFailure::refused(e.into()).error_object()
}

/// Reverses the changes the request names for `caller`, each in the store
/// the host routes it to.
async fn revert_request<A: ProjectionHost + Send + 'static>(
    host: Arc<A>,
    caller: Caller,
    params: Value,
) -> Result<Value, ErrorObject> {
    tokio::task::spawn_blocking(move || {
        let request: r::RevertRequest = serde_json::from_value(params).map_err(invalid)?;
        let reversals = r::revert(
            &request,
            caller.principal(),
            |target| {
                host.reversal_store(&caller, target).ok_or_else(|| {
                    ProjectionRefusal::new(
                        ProjectionErrorCode::NotFound,
                        "The document is unavailable.",
                        None,
                    )
                })
            },
            |target, candidate| host.validate_reversal(target, candidate),
            |target| {
                host.validate_deletion(&d::DocumentTarget {
                    entity: target.change.entity.clone(),
                    id: target.change.resource_id.clone(),
                    store: target.store.clone(),
                })
            },
            |refusal: ProjectionRefusal| {
                (
                    refusal.code.as_str().to_owned(),
                    refusal.message,
                    refusal.details,
                )
            },
        )
        .map_err(|refusal| RpcFailure::refused(refusal).error_object())?;
        Ok(serde_json::json!(reversals))
    })
    .await
    .map_err(|e| ErrorObject::framing(-32603, e.to_string()))?
}

async fn document_request<A: ProjectionHost + Send + 'static>(
    host: Arc<A>,
    caller: Caller,
    method: &str,
    params: Value,
) -> Result<Value, ErrorObject> {
    let method = method.to_owned();
    tokio::task::spawn_blocking(move || {
        let store = |target: &d::DocumentTarget| {
            host.document_store(&caller, target).ok_or_else(|| {
                ProjectionRefusal::new(
                    ProjectionErrorCode::NotFound,
                    "The document is unavailable.",
                    None,
                )
            })
        };
        let changed = if method == d::CREATE {
            let request: d::CreateRequest = serde_json::from_value(params).map_err(invalid)?;
            d::create(
                request,
                caller.principal(),
                |entity| {
                    host.authoring_states()
                        .and_then(|states| states.entity(entity))
                        .ok_or_else(|| {
                            ProjectionRefusal::new(
                                ProjectionErrorCode::NotFound,
                                "No collaborative entity has that name.",
                                None,
                            )
                        })
                },
                store,
                |target, candidate| host.validate_creation(target, candidate),
            )
        } else {
            let request: d::DeleteRequest = serde_json::from_value(params).map_err(invalid)?;
            d::delete(request, caller.principal(), store, |target| {
                host.validate_deletion(target)
            })
        }
        .map_err(|refusal| RpcFailure::refused(refusal).error_object())?;
        Ok(serde_json::json!(changed))
    })
    .await
    .map_err(|e| ErrorObject::framing(-32603, e.to_string()))?
}

async fn proposal_request<A: ProjectionHost + Send + 'static>(
    host: Arc<A>,
    caller: Caller,
    method: &str,
    params: Value,
) -> Result<Value, ErrorObject> {
    let method = method.to_owned();
    tokio::task::spawn_blocking(move || {
        let target =
            serde_json::from_value::<p::ProposalTarget>(params.clone()).map_err(invalid)?;
        let access = match method.as_str() {
            p::PROPOSE => ProposalAccess::Propose,
            p::ACCEPT => ProposalAccess::Accept,
            p::REJECT => ProposalAccess::Reject,
            p::WITHDRAW => ProposalAccess::Withdraw,
            _ => ProposalAccess::Read,
        };
        let service = routed(&*host, &caller, &target, access)?;
        let actor = caller.principal();
        let doc = target.document();
        let validate = |candidate: &clerkenwell_store::CollaborationCandidate<'_>| {
            host.validate_proposal(&target, candidate)
        };
        let record = match method.as_str() {
            p::LIST => {
                return service
                    .proposals(&doc)
                    .map(|records| serde_json::json!(records))
                    .map_err(store_error)
            }
            p::PROPOSE => {
                let req: p::ProposeRequest = serde_json::from_value(params).map_err(invalid)?;
                service.propose(&doc, actor, req.draft, validate)
            }
            p::REJECT => {
                let req: p::RejectRequest = serde_json::from_value(params).map_err(invalid)?;
                service
                    .reject_proposal(&doc, &req.proposal_id, actor, req.reason)
                    .map_err(Into::into)
            }
            method => {
                let req: p::ProposalRequest = serde_json::from_value(params).map_err(invalid)?;
                match method {
                    p::ACCEPT => service.accept_proposal(&doc, &req.proposal_id, actor, validate),
                    p::WITHDRAW => service
                        .withdraw_proposal(&doc, &req.proposal_id, actor)
                        .map_err(Into::into),
                    p::GET => service.proposal(&doc, &req.proposal_id).map_err(Into::into),
                    _ => unreachable!(),
                }
            }
        }
        .map_err(|e| RpcFailure::refused(e).error_object())?;
        Ok(serde_json::json!(record))
    })
    .await
    .map_err(|e| ErrorObject::framing(-32603, e.to_string()))?
}
