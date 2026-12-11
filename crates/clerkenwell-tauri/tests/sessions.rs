//! The projection protocol over the plugin's commands, called as the webviews
//! of an application on Tauri's test runtime.
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use clerkenwell_axum::ProjectionServer;
use clerkenwell_events::{ActorKind, Principal};
use clerkenwell_tauri::testing;
use serde_json::{json, Value};
use tauri::ipc::{CallbackFn, InvokeBody};
use tauri::test::{get_ipc_response, mock_builder, mock_context, noop_assets, MockRuntime};
use tauri::utils::acl::ExecutionContext;
use tauri::webview::InvokeRequest;
use tauri::{AppHandle, Manager, Webview, WebviewUrl, WebviewWindowBuilder};
use tokio::sync::mpsc;

#[path = "../../clerkenwell-axum/tests/support/protocol.rs"]
mod protocol;
use protocol::{closed, connect, increment, next, start, Counters};

/// An application whose webviews reach one server through the plugin.
#[derive(Clone)]
struct Endpoint {
    app: AppHandle<MockRuntime>,
    /// The principal the application names for each webview, by its label.
    principals: Arc<Mutex<HashMap<String, String>>>,
    webviews: Arc<AtomicUsize>,
}

/// One session, as the webview that opened it holds it.
struct Socket {
    webview: Webview<MockRuntime>,
    session: u64,
    /// The messages of the session's channel.
    messages: mpsc::UnboundedReceiver<String>,
    /// The frames of a message the test has read and has yet to take.
    pending: VecDeque<String>,
}

async fn listen(server: &Arc<ProjectionServer<Counters>>) -> Endpoint {
    let principals = Arc::new(Mutex::new(HashMap::<String, String>::new()));
    let named = Arc::clone(&principals);
    // The test runtime's application grants no permission, so the test allows
    // the plugin's commands, as `clerkenwell-tauri:default` does in an
    // application.
    let mut context = mock_context(noop_assets());
    for command in ["open", "send", "close"] {
        context.runtime_authority_mut().__allow_command(
            format!("plugin:{}|{command}", clerkenwell_tauri::PLUGIN),
            ExecutionContext::Local,
        );
    }
    let app = mock_builder()
        .plugin(clerkenwell_tauri::init(
            Arc::clone(server),
            move |webview| {
                let named = named.lock().expect("the principals");
                let id = named.get(webview.label())?;
                Some(Principal::new(id, ActorKind::Human))
            },
        ))
        .build(context)
        .expect("an application");
    let handle = app.handle().clone();
    // A test holds the application's handle, which is `Send`. The application is
    // not, and it lasts until the test's process ends.
    std::mem::forget(app);
    Endpoint {
        app: handle,
        principals,
        webviews: Arc::default(),
    }
}

/// A new webview of the application, in a window of its own. The application
/// names `id` as its principal, or no principal.
fn webview(endpoint: &Endpoint, id: Option<&str>) -> Webview<MockRuntime> {
    let label = format!(
        "webview-{}",
        endpoint.webviews.fetch_add(1, Ordering::Relaxed)
    );
    if let Some(id) = id {
        endpoint
            .principals
            .lock()
            .expect("the principals")
            .insert(label.clone(), id.to_owned());
    }
    let window = WebviewWindowBuilder::new(&endpoint.app, label, WebviewUrl::default())
        .build()
        .expect("a webview");
    AsRef::<Webview<MockRuntime>>::as_ref(&window).clone()
}

/// Opens a session as `webview`.
async fn open(webview: Webview<MockRuntime>) -> Result<Socket, String> {
    let (sent, messages) = mpsc::unbounded_channel();
    let session = testing::open(&webview, move |message| {
        let _ = sent.send(message);
    })
    .await?;
    Ok(Socket {
        webview,
        session,
        messages,
        pending: VecDeque::new(),
    })
}

async fn connect_as(endpoint: &Endpoint, id: &str) -> Socket {
    open(webview(endpoint, Some(id))).await.expect("a session")
}

async fn send_text(socket: &mut Socket, text: String) {
    testing::send(&socket.webview, socket.session, text)
        .await
        .expect("send");
}

/// The next message the server sent the session, or `None` once the session
/// has ended: its channel says so, or the plugin has dropped the channel.
async fn read_message(socket: &mut Socket) -> Option<String> {
    let message: Value =
        serde_json::from_str(&socket.messages.recv().await?).expect("a channel message");
    match message["event"].as_str() {
        Some("frame") => Some(message["data"].as_str().expect("a frame's text").to_owned()),
        Some("closed") => None,
        _ => panic!("unexpected channel message {message}"),
    }
}

async fn disconnect(socket: Socket) {
    testing::close(&socket.webview, socket.session)
        .await
        .expect("close");
}

/// Calls the plugin's `command` through Tauri's IPC, as a script of `webview`
/// does, with the arguments `args`. Answers what the script's call settles
/// with: the command's result, or what it is refused with.
fn invoke(webview: &Webview<MockRuntime>, command: &str, args: Value) -> Result<Value, Value> {
    let request = InvokeRequest {
        cmd: format!("plugin:{}|{command}", clerkenwell_tauri::PLUGIN),
        callback: CallbackFn(0),
        error: CallbackFn(1),
        url: webview.url().expect("the URL of the webview's page"),
        body: InvokeBody::Json(args),
        headers: Default::default(),
        invoke_key: tauri::test::INVOKE_KEY.to_owned(),
    };
    let window = webview
        .get_webview_window(webview.label())
        .expect("the webview's window");
    get_ipc_response(&window, request)
        .map(|body| body.deserialize::<Value>().expect("a JSON result"))
}

/// The next message of the session's channel, as the webview's script receives
/// it, or `None` once the plugin has dropped the channel.
async fn message(socket: &mut Socket) -> Option<Value> {
    let message = tokio::time::timeout(Duration::from_secs(5), socket.messages.recv())
        .await
        .expect("a channel message in time")?;
    Some(serde_json::from_str(&message).expect("a channel message"))
}

/// Whether the server's shutdown ends in time, which it does once it serves
/// no session.
async fn shuts_down(server: &Arc<ProjectionServer<Counters>>) -> bool {
    tokio::time::timeout(Duration::from_secs(5), server.shut_down())
        .await
        .is_ok()
}

/// Two webviews of one application each open a session. Each session is
/// served as its own webview's principal and answers its own requests, and a
/// webview's `send` and `close` reach no session of the other webview.
#[tokio::test]
async fn two_webviews_of_one_application_hold_separate_sessions() {
    let (endpoint, _) = start(8).await;
    let mut first = connect_as(&endpoint, "first").await;
    let mut second = connect_as(&endpoint, "second").await;
    assert_ne!(first.session, second.session);

    assert_eq!(increment(&mut first, 1, "a").await["result"]["by"], "first");
    assert_eq!(
        increment(&mut second, 1, "a").await["result"]["by"],
        "second"
    );

    let refused = testing::send(&first.webview, second.session, json!({}).to_string()).await;
    assert_eq!(refused, Err("closed".to_owned()));
    testing::close(&first.webview, second.session)
        .await
        .expect("close");
    assert_eq!(
        increment(&mut second, 2, "a").await["result"]["by"],
        "second"
    );
}

/// A session the webview closes ends: its channel carries one message that
/// says so and then no other, and the plugin refuses a later `send` on it.
#[tokio::test]
async fn a_session_its_webview_closes_ends() {
    let (endpoint, server) = start(8).await;
    let mut socket = connect(&endpoint).await;
    testing::close(&socket.webview, socket.session)
        .await
        .expect("close");

    assert_eq!(
        message(&mut socket).await,
        Some(json!({ "event": "closed" }))
    );
    assert_eq!(message(&mut socket).await, None);
    let refused = testing::send(&socket.webview, socket.session, json!({}).to_string()).await;
    assert_eq!(refused, Err("closed".to_owned()));
    assert!(shuts_down(&server).await);
}

/// A webview that starts to load a page loses the sessions its last page
/// opened, and the server stops serving them. Another webview's session stays
/// open, and the webview's new page opens a session of its own.
#[tokio::test]
async fn a_webview_that_loads_a_page_ends_its_sessions() {
    let (endpoint, _) = start(8).await;
    let mut reloaded = connect(&endpoint).await;
    let mut other = connect(&endpoint).await;

    testing::page_loading(&reloaded.webview);
    assert!(closed(&mut reloaded).await);
    let refused = testing::send(&reloaded.webview, reloaded.session, json!({}).to_string()).await;
    assert_eq!(refused, Err("closed".to_owned()));

    increment(&mut other, 1, "a").await;
    let mut again = open(reloaded.webview.clone()).await.expect("a session");
    increment(&mut again, 1, "a").await;
}

/// A destroyed window ends the sessions of its webview, and the server stops
/// serving them.
#[tokio::test]
async fn a_destroyed_window_ends_the_sessions_of_its_webview() {
    let (endpoint, server) = start(8).await;
    let mut socket = connect(&endpoint).await;

    testing::window_destroyed(&endpoint.app, socket.webview.label());
    assert!(closed(&mut socket).await);
    assert!(shuts_down(&server).await);
}

/// A session whose page is gone is sent nothing more: no frame, and no message
/// that the session has ended.
#[tokio::test]
async fn a_session_whose_page_is_gone_is_sent_nothing() {
    let (endpoint, _) = start(8).await;
    let mut socket = connect(&endpoint).await;

    testing::page_loading(&socket.webview);
    assert_eq!(message(&mut socket).await, None);
}

/// A server that shuts down tells each session's webview that the session has
/// ended.
#[tokio::test]
async fn a_server_that_shuts_down_tells_each_webview_its_session_has_ended() {
    let (endpoint, server) = start(8).await;
    let mut first = connect(&endpoint).await;
    let mut second = connect(&endpoint).await;

    assert!(shuts_down(&server).await);
    assert_eq!(
        message(&mut first).await,
        Some(json!({ "event": "closed" }))
    );
    assert_eq!(
        message(&mut second).await,
        Some(json!({ "event": "closed" }))
    );
}

/// A frame reaches the webview's script as a message that names it a frame and
/// holds its text.
#[tokio::test]
async fn a_frame_reaches_the_webview_as_a_message_holding_its_text() {
    let (endpoint, _) = start(8).await;
    let mut socket = connect(&endpoint).await;

    send_text(&mut socket, "not a request".to_owned()).await;
    let message = message(&mut socket).await.expect("a message");
    assert_eq!(message["event"], "frame");
    let frame: Value =
        serde_json::from_str(message["data"].as_str().expect("a frame's text")).expect("a frame");
    assert_eq!(frame["jsonrpc"], "2.0");
}

/// A webview the application names no principal for opens no session.
#[tokio::test]
async fn a_webview_the_application_names_no_principal_for_is_refused() {
    let (endpoint, _) = start(8).await;

    let refused = open(webview(&endpoint, None)).await.map(|_| ());
    assert_eq!(refused, Err("unauthenticated".to_owned()));
}

/// A server that is shutting down admits no session.
#[tokio::test]
async fn a_session_opened_while_the_server_shuts_down_is_refused() {
    let (endpoint, server) = start(8).await;
    assert!(shuts_down(&server).await);

    let refused = open(webview(&endpoint, Some("late"))).await.map(|_| ());
    assert_eq!(refused, Err("stopping".to_owned()));
}

/// The server's frames reach the webview in the order the server sent them.
#[tokio::test]
async fn frames_arrive_in_the_order_the_server_sent_them() {
    let (endpoint, _) = start(8).await;
    let mut socket = connect(&endpoint).await;

    for id in 1..=20 {
        let frame = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "projection.mutate",
            "params": { "mutation": "counter.increment", "params": { "counter_id": "a" } },
        });
        send_text(&mut socket, frame.to_string()).await;
    }
    for id in 1..=20 {
        assert_eq!(next(&mut socket).await["id"], json!(id));
    }
}

/// A script's calls reach the plugin's commands under the plugin's name, with
/// the arguments `@clerkenwell/tauri` sends: `open` takes a channel as
/// `onEvent` and answers the session's number, and `send` and `close` take
/// that number as `session`, `send` with the frame as `text`. The session
/// `close` names is refused a later `send`.
#[tokio::test]
async fn a_script_calls_the_commands_with_the_arguments_the_package_sends() {
    let (endpoint, _) = start(8).await;
    let webview = webview(&endpoint, Some("script"));

    let session = invoke(&webview, "open", json!({ "onEvent": "__CHANNEL__:7" }))
        .expect("a session")
        .as_u64()
        .expect("a session's number");
    let frame = json!({ "jsonrpc": "2.0", "id": 1, "method": "projection.mutate" }).to_string();
    let sent = invoke(
        &webview,
        "send",
        json!({ "session": session, "text": frame }),
    );
    assert_eq!(sent, Ok(Value::Null));
    let closed = invoke(&webview, "close", json!({ "session": session }));
    assert_eq!(closed, Ok(Value::Null));

    let refused = invoke(
        &webview,
        "send",
        json!({ "session": session, "text": frame }),
    );
    assert_eq!(refused, Err(json!("closed")));
}

/// A script's call that leaves out an argument is refused, and opens no
/// session.
#[tokio::test]
async fn a_call_without_its_arguments_is_refused() {
    let (endpoint, server) = start(8).await;
    let webview = webview(&endpoint, Some("script"));

    assert!(invoke(&webview, "open", json!({})).is_err());
    assert!(invoke(&webview, "send", json!({ "text": "frame" })).is_err());
    assert!(invoke(&webview, "close", json!({})).is_err());
    assert!(shuts_down(&server).await);
}
