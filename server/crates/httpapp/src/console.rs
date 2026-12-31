use std::fs::Metadata;
use std::io::{ErrorKind, SeekFrom};
use std::ops::Range;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use async_trait::async_trait;
use futures::TryStreamExt;
use http::header::{self, HeaderMap, HeaderName, HeaderValue};
use http::{Method, Request, Response, StatusCode};
use http_body_util::{BodyExt, StreamBody};
use hyper::body::Frame;
use tokio::fs::File;
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio_util::io::ReaderStream;

use crate::local::{Body, Service, respond};
use crate::url::decode_uri_component;

/// Serves the user's own screen on the same origin as the API: /health, /api and every path under /api/ go to the API,
/// and any other path is the file of the screen's directory it names, or the directory's index.html when it names none,
/// for a screen may route its own paths. Without a screen in the directory such a path is not found. A path never names
/// a file outside the directory.
pub struct Console {
    api: Arc<dyn Service>,
    web: PathBuf,
}

impl Console {
    pub fn new(api: Arc<dyn Service>, web: impl Into<PathBuf>) -> Console {
        Console { api, web: web.into() }
    }

    /// The screen's file the path names. Only the names of the path count, so none of it leads out of the directory.
    async fn file(&self, path: &str) -> PathBuf {
        let names = Path::new(path).components().filter(|component| matches!(component, Component::Normal(_)));
        let named = self.web.join(names.collect::<PathBuf>());
        match tokio::fs::metadata(&named).await {
            Ok(found) if !found.is_dir() => named,
            _ => self.web.join("index.html"),
        }
    }
}

#[async_trait]
impl Service for Console {
    async fn answer(&self, request: Request<Body>) -> Response<Body> {
        let Some(path) = decode_uri_component(request.uri().path()) else {
            return text(StatusCode::BAD_REQUEST, "invalid URL path\n");
        };
        if path == "/health" || path == "/api" || path.starts_with("/api/") {
            return self.api.answer(request).await;
        }
        if path.split(['/', '\\']).any(|segment| segment == "..") {
            return text(StatusCode::BAD_REQUEST, "invalid URL path\n");
        }
        // One address for one page: the directory's own.
        if path.ends_with("/index.html") {
            return moved(request.uri().query());
        }
        serve_file(&self.file(&path).await, request.method(), request.headers()).await.unwrap_or_else(|error| {
            match error.kind() {
                ErrorKind::NotFound => text(StatusCode::NOT_FOUND, "404 page not found\n"),
                ErrorKind::PermissionDenied => text(StatusCode::FORBIDDEN, "403 Forbidden\n"),
                _ => text(StatusCode::INTERNAL_SERVER_ERROR, "500 Internal Server Error\n"),
            }
        })
    }
}

fn text(status: StatusCode, text: &'static str) -> Response<Body> {
    let mut response = respond(status, text);
    set(&mut response, header::CONTENT_TYPE, "text/plain; charset=utf-8");
    response
}

/// The redirect of a directory's index.html to the directory.
fn moved(query: Option<&str>) -> Response<Body> {
    let mut response = respond(StatusCode::MOVED_PERMANENTLY, "");
    let location = query.map_or("./".to_owned(), |query| format!("./?{query}"));
    set(&mut response, header::LOCATION, &location);
    response
}

fn set(response: &mut Response<Body>, name: HeaderName, value: &str) {
    if let Ok(value) = HeaderValue::from_str(value) {
        response.headers_mut().insert(name, value);
    }
}

/// Answers a file: whole, the one part a Range header asks for, or nothing when the client's copy is still current.
async fn serve_file(path: &Path, method: &Method, headers: &HeaderMap) -> std::io::Result<Response<Body>> {
    let mut file = File::open(path).await?;
    let found = file.metadata().await?;
    if found.is_dir() {
        return Err(ErrorKind::NotFound.into());
    }
    let modified = seconds(&found);
    if is_current(headers, modified) {
        let mut response = respond(StatusCode::NOT_MODIFIED, "");
        set_modified(&mut response, modified);
        return Ok(response);
    }
    let part = match part(headers, found.len(), modified) {
        Part::Whole => None,
        Part::Range(range) => Some(range),
        Part::Unsatisfiable => {
            let mut response = respond(StatusCode::RANGE_NOT_SATISFIABLE, "");
            set(&mut response, header::CONTENT_RANGE, &format!("bytes */{}", found.len()));
            return Ok(response);
        }
    };
    let sent = part.clone().unwrap_or(0..found.len());
    let mut response = respond(StatusCode::OK, "");
    if let Some(range) = part {
        *response.status_mut() = StatusCode::PARTIAL_CONTENT;
        let stated = format!("bytes {}-{}/{}", range.start, range.end - 1, found.len());
        set(&mut response, header::CONTENT_RANGE, &stated);
    }
    set(&mut response, header::CONTENT_TYPE, content_type(path));
    set(&mut response, header::ACCEPT_RANGES, "bytes");
    set(&mut response, header::CONTENT_LENGTH, &(sent.end - sent.start).to_string());
    set_modified(&mut response, modified);
    if method != Method::HEAD {
        file.seek(SeekFrom::Start(sent.start)).await?;
        let frames = ReaderStream::new(file.take(sent.end - sent.start)).map_ok(Frame::data);
        *response.body_mut() = BodyExt::map_err(StreamBody::new(frames), Into::into).boxed_unsync();
    }
    Ok(response)
}

/// When the file changed last, to the second, as HTTP states times.
fn seconds(found: &Metadata) -> Option<u64> {
    Some(found.modified().ok()?.duration_since(SystemTime::UNIX_EPOCH).ok()?.as_secs())
        .filter(|seconds| *seconds > 0)
}

fn set_modified(response: &mut Response<Body>, modified: Option<u64>) {
    if let Some(modified) = modified {
        let at = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(modified);
        set(response, header::LAST_MODIFIED, &httpdate::fmt_http_date(at));
    }
}

/// The time a header states, in seconds since the epoch.
fn time(headers: &HeaderMap, name: HeaderName) -> Option<u64> {
    let at = httpdate::parse_http_date(headers.get(name)?.to_str().ok()?).ok()?;
    Some(at.duration_since(SystemTime::UNIX_EPOCH).ok()?.as_secs())
}

/// Whether the client's copy is the file as it is.
fn is_current(headers: &HeaderMap, modified: Option<u64>) -> bool {
    // The files have no entity tag, so none the client names is current, and it goes before the time.
    !headers.contains_key(header::IF_NONE_MATCH)
        && matches!((time(headers, header::IF_MODIFIED_SINCE), modified), (Some(held), Some(modified)) if modified <= held)
}

enum Part {
    Whole,
    Range(Range<u64>),
    Unsatisfiable,
}

/// The part of the file the Range header asks for. A header of another form, one that asks for several parts, or one for
/// a file that has changed since asks for the whole.
fn part(headers: &HeaderMap, length: u64, modified: Option<u64>) -> Part {
    let same = !headers.contains_key(header::IF_RANGE)
        || (modified.is_some() && time(headers, header::IF_RANGE) == modified);
    let Some((first, last)) = headers
        .get(header::RANGE)
        .filter(|_| same && length > 0)
        .and_then(|value| value.to_str().ok()?.strip_prefix("bytes=")?.split_once('-'))
    else {
        return Part::Whole;
    };
    let range = match (first.trim().parse::<u64>(), last.trim().parse::<u64>()) {
        (Ok(first), Ok(last)) if first <= last => first..last.saturating_add(1).min(length),
        (Ok(first), Err(_)) if last.trim().is_empty() => first..length,
        (Err(_), Ok(count)) if first.trim().is_empty() => length.saturating_sub(count)..length,
        _ => return Part::Whole,
    };
    if range.is_empty() { Part::Unsatisfiable } else { Part::Range(range) }
}

/// The media type of a screen's file by its extension.
fn content_type(path: &Path) -> &'static str {
    let extension =
        path.extension().and_then(|extension| extension.to_str()).unwrap_or_default().to_ascii_lowercase();
    match extension.as_str() {
        "html" | "htm" => "text/html; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "json" => "application/json",
        "wasm" => "application/wasm",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "ico" => "image/vnd.microsoft.icon",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        "mp3" => "audio/mpeg",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "pdf" => "application/pdf",
        "xml" => "text/xml; charset=utf-8",
        "txt" | "text" | "map" | "webmanifest" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}
