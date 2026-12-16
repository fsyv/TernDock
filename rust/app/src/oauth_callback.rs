mod page;

use std::convert::Infallible;
use std::io;
use std::net::Ipv4Addr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use http_body_util::Full;
use hyper::{
    Method, Request, Response, StatusCode,
    body::{Bytes, Incoming},
    header,
    server::conn::http1,
    service::service_fn,
};
use hyper_util::rt::{TokioIo, TokioTimer};
use serde::Serialize;
use subtle::ConstantTimeEq;
use tauri::{Manager, WebviewWindow};
use tokio::net::TcpListener;
use tokio::sync::{Semaphore, oneshot};
use tokio::time::Instant;
use tokio_util::sync::{CancellationToken, DropGuard};
use url::Url;
use uuid::Uuid;

use crate::app_lock::AppLock;
use page::{Page, response};

const CALLBACK_PATH: &str = "/oauth/callback";
const PREFERRED_PORT: u16 = 45678;
// Leave time for first-time sign-in and verification on another device.
// Cancelling or starting another attempt still closes the listener immediately.
const SESSION_TIMEOUT: Duration = Duration::from_secs(15 * 60);
const CONNECTION_TIMEOUT: Duration = Duration::from_secs(8);
const CANCELLED: &str = "OAuth flow cancelled";
const NOT_PREPARED: &str = "OAuth callback server not prepared";

#[derive(Clone, Default)]
pub struct OAuthCallback(Arc<Mutex<Option<Session>>>);

struct Session {
    id: String,
    stop: CancellationToken,
    closed: CancellationToken,
    phase: Phase,
}

enum Phase {
    Binding,
    Listening { port: u16, waiter: Option<Waiter> },
    Cancelled,
}

struct Waiter {
    state: Option<String>,
    reply: oneshot::Sender<Result<Authorization, String>>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Prepared {
    session_id: String,
    port: u16,
    redirect_uri: String,
}

#[derive(Serialize)]
pub struct Authorization {
    code: String,
    state: Option<String>,
}

impl Session {
    fn finish(self, result: Result<Authorization, String>) -> CancellationToken {
        self.stop.cancel();
        if let Phase::Listening {
            waiter: Some(waiter),
            ..
        } = self.phase
        {
            let _ = waiter.reply.send(result);
        }
        self.closed
    }
}

struct CallbackRequest {
    code: Option<String>,
    state: Option<String>,
    error: Option<String>,
    description: Option<String>,
}

impl CallbackRequest {
    fn from_query(query: &str) -> Self {
        let mut request = Self {
            code: None,
            state: None,
            error: None,
            description: None,
        };
        for (key, value) in url::form_urlencoded::parse(query.as_bytes()) {
            let field = match key.as_ref() {
                "code" => &mut request.code,
                "state" => &mut request.state,
                "error" => &mut request.error,
                "error_description" => &mut request.description,
                _ => continue,
            };
            if field.is_none() {
                *field = Some(value.into_owned());
            }
        }
        request
    }

    fn authorize(self, expected_state: Option<&str>) -> (String, Result<Authorization, String>) {
        if let Some(error) = self.error.filter(|error| !error.is_empty()) {
            let detail = self
                .description
                .filter(|description| !description.is_empty())
                .unwrap_or(error);
            return (Page::ProviderError(&detail).render(), Err(detail));
        }
        let Some(code) = self.code.filter(|code| !code.is_empty()) else {
            return (
                Page::MissingCode.render(),
                Err("Missing authorization code".into()),
            );
        };
        if let Some(expected) = expected_state
            && !self
                .state
                .as_deref()
                .is_some_and(|state| bool::from(state.as_bytes().ct_eq(expected.as_bytes())))
        {
            return (
                Page::StateMismatch.render(),
                Err("State mismatch - possible CSRF attack".into()),
            );
        }
        (
            Page::Complete.render(),
            Ok(Authorization {
                code,
                state: self.state,
            }),
        )
    }
}

async fn bind() -> io::Result<TcpListener> {
    match TcpListener::bind((Ipv4Addr::LOCALHOST, PREFERRED_PORT)).await {
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::AddrInUse | io::ErrorKind::PermissionDenied
            ) =>
        {
            TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await
        }
        result => result,
    }
}

impl OAuthCallback {
    async fn prepare(&self) -> Result<Prepared, String> {
        let deadline = Instant::now() + SESSION_TIMEOUT;
        let id = format!("oauth-{}", Uuid::new_v4());
        let stop = CancellationToken::new();
        let closed = CancellationToken::new();
        let listener_guard = closed.clone().drop_guard();
        let previous = self.0.lock().unwrap().replace(Session {
            id: id.clone(),
            stop: stop.clone(),
            closed,
            phase: Phase::Binding,
        });
        let previous_closed = previous.map(|previous| previous.finish(Err(CANCELLED.into())));
        // Give the previous listener a chance to release the preferred port before binding again.
        let started = async {
            if let Some(previous_closed) = previous_closed {
                previous_closed.cancelled().await;
            }
            tokio::task::yield_now().await;
            bind().await
        };
        let listener = match tokio::select! {
            biased;
            _ = stop.cancelled() => return Err(CANCELLED.into()),
            result = started => result,
        } {
            Ok(listener) => listener,
            Err(error) => {
                self.expire(&id, &error.to_string());
                return Err(error.to_string());
            }
        };
        let port = match listener.local_addr() {
            Ok(address) => address.port(),
            Err(error) => {
                self.expire(&id, &error.to_string());
                return Err(error.to_string());
            }
        };
        {
            let mut state = self.0.lock().unwrap();
            let session = state
                .as_mut()
                .filter(|session| session.id == id)
                .ok_or(CANCELLED)?;
            session.phase = Phase::Listening { port, waiter: None };
        }
        let manager = self.clone();
        let session_id = id.clone();
        let control = crate::loopback_control::register(port);
        tokio::spawn(async move {
            let _control = control;
            manager
                .serve(listener, session_id, port, stop, listener_guard, deadline)
                .await
        });
        Ok(Prepared {
            session_id: id,
            port,
            redirect_uri: format!("http://127.0.0.1:{port}{CALLBACK_PATH}"),
        })
    }

    fn arm(
        &self,
        id: Option<&str>,
        expected_state: Option<String>,
    ) -> Result<oneshot::Receiver<Result<Authorization, String>>, String> {
        let mut state = self.0.lock().unwrap();
        let session = state.as_mut().ok_or(NOT_PREPARED)?;
        if id.is_some_and(|id| id != session.id) {
            return Err(CANCELLED.into());
        }
        match &mut session.phase {
            Phase::Binding => Err(NOT_PREPARED.into()),
            Phase::Cancelled => {
                state.take();
                Err(CANCELLED.into())
            }
            Phase::Listening { waiter, .. } => {
                if waiter.is_some() {
                    return Err("An OAuth callback is already in progress".into());
                }
                let (reply, receiver) = oneshot::channel();
                *waiter = Some(Waiter {
                    state: expected_state.filter(|state| !state.is_empty()),
                    reply,
                });
                Ok(receiver)
            }
        }
    }

    fn cancel(&self, id: Option<&str>) -> Option<CancellationToken> {
        let mut state = self.0.lock().unwrap();
        let session = state.as_mut()?;
        if id.is_some_and(|id| id != session.id) {
            return None;
        }
        if matches!(
            session.phase,
            Phase::Listening { waiter: None, .. } | Phase::Cancelled
        ) {
            session.phase = Phase::Cancelled;
            session.stop.cancel();
            return Some(session.closed.clone());
        }
        state
            .take()
            .map(|session| session.finish(Err(CANCELLED.into())))
    }

    pub fn shutdown(&self) {
        if let Some(session) = self.0.lock().unwrap().take() {
            session.finish(Err(CANCELLED.into()));
        }
    }

    pub fn is_callback_url(&self, url: &Url) -> bool {
        if url.scheme() != "http"
            || !matches!(url.host_str(), Some("127.0.0.1" | "localhost"))
            || url.path() != CALLBACK_PATH
        {
            return false;
        }
        self.0.lock().unwrap().as_ref().is_some_and(|session| {
            matches!(session.phase, Phase::Listening { port, .. } if url.port() == Some(port))
        })
    }

    fn expire(&self, id: &str, error: &str) {
        let mut state = self.0.lock().unwrap();
        if state.as_ref().is_some_and(|session| session.id == id) {
            state.take().unwrap().finish(Err(error.into()));
        }
    }

    async fn serve(
        &self,
        listener: TcpListener,
        id: String,
        port: u16,
        stop: CancellationToken,
        listener_guard: DropGuard,
        deadline: Instant,
    ) {
        let limit = Arc::new(Semaphore::new(16));
        let expire = loop {
            let stream = tokio::select! {
                biased;
                _ = stop.cancelled() => break None,
                _ = tokio::time::sleep_until(deadline) => break Some("OAuth timeout - user did not complete authorization in time".into()),
                accepted = listener.accept() => match accepted {
                    Ok((stream, _)) => stream,
                    Err(error) => break Some(error.to_string()),
                },
            };
            let Ok(permit) = limit.clone().try_acquire_owned() else {
                continue;
            };
            let manager = self.clone();
            let id = id.clone();
            tokio::spawn(async move {
                let _permit = permit;
                let service = service_fn(|request| {
                    let response = manager.respond(&id, port, request);
                    async { Ok::<_, Infallible>(response) }
                });
                let connection = http1::Builder::new()
                    .keep_alive(false)
                    .max_buf_size(16 * 1024)
                    .timer(TokioTimer::new())
                    .header_read_timeout(Duration::from_secs(5))
                    .serve_connection(TokioIo::new(stream), service);
                let _ = tokio::time::timeout(CONNECTION_TIMEOUT, connection).await;
            });
        };
        drop(listener);
        drop(listener_guard);
        if let Some(error) = expire {
            self.expire(&id, &error);
        }
    }

    fn respond(&self, id: &str, port: u16, request: Request<Incoming>) -> Response<Full<Bytes>> {
        if request.method() != Method::GET || request.uri().path() != CALLBACK_PATH {
            return response(StatusCode::NOT_FOUND, "<h1>404 Not Found</h1>");
        }
        let valid_host = request
            .headers()
            .get(header::HOST)
            .and_then(|host| host.to_str().ok())
            .and_then(|host| host.rsplit_once(':'))
            .is_some_and(|(host, received_port)| {
                (host == "127.0.0.1" || host.eq_ignore_ascii_case("localhost"))
                    && received_port.parse() == Ok(port)
            });
        if !valid_host {
            return response(StatusCode::BAD_REQUEST, "<h1>400 Bad Request</h1>");
        }
        let mut state = self.0.lock().unwrap();
        let Some(Phase::Listening {
            waiter: Some(waiter),
            ..
        }) = state
            .as_ref()
            .filter(|session| session.id == id)
            .map(|session| &session.phase)
        else {
            return response(StatusCode::OK, Page::NotReady.render());
        };
        let (page, result) = CallbackRequest::from_query(request.uri().query().unwrap_or_default())
            .authorize(waiter.state.as_deref());
        state.take().unwrap().finish(result);
        response(StatusCode::OK, page)
    }
}

#[tauri::command]
pub async fn oauth_prepare(window: WebviewWindow) -> Result<Prepared, String> {
    window.state::<AppLock>().require_unlocked()?;
    window.state::<OAuthCallback>().prepare().await
}

#[tauri::command]
pub async fn oauth_await(
    window: WebviewWindow,
    expected_state: Option<String>,
    session_id: Option<String>,
) -> Result<Authorization, String> {
    window.state::<AppLock>().require_unlocked()?;
    let receiver = window
        .state::<OAuthCallback>()
        .arm(session_id.as_deref(), expected_state)?;
    receiver.await.map_err(|_| CANCELLED.to_string())?
}

#[tauri::command]
pub async fn oauth_cancel(window: WebviewWindow, session_id: Option<String>) {
    let closed = window
        .state::<OAuthCallback>()
        .cancel(session_id.as_deref());
    if let Some(closed) = closed {
        closed.cancelled().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn concurrent_prepare_and_cancel_release_the_replaced_callback() {
        let callback = OAuthCallback::default();
        let (old, new) = tokio::join!(callback.prepare(), callback.prepare());
        assert!(matches!(old, Err(error) if error == CANCELLED));
        let new = new.unwrap();
        let url = Url::parse(&new.redirect_uri).unwrap();
        assert!(callback.is_callback_url(&url));
        let receiver = callback
            .arm(Some(&new.session_id), Some("state".into()))
            .unwrap();
        let later = callback.prepare().await.unwrap();
        assert!(matches!(receiver.await.unwrap(), Err(error) if error == CANCELLED));
        assert!(callback.cancel(Some(&new.session_id)).is_none());
        callback
            .cancel(Some(&later.session_id))
            .unwrap()
            .cancelled()
            .await;
        // A concurrent fork (e.g. the login-shell test) can briefly inherit
        // a closed listener until exec. Still require reuse of the exact port.
        let deadline = Instant::now() + Duration::from_millis(250);
        loop {
            match TcpListener::bind((Ipv4Addr::LOCALHOST, later.port)).await {
                Ok(_) => break,
                Err(err)
                    if cfg!(target_os = "macos")
                        && err.kind() == io::ErrorKind::AddrInUse
                        && Instant::now() < deadline =>
                {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                Err(err) => panic!("cannot rebind cancelled OAuth port {}: {err}", later.port),
            }
        }
        assert!(
            matches!(callback.arm(Some(&later.session_id), None), Err(error) if error == CANCELLED)
        );
    }
}
