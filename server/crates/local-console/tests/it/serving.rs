use std::io::Write;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use http::{HeaderMap, Method, Request, Response, StatusCode, header};
use httpc::testing::Server;
use httpc::{Client, HttpClient, Options};
use local_console::{console, parse};
use logging::Log;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

const PAGE: &str = "<!doctype html>console";
const READY: &str = r#"{"ready":true}"#;

/// The requests an API was sent.
type Sent = Arc<Mutex<Vec<(Method, String, HeaderMap, Bytes)>>>;

/// An API that records what it was sent and answers with a cookie.
async fn api() -> (Server, Sent) {
    let sent = Sent::default();
    let seen = sent.clone();
    let server = Server::start(move |request: Request<Bytes>| {
        let (head, body) = request.into_parts();
        seen.lock().unwrap().push((head.method, head.uri.to_string(), head.headers, body));
        std::future::ready(Ok(Response::builder()
            .header(header::SET_COOKIE, "milo_session=s; Path=/; HttpOnly")
            .header(header::SET_COOKIE, "other=; Path=/")
            .header("x-only-here", "1")
            .header(header::CONNECTION, "x-only-here")
            .body(READY.into())
            .unwrap()))
    })
    .await;
    (server, sent)
}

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

#[derive(Clone, Default)]
struct Lines(Arc<Mutex<Vec<u8>>>);

impl Write for Lines {
    fn write(&mut self, line: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(line);
        Ok(line.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Lines {
    fn text(&self) -> String {
        String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
    }
}

/// A served console.
struct Served {
    address: SocketAddr,
    log: Lines,
    stop: oneshot::Sender<()>,
    ended: JoinHandle<()>,
}

struct Answer {
    status: StatusCode,
    headers: HeaderMap,
    body: String,
}

impl Served {
    async fn start(web: &Path, api: &str) -> Served {
        let settings = parse(&["serve", "--web", web.to_str().unwrap(), "--api", api]).unwrap();
        let log = Lines::default();
        let console = console(&settings.web, settings.api, Log::new(log.clone(), |_| None));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (stop, stopped) = oneshot::channel();
        let ended = tokio::spawn(httpapp::local::serve(listener, Arc::new(console), async {
            let _ = stopped.await;
        }));
        Served { address, log, stop, ended }
    }

    async fn send(&self, request: http::request::Builder, path: &str, body: impl Into<Bytes>) -> Answer {
        let request = request.uri(format!("http://{}{path}", self.address)).body(body.into()).unwrap();
        let answer = HttpClient::new(Options::default()).send(request).await.unwrap();
        let (head, body) = answer.into_parts();
        let body = body.read_all(1 << 20).await.unwrap();
        Answer { status: head.status, headers: head.headers, body: String::from_utf8(body.to_vec()).unwrap() }
    }

    async fn get(&self, path: &str) -> (u16, String) {
        let answer = self.send(Request::builder(), path, "").await;
        (answer.status.as_u16(), answer.body)
    }
}

#[tokio::test]
async fn the_paths_of_the_api_reach_it_as_the_browser_sent_them_and_its_answer_comes_back() {
    let ((api, sent), root) = (api().await, screen());
    let served = Served::start(&root.path().join("web"), api.url()).await;

    let request = Request::builder()
        .method(Method::POST)
        .header(header::HOST, "127.0.0.1:4311")
        .header(header::COOKIE, "milo_session=a; other=b")
        .header(header::ORIGIN, "http://127.0.0.1:4311")
        .header("x-forwarded-for", "10.0.0.1")
        .header("x-hop", "1")
        .header(header::CONNECTION, "x-hop");
    let answer = served.send(request, "/api/session?next=%2Fprojects&a;b", r#"{"token":"t"}"#).await;
    assert_eq!((answer.status, answer.body.as_str()), (StatusCode::OK, READY));
    let cookies: Vec<_> = answer.headers.get_all(header::SET_COOKIE).iter().collect();
    assert_eq!(cookies, ["milo_session=s; Path=/; HttpOnly", "other=; Path=/"]);
    assert!(!answer.headers.contains_key("x-only-here"));
    assert_eq!(served.get("/health").await, (200, READY.to_owned()));
    assert_eq!(served.get("/api").await.0, 200);

    let sent = sent.lock().unwrap();
    let address = served.address.to_string();
    let targets: Vec<_> = sent
        .iter()
        .map(|(method, target, headers, body)| {
            (method.as_str(), target.as_str(), &headers[header::HOST], &body[..])
        })
        .map(|(method, target, host, body)| (method, target, host.to_str().unwrap(), body))
        .collect();
    assert_eq!(
        targets,
        [
            ("POST", "/api/session?next=%2Fprojects&a;b", "127.0.0.1:4311", &br#"{"token":"t"}"#[..]),
            ("GET", "/health", &address, b""),
            ("GET", "/api", &address, b""),
        ]
    );
    let headers = &sent[0].2;
    assert_eq!(headers[header::COOKIE], "milo_session=a; other=b");
    assert_eq!(headers[header::ORIGIN], "http://127.0.0.1:4311");
    // What belongs to one connection stays there, and nobody is vouched for.
    assert!(!headers.contains_key("x-hop") && !headers.contains_key("x-forwarded-for"));
    assert!(!sent[1].2.contains_key(header::COOKIE) && !sent[1].2.contains_key(header::ORIGIN));
}

/// A body past what the API reads still reaches it past its limit, so that the API is the one to refuse it.
#[tokio::test]
async fn a_body_past_the_limit_of_the_api_reaches_it_past_the_limit() {
    let ((api, sent), root) = (api().await, tempfile::tempdir().unwrap());
    let served = Served::start(root.path(), api.url()).await;
    served
        .send(Request::builder().method(Method::POST), "/api/session", vec![b'x'; httpapp::BODY_LIMIT + 1000])
        .await;
    let sent = sent.lock().unwrap();
    assert!(sent[0].3.len() > httpapp::BODY_LIMIT);
    assert_eq!(sent[0].2[header::CONTENT_LENGTH], sent[0].3.len().to_string());
}

/// Every other path is the screen's file it names, or its index for a path the screen routes itself.
#[tokio::test]
async fn the_screen_is_served_from_its_built_files_only() {
    let ((api, sent), root) = (api().await, screen());
    let served = Served::start(&root.path().join("web"), api.url()).await;
    assert_eq!(served.get("/assets/a.js").await, (200, "export const a = 1".to_owned()));
    for path in ["/projects/1", "/", "/assets", "/apis", "/healthz"] {
        assert_eq!(served.get(path).await, (200, PAGE.to_owned()), "{path}");
    }
    // Paths that climb out of the directory, escaped or as no client would clean them.
    for path in ["/..%2foutside.txt", "/../outside.txt", "/assets/../../outside.txt", "/%2e%2e/outside.txt"] {
        let mut stream = TcpStream::connect(served.address).await.unwrap();
        let request = format!("GET {path} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n");
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut answer = String::new();
        stream.read_to_string(&mut answer).await.unwrap();
        assert!(answer.starts_with("HTTP/1.1 ") && !answer.ends_with("outside"), "{path}: {answer}");
    }
    assert!(sent.lock().unwrap().is_empty());
}

#[tokio::test]
async fn without_a_screen_only_the_api_answers_and_a_later_one_is_served() {
    let ((api, _), web) = (api().await, tempfile::tempdir().unwrap());
    let served = Served::start(web.path(), api.url()).await;
    for path in ["/", "/projects/1"] {
        assert_eq!(served.get(path).await.0, 404, "{path}");
    }
    assert_eq!(served.get("/api/session").await, (200, READY.to_owned()));
    std::fs::write(web.path().join("index.html"), "<!doctype html>mine").unwrap();
    assert_eq!(served.get("/").await, (200, "<!doctype html>mine".to_owned()));
}

#[tokio::test]
async fn an_api_that_does_not_answer_is_a_bad_gateway_and_a_line_without_its_cause() {
    let web = tempfile::tempdir().unwrap();
    let api = Server::start(|_: Request<Bytes>| {
        std::future::ready(Err(httpc::Error::unanswered(std::io::Error::other("no answer"))))
    })
    .await;
    let served = Served::start(web.path(), api.url()).await;
    assert_eq!(served.get("/api/session?code=secret").await, (502, String::new()));
    let log = served.log.text();
    assert!(log.contains(r#""level":"WARN","msg":"milo_console_api_unavailable"}"#), "{log}");
    assert!(!log.contains("secret"));
}

#[tokio::test]
async fn the_console_ends_when_it_is_told_to_stop() {
    let ((api, _), web) = (api().await, tempfile::tempdir().unwrap());
    let served = Served::start(web.path(), api.url()).await;
    assert_eq!(served.get("/health").await.0, 200);
    served.stop.send(()).unwrap();
    served.ended.await.unwrap();
    assert!(TcpStream::connect(served.address).await.is_err());
}
