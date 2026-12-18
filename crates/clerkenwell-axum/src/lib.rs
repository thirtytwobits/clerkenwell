//! Projection sessions over axum WebSocket connections: each text message is
//! a frame of a [`clerkenwell_rpc`] session.

use std::sync::Arc;

use axum::{
    extract::ws::{Message, WebSocket, WebSocketUpgrade},
    http::{request::Parts, StatusCode},
    response::IntoResponse,
    routing::get,
    Router,
};
use clerkenwell_events::Principal;
use clerkenwell_rpc::{Admission, ProjectionServer, RpcFailure};
use clerkenwell_session::ProjectionHost;
use futures_util::{SinkExt, StreamExt};

/// A router that serves `server`'s sessions to WebSocket connections at
/// `path`. `authenticate` names the principal a connection's upgrade request
/// authenticates as, from the request's parts: its headers, its URI, and the
/// extensions the application's middleware set. A request it names none for
/// is refused as unauthorised, and an upgrade while the server shuts down as
/// unavailable.
///
/// The route captures the server instead of taking it as axum `State`, which
/// code scanning reads as request input and follows into the store's paths.
/// The handler's parameters are the request's parts, which only
/// `authenticate` reads, and the client's upgrade.
pub fn router<A>(
    server: Arc<ProjectionServer<A>>,
    path: &str,
    authenticate: impl Fn(&Parts) -> Option<Principal> + Clone + Send + Sync + 'static,
) -> Router
where
    A: ProjectionHost<Failure = RpcFailure> + Send + 'static,
    A::Snapshot: 'static,
    A::Patch: Sync + 'static,
    A::Delivery: Sync + 'static,
    A::MutationResult: 'static,
    A::CommandResult: 'static,
    A::Announcement: 'static,
{
    Router::new().route(
        path,
        get(move |parts: Parts, upgrade: WebSocketUpgrade| async move {
            // Admitted before it is upgraded, so the shutdown waits for a
            // connection whose upgrade it did not refuse.
            let Ok(admission) = server.admit() else {
                return StatusCode::SERVICE_UNAVAILABLE.into_response();
            };
            match authenticate(&parts) {
                Some(principal) => upgrade
                    .on_upgrade(move |socket| serve(admission, socket, principal))
                    .into_response(),
                None => StatusCode::UNAUTHORIZED.into_response(),
            }
        }),
    )
}

/// Serves one WebSocket as a session of `server`, authenticated as
/// `principal`, until it closes or the server shuts down. A socket that
/// arrives while the server shuts down is sent a Close frame.
pub async fn serve_socket<A>(
    server: Arc<ProjectionServer<A>>,
    socket: WebSocket,
    principal: Principal,
) where
    A: ProjectionHost<Failure = RpcFailure> + Send + 'static,
    A::Snapshot: 'static,
    A::Patch: Sync + 'static,
    A::Delivery: Sync + 'static,
    A::MutationResult: 'static,
    A::CommandResult: 'static,
    A::Announcement: 'static,
{
    match server.admit() {
        Ok(admission) => serve(admission, socket, principal).await,
        Err(_) => {
            let mut socket = socket;
            let _ = socket.send(Message::Close(None)).await;
        }
    }
}

/// Serves `socket` as the session `admission` admitted. A Close frame or a
/// failed read ends the session; a message that is not text is skipped.
async fn serve<A>(admission: Admission<A>, socket: WebSocket, principal: Principal)
where
    A: ProjectionHost<Failure = RpcFailure> + Send + 'static,
    A::Snapshot: 'static,
    A::Patch: Sync + 'static,
    A::Delivery: Sync + 'static,
    A::MutationResult: 'static,
    A::CommandResult: 'static,
    A::Announcement: 'static,
{
    let (sink, stream) = socket.split();
    let incoming = stream.filter_map(|message| {
        std::future::ready(match message {
            Ok(Message::Text(text)) => Some(Ok(text)),
            Ok(Message::Close(_)) | Err(_) => Some(Err(())),
            Ok(_) => None,
        })
    });
    let outgoing = sink
        .with(|text: String| std::future::ready(Ok::<_, axum::Error>(Message::Text(text.into()))));
    admission.serve(incoming, outgoing, principal).await;
}
