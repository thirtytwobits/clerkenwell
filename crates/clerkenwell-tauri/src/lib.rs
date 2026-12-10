//! Projection sessions over Tauri's IPC.
//!
//! [`init`] builds a Tauri plugin, named [`PLUGIN`], that serves the text-frame
//! sessions of a [`ProjectionServer`] to an application's webviews. The
//! `@clerkenwell/tauri` package calls the plugin's commands for a webview:
//!
//! | Command | Takes | Does |
//! |---|---|---|
//! | `open` | a Tauri channel | opens a session as the webview's principal, and answers the session's number |
//! | `send` | a session's number and a frame | passes the frame to the server |
//! | `close` | a session's number | ends the session |
//!
//! The plugin sends each of the server's frames on the session's channel, in
//! order, and then one message that says the session has ended.
//!
//! A session belongs to the webview that opened it. A webview's sessions end
//! when the webview starts to load a page and when its window is destroyed.
//!
//! An application grants a webview the commands with the permission
//! `clerkenwell-tauri:default`.

use std::collections::HashMap;
use std::convert::Infallible;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use clerkenwell_axum::{ProjectionServer, RpcFailure, ServerStopping};
use clerkenwell_events::Principal;
use clerkenwell_session::ProjectionHost;
use futures_util::{sink, stream, Sink, Stream};
use serde::Serialize;
use tauri::ipc::Channel;
use tauri::plugin::{Builder, TauriPlugin};
use tauri::webview::PageLoadEvent;
use tauri::{Manager, RunEvent, Runtime, State, Webview, WindowEvent};
use tokio::sync::mpsc;

/// The plugin's name: the prefix of its commands and of its permissions.
pub const PLUGIN: &str = "clerkenwell-tauri";

/// The frames a session holds for its server before `send` waits.
const PENDING_FRAMES: usize = 16;

/// The frames a webview sends to a session.
type Incoming = Pin<Box<dyn Stream<Item = Result<String, Infallible>> + Send>>;

/// The frames a session's server sends to its webview.
type Outgoing = Pin<Box<dyn Sink<String, Error = Undelivered> + Send>>;

/// A session being served, which ends when the session does.
type Serving = Pin<Box<dyn Future<Output = ()> + Send>>;

/// Admits a session to a server as a principal.
type Admit = dyn Fn(Incoming, Outgoing, Principal) -> Result<Serving, ServerStopping> + Send + Sync;

/// A frame the session's webview did not take.
#[derive(Debug)]
struct Undelivered;

/// What a session's channel carries to its webview.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case", tag = "event", content = "data")]
enum SessionEvent {
    /// One frame of the server.
    Frame(String),
    /// The session has ended.
    Closed,
}

/// Why a command was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Refusal {
    /// The application names no principal for the webview.
    Unauthenticated,
    /// The server is shutting down.
    Stopping,
    /// The webview holds no open session of that number.
    Closed,
}

/// One open session.
struct Session {
    /// The label of the webview that opened the session.
    webview: String,
    /// The label of that webview's window.
    window: String,
    /// The frames the webview sends. Dropping the sender ends the session.
    frames: mpsc::Sender<String>,
    /// Set when the page that opened the session is gone, and with it the
    /// session's channel.
    gone: Arc<AtomicBool>,
}

/// The sessions an application's webviews hold on one server.
struct Sessions {
    admit: Box<Admit>,
    open: Mutex<HashMap<u64, Session>>,
    next: AtomicU64,
}

impl Sessions {
    fn new(
        admit: impl Fn(Incoming, Outgoing, Principal) -> Result<Serving, ServerStopping>
            + Send
            + Sync
            + 'static,
    ) -> Arc<Self> {
        Arc::new(Self {
            admit: Box::new(admit),
            open: Mutex::default(),
            next: AtomicU64::new(1),
        })
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<u64, Session>> {
        self.open.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Opens a session for `webview` as `principal`, and answers its number.
    /// `deliver` takes each event of the session and answers whether the
    /// webview took it.
    fn open(
        self: &Arc<Self>,
        webview: &str,
        window: &str,
        principal: Principal,
        deliver: impl Fn(SessionEvent) -> bool + Send + Sync + 'static,
    ) -> Result<u64, ServerStopping> {
        let gone = Arc::new(AtomicBool::new(false));
        let deliver = {
            let gone = Arc::clone(&gone);
            Arc::new(move |event| !gone.load(Ordering::Acquire) && deliver(event))
        };
        let (frames, mut received) = mpsc::channel(PENDING_FRAMES);
        let incoming =
            stream::poll_fn(move |context| received.poll_recv(context).map(|f| f.map(Ok)));
        let outgoing = sink::unfold(Arc::clone(&deliver), |deliver, frame: String| async move {
            if deliver(SessionEvent::Frame(frame)) {
                Ok(deliver)
            } else {
                Err(Undelivered)
            }
        });
        let serving = (self.admit)(Box::pin(incoming), Box::pin(outgoing), principal)?;
        let number = self.next.fetch_add(1, Ordering::Relaxed);
        self.lock().insert(
            number,
            Session {
                webview: webview.to_owned(),
                window: window.to_owned(),
                frames,
                gone,
            },
        );
        let sessions = Arc::clone(self);
        tauri::async_runtime::spawn(async move {
            serving.await;
            sessions.lock().remove(&number);
            deliver(SessionEvent::Closed);
        });
        Ok(number)
    }

    /// Passes `frame` to the server of `webview`'s session `number`.
    async fn send(&self, number: u64, webview: &str, frame: String) -> Result<(), Refusal> {
        let frames = self
            .lock()
            .get(&number)
            .filter(|session| session.webview == webview)
            .map(|session| session.frames.clone())
            .ok_or(Refusal::Closed)?;
        frames.send(frame).await.map_err(|_| Refusal::Closed)
    }

    /// Ends `webview`'s session `number`.
    fn close(&self, number: u64, webview: &str) {
        let mut open = self.lock();
        if open
            .get(&number)
            .is_some_and(|session| session.webview == webview)
        {
            open.remove(&number);
        }
    }

    /// Ends each session whose page is gone.
    fn end(&self, gone: impl Fn(&Session) -> bool) {
        self.lock().retain(|_, session| {
            let gone = gone(session);
            if gone {
                session.gone.store(true, Ordering::Release);
            }
            !gone
        });
    }

    /// Ends the sessions of the page `webview` showed.
    fn end_webview(&self, webview: &str) {
        self.end(|session| session.webview == webview);
    }

    /// Ends the sessions of the webviews `window` held.
    fn end_window(&self, window: &str) {
        self.end(|session| session.window == window);
    }
}

/// Names the principal of a webview, or none.
type Authenticate<R> = dyn Fn(&Webview<R>) -> Option<Principal> + Send + Sync;

/// The principal an application names for each of its webviews.
struct Principals<R: Runtime>(Box<Authenticate<R>>);

#[tauri::command]
async fn open<R: Runtime>(
    webview: Webview<R>,
    sessions: State<'_, Arc<Sessions>>,
    principals: State<'_, Principals<R>>,
    on_event: Channel<SessionEvent>,
) -> Result<u64, Refusal> {
    let principal = (principals.0)(&webview).ok_or(Refusal::Unauthenticated)?;
    let window = webview.window();
    sessions
        .open(webview.label(), window.label(), principal, move |event| {
            on_event.send(event).is_ok()
        })
        .map_err(|ServerStopping| Refusal::Stopping)
}

#[tauri::command]
async fn send<R: Runtime>(
    webview: Webview<R>,
    sessions: State<'_, Arc<Sessions>>,
    session: u64,
    text: String,
) -> Result<(), Refusal> {
    sessions.send(session, webview.label(), text).await
}

#[tauri::command]
async fn close<R: Runtime>(
    webview: Webview<R>,
    sessions: State<'_, Arc<Sessions>>,
    session: u64,
) -> Result<(), Refusal> {
    sessions.close(session, webview.label());
    Ok(())
}

/// The plugin that serves `server`'s sessions to an application's webviews.
///
/// A webview's sessions are served as the principal `principal` names for the
/// webview, and a webview it names none for is refused.
pub fn init<R, A>(
    server: Arc<ProjectionServer<A>>,
    principal: impl Fn(&Webview<R>) -> Option<Principal> + Send + Sync + 'static,
) -> TauriPlugin<R>
where
    R: Runtime,
    A: ProjectionHost<Failure = RpcFailure> + Send + 'static,
    A::Snapshot: 'static,
    A::Patch: Sync + 'static,
    A::Delivery: Sync + 'static,
    A::MutationResult: 'static,
    A::CommandResult: 'static,
    A::Announcement: 'static,
{
    let sessions = Sessions::new(move |incoming, outgoing, principal| {
        Arc::clone(&server)
            .try_serve_frames(incoming, outgoing, principal)
            .map(|serving| Box::pin(serving) as Serving)
    });
    let (loading, destroyed) = (Arc::clone(&sessions), Arc::clone(&sessions));
    Builder::new(PLUGIN)
        .invoke_handler(tauri::generate_handler![open, send, close])
        .setup(move |app, _| {
            app.manage(sessions);
            app.manage(Principals::<R>(Box::new(principal)));
            Ok(())
        })
        .on_page_load(move |webview, payload| {
            if payload.event() == PageLoadEvent::Started {
                loading.end_webview(webview.label());
            }
        })
        .on_event(move |_, event| {
            if let RunEvent::WindowEvent {
                label,
                event: WindowEvent::Destroyed,
                ..
            } = event
            {
                destroyed.end_window(label);
            }
        })
        .build()
}

/// The plugin's commands as functions, for Clerkenwell's own tests. Tauri's
/// test runtime runs no script and reports no page load and no destroyed
/// window.
#[cfg(feature = "testing")]
pub mod testing {
    use std::sync::Arc;

    use tauri::ipc::{Channel, InvokeResponseBody};
    use tauri::{Manager, Runtime, Webview};

    use super::Sessions;

    /// A refusal as a webview's script receives it.
    fn refusal(refusal: super::Refusal) -> String {
        serde_json::to_value(refusal)
            .ok()
            .and_then(|code| code.as_str().map(str::to_owned))
            .unwrap_or_default()
    }

    /// Calls `open` as `webview`. `on_message` takes each message the session
    /// sends on its channel, as the JSON the webview's script receives.
    pub async fn open<R: Runtime>(
        webview: &Webview<R>,
        on_message: impl Fn(String) + Send + Sync + 'static,
    ) -> Result<u64, String> {
        let channel = Channel::new(move |body| {
            if let InvokeResponseBody::Json(message) = body {
                on_message(message);
            }
            Ok(())
        });
        super::open(webview.clone(), webview.state(), webview.state(), channel)
            .await
            .map_err(refusal)
    }

    /// Calls `send` as `webview`.
    pub async fn send<R: Runtime>(
        webview: &Webview<R>,
        session: u64,
        text: String,
    ) -> Result<(), String> {
        super::send(webview.clone(), webview.state(), session, text)
            .await
            .map_err(refusal)
    }

    /// Calls `close` as `webview`.
    pub async fn close<R: Runtime>(webview: &Webview<R>, session: u64) -> Result<(), String> {
        super::close(webview.clone(), webview.state(), session)
            .await
            .map_err(refusal)
    }

    /// What the plugin does when `webview` starts to load a page.
    pub fn page_loading<R: Runtime>(webview: &Webview<R>) {
        webview
            .state::<Arc<Sessions>>()
            .end_webview(webview.label());
    }

    /// What the plugin does when the window labelled `window` is destroyed.
    pub fn window_destroyed<R: Runtime>(app: &impl Manager<R>, window: &str) {
        app.state::<Arc<Sessions>>().end_window(window);
    }
}
