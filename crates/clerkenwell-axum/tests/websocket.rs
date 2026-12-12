//! The projection protocol served over WebSocket connections.
#![cfg(feature = "websocket")]

use std::collections::VecDeque;
use std::num::NonZeroUsize;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::http::request::Parts;
use clerkenwell_axum::ProjectionServer;
use clerkenwell_events::{ActorKind, Principal};
use futures_util::{SinkExt, StreamExt};
use serde_json::json;
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

#[path = "support/protocol.rs"]
mod protocol;
use protocol::{
    begin_shutting_down, closed, connect, increment, next, reset_at_gate, start, Counters,
};

type Endpoint = String;
/// A client's connection, and the frames of a message it has read that the
/// test has yet to take.
struct Socket {
    stream: WebSocketStream<MaybeTlsStream<TcpStream>>,
    pending: VecDeque<String>,
}

async fn listen(server: &Arc<ProjectionServer<Counters>>) -> Endpoint {
    serve_with(server, |parts| {
        let id = parts
            .headers
            .get("authorization")?
            .to_str()
            .ok()?
            .strip_prefix("Bearer ")?;
        Some(Principal::new(id, ActorKind::Human))
    })
    .await
}

/// Serves `server`, whose connections `authenticate` authenticates, and
/// returns its URL.
async fn serve_with(
    server: &Arc<ProjectionServer<Counters>>,
    authenticate: impl Fn(&Parts) -> Option<Principal> + Clone + Send + Sync + 'static,
) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a listener");
    let address = listener.local_addr().expect("an address");
    let router = Arc::clone(server).router("/projections", authenticate);
    tokio::spawn(async move { axum::serve(listener, router).await.expect("serve") });
    format!("ws://{address}/projections")
}

/// The upgrade request to `url` of a client presenting `id`'s credentials.
fn upgrade_as(url: &str, id: &str) -> tokio_tungstenite::tungstenite::handshake::client::Request {
    let mut request = url.into_client_request().expect("a request");
    request.headers_mut().insert(
        "authorization",
        format!("Bearer {id}").parse().expect("a header value"),
    );
    request
}

async fn connect_as(url: &str, id: &str) -> Socket {
    let stream = tokio_tungstenite::connect_async(upgrade_as(url, id))
        .await
        .expect("a connection")
        .0;
    Socket {
        stream,
        pending: VecDeque::new(),
    }
}

async fn send_text(socket: &mut Socket, text: String) {
    socket
        .stream
        .send(Message::Text(text.into()))
        .await
        .expect("send");
}

async fn read_message(socket: &mut Socket) -> Option<String> {
    match socket
        .stream
        .next()
        .await
        .expect("a frame before EOF")
        .expect("a frame")
    {
        Message::Text(text) => Some(text.to_string()),
        Message::Close(_) => None,
        other => panic!("unexpected frame {other:?}"),
    }
}

async fn disconnect(mut socket: Socket) {
    socket.stream.close(None).await.expect("close");
}

#[tokio::test]
async fn an_upgrade_the_application_authenticates_as_no_principal_is_refused() {
    let (url, _) = start(8).await;

    match tokio_tungstenite::connect_async(url.as_str()).await {
        Err(tokio_tungstenite::tungstenite::Error::Http(response)) => {
            assert_eq!(response.status(), 401)
        }
        Err(error) => panic!("expected an unauthorised response, got {error}"),
        Ok(_) => panic!("an unauthenticated upgrade was served"),
    }
}

#[tokio::test]
async fn an_upgrade_while_shutting_down_is_refused_as_unavailable() {
    let (url, server) = start(8).await;
    let mut caller = connect(&url).await;
    reset_at_gate(&mut caller, 1, "a", "held").await;
    increment(&mut caller, 2, "b").await;
    let shutting_down = begin_shutting_down(&server).await;

    let refused = tokio_tungstenite::connect_async(upgrade_as(&url, "late")).await;
    match refused {
        Err(tokio_tungstenite::tungstenite::Error::Http(response)) => {
            assert_eq!(response.status(), 503);
        }
        other => panic!("an upgrade while shutting down is refused: {other:?}"),
    }

    server.application().open("held");
    assert_eq!(next(&mut caller).await["id"], json!(1));
    shutting_down.await.expect("the shutdown");
}

// Two workers, as the upgrade's authentication blocks one until the test
// releases it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_upgrade_accepted_before_shutting_down_is_closed_before_the_shutdown_resolves() {
    let window = NonZeroUsize::new(8).expect("a publication window");
    let commands = NonZeroUsize::new(8).expect("a command limit");
    let server = ProjectionServer::new(Counters::default(), window, commands);
    let (authenticating, mut authenticated) = tokio::sync::mpsc::unbounded_channel();
    let (release, released) = std::sync::mpsc::channel::<()>();
    let released = Arc::new(Mutex::new(released));
    let url = serve_with(&server, move |_| {
        authenticating.send(()).expect("the test");
        released
            .lock()
            .expect("the release")
            .recv()
            .expect("the release");
        Some(Principal::new("client", ActorKind::Human))
    })
    .await;

    let connecting = tokio::spawn(async move { connect(&url).await });
    authenticated.recv().await.expect("an upgrade");
    let mut shutting_down = begin_shutting_down(&server).await;
    assert!(
        tokio::time::timeout(Duration::from_millis(200), &mut shutting_down)
            .await
            .is_err(),
        "the shutdown waits for an accepted upgrade"
    );

    release.send(()).expect("the upgrade");
    let mut socket = connecting.await.expect("the connection");
    assert!(closed(&mut socket).await, "the accepted upgrade is closed");
    tokio::time::timeout(Duration::from_secs(5), shutting_down)
        .await
        .expect("the shutdown in time")
        .expect("the shutdown");
}
