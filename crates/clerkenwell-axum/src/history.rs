//! Per-connection watch state. The outgoing sink pulls one durable record at a time.
use super::*;
use clerkenwell_session::history::{
    self, WatchAccepted, WatchRequest, WatchSubscription, WatchUpdate,
};
use clerkenwell_store::CollaborationDocumentId;
use futures_util::future::{AbortHandle, Abortable};
use futures_util::stream::{self, BoxStream, SelectAll};

#[derive(Default)]
pub(super) struct Watches {
    next_id: u64,
    active: HashMap<u64, AbortHandle>,
    streams: SelectAll<BoxStream<'static, (u64, WatchUpdate)>>,
}

impl Watches {
    pub(super) fn request<A: ProjectionHost>(
        &mut self,
        host: &A,
        principal: &Principal,
        request: &Request,
    ) -> Option<Result<Value, ErrorObject>> {
        if !matches!(request.method.as_str(), history::WATCH | history::UNWATCH) {
            return None;
        }
        let params = request.params.clone().unwrap_or(Value::Null);
        let result = match request.method.as_str() {
            history::WATCH => serde_json::from_value::<WatchRequest>(params)
                .map_err(invalid)
                .and_then(|input| {
                    let service = host.history_store(principal, &input).ok_or_else(|| {
                        RpcFailure::new(
                            ProjectionErrorCode::NotFound,
                            "Document history is unavailable.",
                            None,
                        )
                        .error_object()
                    })?;
                    let doc = CollaborationDocumentId::new(input.entity, input.id);
                    let watch = service.watch(&doc, input.after.as_ref()).map_err(|e| {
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
                        Some(((id, update), next))
                    });
                    let (abort, registration) = AbortHandle::new_pair();
                    self.streams
                        .push(Abortable::new(updates, registration).boxed());
                    self.active.insert(id, abort);
                    Ok(serde_json::json!(accepted))
                }),
            history::UNWATCH => serde_json::from_value::<WatchSubscription>(params)
                .map_err(invalid)
                .and_then(|s| {
                    self.active
                        .remove(&s.subscription_id)
                        .ok_or_else(|| ErrorObject::framing(-32602, "Unknown watch."))?
                        .abort();
                    Ok(serde_json::json!(s))
                }),
            _ => return None,
        };
        Some(result)
    }

    pub(super) async fn next(&mut self) -> String {
        loop {
            let Some((id, update)) = self.streams.next().await else {
                return std::future::pending().await;
            };
            if !matches!(update, WatchUpdate::Record { .. }) {
                self.active.remove(&id);
            }
            if let Ok(frame) = serde_json::to_string(&Notification {
                jsonrpc: Version::V2,
                method: history::UPDATE,
                params: &update,
            }) {
                return frame;
            }
        }
    }
}

fn invalid(error: serde_json::Error) -> ErrorObject {
    ErrorObject::framing(-32602, error.to_string())
}
