use std::{
    convert::Infallible,
    io,
    net::TcpListener,
    ops::RangeInclusive,
    sync::{Arc, Mutex},
    time::Duration,
};

use futures_util::TryStreamExt;
use http_body_util::{BodyExt, Empty, StreamBody, combinators::UnsyncBoxBody};
use hyper::{
    Method, Request, Response, StatusCode,
    body::{Bytes, Frame, Incoming},
    header,
    server::conn::http1,
    service::service_fn,
};
use hyper_util::rt::{TokioIo, TokioTimer};
use tauri::{AppHandle, Manager};
use tokio::io::{AsyncReadExt, AsyncSeekExt, SeekFrom};
use tokio_util::io::ReaderStream;

use crate::app_lock::AppLock;

use super::store::{FileKind, Store};

type Body = UnsyncBoxBody<Bytes, io::Error>;

#[derive(Clone)]
pub(super) struct Media {
    pub address: std::net::SocketAddr,
    pub token: String,
}

impl Media {
    pub(super) fn url(&self, kind: FileKind, id: &str) -> String {
        let kind = if kind == FileKind::Video {
            "recording"
        } else {
            "thumbnail"
        };
        format!("http://{}/{kind}/{id}?token={}", self.address, self.token)
    }
}

pub(super) async fn serve(
    listener: TcpListener,
    media: Media,
    store: Arc<Mutex<Store>>,
    app: AppHandle,
) -> io::Result<()> {
    let listener = tokio::net::TcpListener::from_std(listener)?;
    let connections = Arc::new(tokio::sync::Semaphore::new(16));
    loop {
        let (stream, _) = listener.accept().await?;
        let Ok(permit) = connections.clone().try_acquire_owned() else {
            continue;
        };
        let (media, store, app) = (media.clone(), store.clone(), app.clone());
        tokio::spawn(async move {
            let _permit = permit;
            let requests = service_fn(|request| async {
                Ok::<_, Infallible>(respond(request, &media, &store, &app).await)
            });
            let _ = http1::Builder::new()
                .keep_alive(false)
                .max_buf_size(16 * 1024)
                .timer(TokioTimer::new())
                .header_read_timeout(Duration::from_secs(5))
                .serve_connection(TokioIo::new(stream), requests)
                .await;
        });
    }
}

fn range(header: &str, size: u64) -> Option<RangeInclusive<u64>> {
    let (start, end) = header.trim().strip_prefix("bytes=")?.split_once('-')?;
    if size == 0
        || !start
            .bytes()
            .chain(end.bytes())
            .all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    if start.is_empty() {
        let suffix: u64 = end.parse().ok()?;
        return (suffix > 0).then(|| size.saturating_sub(suffix)..=size - 1);
    }
    let start = start.parse::<u64>().ok()?;
    let end = if end.is_empty() {
        size - 1
    } else {
        end.parse::<u64>().ok()?.min(size - 1)
    };
    (start <= end).then_some(start..=end)
}

fn response(status: StatusCode, origin: Option<&str>) -> http::response::Builder {
    let response = Response::builder()
        .status(status)
        .header(header::CACHE_CONTROL, "private, no-store")
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .header("Cross-Origin-Resource-Policy", "cross-origin")
        .header("Referrer-Policy", "no-referrer");
    if let Some(origin) = origin {
        response
            .header(header::ACCESS_CONTROL_ALLOW_ORIGIN, origin)
            .header(
                header::ACCESS_CONTROL_EXPOSE_HEADERS,
                "Accept-Ranges, Content-Range",
            )
            .header(header::VARY, "Origin")
    } else {
        response
    }
}

fn empty() -> Body {
    Empty::new()
        .map_err(|impossible| match impossible {})
        .boxed_unsync()
}

async fn respond(
    request: Request<Incoming>,
    media: &Media,
    store: &Arc<Mutex<Store>>,
    app: &AppHandle,
) -> Response<Body> {
    let allowed = request
        .headers()
        .get(header::ORIGIN)
        .and_then(|value| value.to_str().ok());
    let origin = allowed.filter(|value| {
        matches!(
            *value,
            "http://tauri.localhost" | "https://tauri.localhost" | "tauri://localhost" | "null"
        )
    });
    let reject = |status| response(status, origin).body(empty()).unwrap();
    if origin.is_none() && request.headers().contains_key(header::ORIGIN) {
        return reject(StatusCode::FORBIDDEN);
    }
    if request
        .headers()
        .get(header::HOST)
        .and_then(|host| host.to_str().ok())
        != Some(&media.address.to_string())
        || !request
            .uri()
            .query()
            .and_then(|query| query.strip_prefix("token="))
            .is_some_and(|provided| {
                bool::from(subtle::ConstantTimeEq::ct_eq(
                    provided.as_bytes(),
                    media.token.as_bytes(),
                ))
            })
        || app.state::<AppLock>().require_unlocked().is_err()
    {
        return reject(StatusCode::FORBIDDEN);
    }
    if request.method() == Method::OPTIONS {
        return response(StatusCode::NO_CONTENT, origin)
            .header(header::ACCESS_CONTROL_ALLOW_METHODS, "GET, HEAD, OPTIONS")
            .header(header::ACCESS_CONTROL_ALLOW_HEADERS, "Range")
            .header("Access-Control-Allow-Private-Network", "true")
            .body(empty())
            .unwrap();
    }
    if !matches!(*request.method(), Method::GET | Method::HEAD) {
        return reject(StatusCode::METHOD_NOT_ALLOWED);
    }
    let Some((kind, id)) = request.uri().path().trim_start_matches('/').split_once('/') else {
        return reject(StatusCode::NOT_FOUND);
    };
    let (kind, content_type) = match kind {
        "recording" => (FileKind::Video, "video/webm"),
        "thumbnail" => (FileKind::Thumbnail, "image/jpeg"),
        _ => return reject(StatusCode::NOT_FOUND),
    };
    let (store, id) = (store.clone(), id.to_owned());
    let opened = tokio::task::spawn_blocking(move || {
        let file = store.lock().unwrap().open(&id, kind)?;
        let size = file.metadata()?.len();
        Ok::<_, io::Error>((file, size))
    })
    .await;
    let Ok(Ok((file, size))) = opened else {
        return reject(StatusCode::NOT_FOUND);
    };
    let mut file = tokio::fs::File::from_std(file);
    let (mut response, bytes) = if let Some(requested) = request.headers().get(header::RANGE) {
        let Some(range) = requested
            .to_str()
            .ok()
            .and_then(|header| range(header, size))
        else {
            return response(StatusCode::RANGE_NOT_SATISFIABLE, origin)
                .header(header::CONTENT_RANGE, format!("bytes */{size}"))
                .body(empty())
                .unwrap();
        };
        let (start, end) = range.into_inner();
        if file.seek(SeekFrom::Start(start)).await.is_err() {
            return reject(StatusCode::INTERNAL_SERVER_ERROR);
        }
        (
            response(StatusCode::PARTIAL_CONTENT, origin)
                .header(header::CONTENT_RANGE, format!("bytes {start}-{end}/{size}")),
            end - start + 1,
        )
    } else {
        (response(StatusCode::OK, origin), size)
    };
    response = response
        .header(header::CONTENT_TYPE, content_type)
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::CONTENT_LENGTH, bytes);
    let body = if request.method() == Method::HEAD {
        empty()
    } else {
        StreamBody::new(
            ReaderStream::with_capacity(file.take(bytes), 64 * 1024).map_ok(Frame::data),
        )
        .boxed_unsync()
    };
    response.body(body).unwrap()
}
