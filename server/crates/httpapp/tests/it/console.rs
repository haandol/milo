use std::path::Path;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use http::{HeaderMap, StatusCode, header};
use http_body_util::{BodyExt, Empty};
use httpapp::Console;
use httpapp::local::{Body, Service};
use tempfile::TempDir;

/// An API that records the targets it was asked for.
#[derive(Default)]
struct Api(Mutex<Vec<String>>);

#[async_trait]
impl Service for Api {
    async fn answer(&self, request: http::Request<Body>) -> http::Response<Body> {
        self.0.lock().unwrap().push(request.uri().to_string());
        http::Response::builder().status(StatusCode::IM_A_TEAPOT).body(nothing()).unwrap()
    }
}

fn nothing() -> Body {
    Empty::new().map_err(|never| match never {}).boxed_unsync()
}

const PAGE: &str = "<!doctype html>console";

/// A screen of two files, and a file beside it that no path may name.
fn screen() -> TempDir {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(root.path().join("web/assets")).unwrap();
    for (name, text) in
        [("web/index.html", PAGE), ("web/assets/a.js", "export const a = 1"), ("outside.txt", "outside")]
    {
        std::fs::write(root.path().join(name), text).unwrap();
    }
    root
}

struct Got {
    status: u16,
    headers: HeaderMap,
    body: String,
}

impl Got {
    fn header(&self, name: header::HeaderName) -> &str {
        self.headers.get(name).map_or("", |value| value.to_str().unwrap())
    }
}

async fn send(console: &Console, target: &str, headers: &[(header::HeaderName, &str)]) -> Got {
    let mut request = http::Request::builder().uri(target);
    for (name, value) in headers {
        request = request.header(name, *value);
    }
    let answer = console.answer(request.body(nothing()).unwrap()).await;
    let (status, headers) = (answer.status().as_u16(), answer.headers().clone());
    let body = answer.into_body().collect().await.unwrap().to_bytes();
    Got { status, headers, body: String::from_utf8(body.to_vec()).unwrap() }
}

async fn get(console: &Console, target: &str) -> (u16, String) {
    let got = send(console, target, &[]).await;
    (got.status, got.body)
}

fn console(web: &Path) -> (Console, Arc<Api>) {
    let api = Arc::new(Api::default());
    (Console::new(api.clone(), web), api)
}

#[tokio::test]
async fn the_paths_of_the_api_reach_it_as_they_were_sent() {
    let root = screen();
    let (console, api) = console(&root.path().join("web"));
    let targets = ["/api/session?next=%2Fprojects", "/health", "/api", "/%61pi/x%2Fy"];
    for target in targets {
        assert_eq!(get(&console, target).await.0, 418, "{target}");
    }
    assert_eq!(*api.0.lock().unwrap(), targets);
}

/// Every other path is the screen's file it names, or its index for a path the screen routes itself.
#[tokio::test]
async fn the_screen_is_served_from_its_own_files_only() {
    let root = screen();
    let (console, api) = console(&root.path().join("web"));
    assert_eq!(get(&console, "/assets/a.js").await, (200, "export const a = 1".to_owned()));
    for target in ["/", "/projects/1", "/assets", "/apis", "/healthz", "/index.html/x", "/a%00b"] {
        assert_eq!(get(&console, target).await, (200, PAGE.to_owned()), "{target}");
    }
    for target in
        ["/../outside.txt", "/..%2foutside.txt", "/assets/..%2F..%2Foutside.txt", "/..%5Coutside.txt", "/%zz"]
    {
        let (status, body) = get(&console, target).await;
        assert_eq!((status, body.contains("outside")), (400, false), "{target}");
    }
    assert!(api.0.lock().unwrap().is_empty());
}

#[tokio::test]
async fn without_a_screen_only_the_api_answers() {
    let root = tempfile::tempdir().unwrap();
    let (console, _) = console(root.path());
    for target in ["/", "/projects/1"] {
        assert_eq!(get(&console, target).await.0, 404, "{target}");
    }
    assert_eq!(get(&console, "/api/session").await.0, 418);
    // A screen put there later is served as it is.
    std::fs::write(root.path().join("index.html"), "mine").unwrap();
    assert_eq!(get(&console, "/").await, (200, "mine".to_owned()));
}

#[tokio::test]
async fn a_directorys_index_has_one_address() {
    let root = screen();
    let (console, _) = console(&root.path().join("web"));
    let moved = send(&console, "/index.html?a=1", &[]).await;
    assert_eq!((moved.status, moved.header(header::LOCATION)), (301, "./?a=1"));
}

#[tokio::test]
async fn a_file_states_its_type_and_is_not_sent_again_while_it_is_the_same() {
    let root = screen();
    let (console, _) = console(&root.path().join("web"));
    let first = send(&console, "/assets/a.js", &[]).await;
    assert_eq!(first.header(header::CONTENT_TYPE), "text/javascript; charset=utf-8");
    assert_eq!(first.header(header::CONTENT_LENGTH), "18");
    let modified = first.header(header::LAST_MODIFIED);
    let again = send(&console, "/assets/a.js", &[(header::IF_MODIFIED_SINCE, modified)]).await;
    assert_eq!((again.status, again.body.as_str()), (304, ""));
    let older =
        send(&console, "/assets/a.js", &[(header::IF_MODIFIED_SINCE, "Thu, 01 Jan 1970 00:00:01 GMT")]).await;
    assert_eq!(older.status, 200);
}

/// A browser plays a video by its parts.
#[tokio::test]
async fn a_part_of_a_file_is_answered() {
    let root = screen();
    let (console, _) = console(&root.path().join("web"));
    let cases = [
        ("bytes=0-5", 206, "export", "bytes 0-5/18"),
        ("bytes=13-", 206, "a = 1", "bytes 13-17/18"),
        ("bytes=-1", 206, "1", "bytes 17-17/18"),
        ("bytes=17-99", 206, "1", "bytes 17-17/18"),
        ("bytes=18-", 416, "", "bytes */18"),
        ("bytes=0-1,3-4", 200, "export const a = 1", ""),
        ("lines=1-2", 200, "export const a = 1", ""),
    ];
    for (range, status, body, stated) in cases {
        let got = send(&console, "/assets/a.js", &[(header::RANGE, range)]).await;
        assert_eq!(
            (got.status, got.body.as_str(), got.header(header::CONTENT_RANGE)),
            (status, body, stated),
            "{range}"
        );
    }
    let changed = [(header::RANGE, "bytes=0-5"), (header::IF_RANGE, "Thu, 01 Jan 1970 00:00:01 GMT")];
    assert_eq!(send(&console, "/assets/a.js", &changed).await.status, 200);
}
