use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use base::err;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use bytes::Bytes;
use ctx::Ctx;
use futures::FutureExt;
use http::Response;
use httpapp::gateway::{Function, Server};
use httpapp::{Answer, Header, Request};
use jsjson::{Object, Value, arr, obj};
use logging::Log;
use sha2::{Digest, Sha256};

/// Keeps the log lines of a function.
#[derive(Clone, Default)]
struct Lines(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Lines {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().write(bytes)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Lines {
    fn log(&self) -> Log {
        Log::new(self.clone(), |_| None)
    }

    /// Takes the lines out, each without its time.
    fn take(&self) -> Vec<Object> {
        let written = std::mem::take(&mut *self.0.lock().unwrap());
        let line = |line: &str| {
            let mut line = jsjson::parse(line).unwrap().as_object().unwrap().clone();
            line.delete("time");
            line
        };
        String::from_utf8(written).unwrap().lines().map(line).collect()
    }
}

/// The only line about a request that could not be served. What was asked for and what went wrong is no part of it.
fn failure_line() -> Object {
    obj! { "level" => "ERROR", "msg" => "milo_api_request_failed", "code" => "internal_error" }
}

fn digest(body: &[u8]) -> String {
    hex::encode(Sha256::digest(body))
}

/// Stands in for the API: it counts and keeps the requests that reached it and answers the body it got, or what it was
/// given to answer.
#[derive(Default)]
struct Echo {
    requests: AtomicUsize,
    seen: Mutex<Option<Request>>,
    answer: Option<Answer>,
}

#[async_trait]
impl Server for Echo {
    async fn serve(&self, _: &Ctx, request: Request) -> Answer {
        self.requests.fetch_add(1, Ordering::Relaxed);
        let body = if request.body.is_empty() { "empty".into() } else { request.body.clone() };
        *self.seen.lock().unwrap() = Some(request);
        self.answer.clone().unwrap_or_else(|| Answer {
            status: 200,
            headers: headers([
                ("content-type", "application/octet-stream"),
                ("content-length", "5"),
                ("connection", "keep-alive"),
            ]),
            cookies: Vec::new(),
            body,
        })
    }
}

/// The names and values of the answer's headers.
fn head(answer: &Response<Bytes>) -> Vec<(&str, &str)> {
    answer.headers().iter().map(|(name, value)| (name.as_str(), value.to_str().unwrap())).collect()
}

fn headers<const N: usize>(headers: [(&'static str, &str); N]) -> Vec<Header> {
    headers.map(|(name, value)| Header { name, value: value.to_owned() }).into()
}

impl Echo {
    async fn answer(self: &Arc<Echo>, event: &Object) -> Response<Bytes> {
        let echo = self.clone();
        let function = Function::new(
            move |_| {
                let echo: Arc<dyn Server> = echo.clone();
                async { Ok(echo) }.boxed()
            },
            Lines::default().log(),
        );
        function.respond(&Ctx::background(), event.to_json().as_bytes()).await
    }

    /// The status of the answer to the event.
    async fn status(self: &Arc<Echo>, event: &Object) -> u16 {
        self.answer(event).await.status().as_u16()
    }

    fn requests(&self) -> usize {
        self.requests.load(Ordering::Relaxed)
    }

    /// The last request that reached the application.
    fn seen(&self) -> Request {
        self.seen.lock().unwrap().take().expect("a request reached the application")
    }
}

/// The Function URL event that CloudFront's signed call to /echo with the body makes. A request with a body states its
/// digest, as a management screen and the installation agent send it.
fn event(body: &[u8], encoded: bool) -> Object {
    let mut headers = obj! {
        "host" => "abcdefghijklmnopqrstuvwxyz012345.lambda-url.ap-northeast-1.on.aws",
        "authorization" => "AWS4-HMAC-SHA256 Credential=ASIA/20261208/ap-northeast-1/lambda/aws4_request, SignedHeaders=host;x-amz-date, Signature=0",
        "x-amz-date" => "20261208T000000Z",
        "x-amz-security-token" => "cloudfront-session",
    };
    let method = if body.is_empty() { "GET" } else { "POST" };
    if !body.is_empty() {
        headers.set("content-type", if encoded { "application/octet-stream" } else { "text/plain" });
        headers.set("x-amz-content-sha256", digest(body));
    }
    let text = if encoded { STANDARD.encode(body) } else { String::from_utf8(body.to_vec()).unwrap() };
    obj! {
        "version" => "2.0",
        "routeKey" => "$default",
        "rawPath" => "/echo",
        "rawQueryString" => "",
        "headers" => headers,
        "body" => text,
        "isBase64Encoded" => encoded,
        "requestContext" => obj! { "http" => obj! { "method" => method, "path" => "/echo" } },
    }
}

/// An event without a body and with one more header.
fn with_header(name: &str, value: impl Into<Value>) -> Object {
    let mut event = event(b"", false);
    event.object_mut("headers").unwrap().set(name, value);
    event
}

#[tokio::test]
async fn a_body_reaches_the_application_byte_for_byte() {
    let echo = Arc::new(Echo::default());
    let text = "한글 + é\n".as_bytes();
    for (body, encoded) in [(text, false), (text, true), (&[0, 255, 128, 13, 10, 42][..], true)] {
        let answer = echo.answer(&event(body, encoded)).await;
        assert_eq!((answer.status().as_u16(), &answer.body()[..]), (200, body));
        assert_eq!(echo.seen().body, body);
    }
}

#[tokio::test]
async fn the_signed_transport_and_every_forged_milo_header_are_removed() {
    let echo = Arc::new(Echo::default());
    let mut event = event(b"payload", false).with("cookies", arr!["session=first", "binding=second"]);
    let headers = event.object_mut("headers").unwrap();
    headers.set("x-milo-user", "forged").set("x-milo-original-authorization", "Bearer forged");
    echo.answer(&event).await;
    let mut seen: Vec<_> = echo.seen().headers.into_iter().collect();
    seen.sort();
    let expected =
        [("content-length", "7"), ("content-type", "text/plain"), ("cookie", "session=first; binding=second")];
    assert_eq!(seen, expected.map(|(name, value)| (name.to_owned(), value.to_owned())));
}

#[tokio::test]
async fn the_token_of_the_installation_agent_is_passed_on_unless_it_is_empty_or_repeated() {
    let echo = Arc::new(Echo::default());
    echo.answer(&with_header("X-Milo-Agent-Token", "agent.id.token")).await;
    assert_eq!(echo.seen().header("x-milo-agent-token"), Some("agent.id.token"));
    // A Function URL joins a header the viewer sent twice with a comma.
    for token in ["", " ", "\u{feff}", "one.two.three,four.five.six"] {
        assert_eq!(echo.status(&with_header("x-milo-agent-token", token)).await, 400, "{token:?}");
    }
    assert_eq!(echo.requests(), 1);
}

/// Only a call around the distribution sends an Authorization that is not CloudFront's signature.
#[tokio::test]
async fn another_authorization_than_the_signature_is_refused() {
    let echo = Arc::new(Echo::default());
    for authorization in ["Bearer bypass", "", "AWS4-HMAC-SHA256"] {
        assert_eq!(echo.status(&with_header("authorization", authorization)).await, 400, "{authorization:?}");
    }
    assert_eq!(echo.requests(), 0);
    let mut unsigned = event(b"", false);
    unsigned.object_mut("headers").unwrap().delete("authorization");
    assert_eq!(echo.status(&unsigned).await, 200, "the application authenticates the caller itself");
}

#[tokio::test]
async fn what_is_no_function_url_event_is_refused() {
    let echo = Arc::new(Echo::default());
    let rest = obj! {
        "httpMethod" => "GET",
        "path" => "/echo",
        "headers" => obj! {},
        "requestContext" => obj! { "apiId" => "api", "stage" => "live" },
    };
    let trace = obj! { "http" => obj! { "method" => "TRACE" } };
    for event in [
        rest,
        event(b"", false).with("version", "1.0"),
        event(b"", false).with("requestContext", obj! {}),
        event(b"", false).with("requestContext", trace),
    ] {
        assert_eq!(echo.status(&event).await, 400, "{event:?}");
    }
    let function = Function::new(|_| panic!("an event that is refused loads nothing"), Lines::default().log());
    for payload in ["null", "{", "[]", ""] {
        let answer = function.respond(&Ctx::background(), payload.as_bytes()).await;
        assert_eq!(
            (answer.status().as_u16(), &answer.body()[..]),
            (400, br#"{"error":{"code":"invalid_input"}}"#.as_slice())
        );
        assert_eq!(head(&answer), [("content-type", "application/json"), ("cache-control", "no-store")]);
    }
    assert_eq!(echo.requests(), 0);
}

#[tokio::test]
async fn a_body_without_its_exact_digest_is_refused() {
    let echo = Arc::new(Echo::default());
    let body = b"whole payload";
    let stating = |stated: Option<String>| {
        let mut event = event(body, false);
        let headers = event.object_mut("headers").unwrap();
        headers.delete("x-amz-content-sha256");
        stated.into_iter().for_each(|digest| {
            headers.set("x-amz-content-sha256", digest);
        });
        event
    };
    let exact = digest(body);
    for stated in [
        None,
        Some(digest(b"whole")),
        Some(exact.to_uppercase()),
        Some(format!("{exact},{exact}")),
        Some(String::new()),
        Some(exact[1..].to_owned()),
    ] {
        assert_eq!(echo.status(&stating(stated.clone())).await, 400, "{stated:?}");
    }
    assert_eq!(echo.status(&with_header("x-amz-content-sha256", digest(b"other"))).await, 400);
    assert_eq!(echo.requests(), 0);
    // A request without a body may state the digest of the empty one, or none.
    assert_eq!(echo.status(&with_header("x-amz-content-sha256", digest(b""))).await, 200);
    assert_eq!(echo.status(&event(b"", false)).await, 200);
}

#[tokio::test]
async fn a_body_that_could_be_read_two_ways_is_refused() {
    let echo = Arc::new(Echo::default());
    for body in ["%%%%", "YQ", "YR==", "Y Q==", "YQ==\n"] {
        assert_eq!(echo.status(&event(b"a", true).with("body", body)).await, 400, "{body:?}");
    }
    assert_eq!(echo.status(&event(b"", false).with("isBase64Encoded", Value::Null)).await, 400);
    assert_eq!(echo.status(&event(b"", false).with("body", 7)).await, 400);
    let lossy = event("\u{fffd}".as_bytes(), false).with("body", jsjson::from_utf16(&[0xD800]));
    assert_eq!(echo.status(&lossy).await, 400);
    assert_eq!(echo.requests(), 0);
}

#[tokio::test]
async fn a_stated_length_is_the_length_of_the_body() {
    let echo = Arc::new(Echo::default());
    for (length, status) in [
        ("7", 200),
        ("007", 200),
        ("1", 400),
        ("", 400),
        ("+7", 400),
        ("7 ", 400),
        ("٧", 400),
        ("7,7", 400),
        ("99999999999999999999999", 400),
    ] {
        let mut event = event(b"payload", false);
        event.object_mut("headers").unwrap().set("content-length", length);
        assert_eq!(echo.status(&event).await, status, "{length:?}");
    }
}

/// A Function URL may leave the Cookie header it read the cookies from in the event.
#[tokio::test]
async fn cookies_stated_twice_are_accepted_when_they_are_the_same() {
    let echo = Arc::new(Echo::default());
    let same =
        with_header("cookie", "session=first; binding=a=b").with("cookies", arr!["session=first", "binding=a=b"]);
    assert_eq!(echo.status(&same).await, 200);
    assert_eq!(echo.seen().header("cookie"), Some("session=first; binding=a=b"));
    for header in ["session=two", "session=one; session=two", ""] {
        let differing = with_header("cookie", header).with("cookies", arr!["session=one"]);
        assert_eq!(echo.status(&differing).await, 400, "{header:?}");
    }
}

#[tokio::test]
async fn ambiguous_and_unreadable_headers_and_cookies_are_refused() {
    let echo = Arc::new(Echo::default());
    let mut folded = with_header("x-milo-agent-token", "one.two.three");
    folded.object_mut("headers").unwrap().set("X-Milo-Agent-Token", "one.two.three");
    for event in [
        folded,
        with_header("origin", "https://console.example,https://other.example"),
        with_header("x-header", 7),
        with_header("x header", "a"),
        with_header("", "a"),
        with_header("x-milo-agent-token", "token\0tail"),
        with_header("x-header", "line\r\nnext"),
        event(b"", false).with("headers", "x"),
        event(b"", false).with("cookies", arr![7]),
        event(b"", false).with("cookies", "session=one"),
        event(b"", false).with("cookies", arr!["a=b\r\nc"]),
    ] {
        assert_eq!(echo.status(&event).await, 400, "{event:?}");
    }
    assert_eq!(echo.requests(), 0);
}

#[tokio::test]
async fn an_unreadable_path_or_query_is_refused() {
    let echo = Arc::new(Echo::default());
    for path in ["/echo\0ignored", "echo", "/echo?x", "/echo#x", ""] {
        assert_eq!(echo.status(&event(b"", false).with("rawPath", path)).await, 400, "{path:?}");
    }
    for query in ["a=b#c", "a=\nb"] {
        assert_eq!(echo.status(&event(b"", false).with("rawQueryString", query)).await, 400, "{query:?}");
    }
    assert_eq!(echo.requests(), 0);
}

#[tokio::test]
async fn the_target_is_the_path_as_a_url_parser_reads_it_and_the_query_as_it_was_sent() {
    let echo = Arc::new(Echo::default());
    let query = "q=first&q=second&extra=%2B&blank=";
    echo.answer(&event(b"", false).with("rawQueryString", query)).await;
    assert_eq!(echo.seen().url, format!("/echo?{query}"));
    let mut absent = event(b"", false);
    absent.delete("rawQueryString");
    echo.answer(&absent).await;
    assert_eq!(echo.seen().url, "/echo");
    echo.answer(&event(b"", false).with("rawPath", "/api/./x/../session/%2e%2e/é")).await;
    assert_eq!(echo.seen().url, "/api/%C3%A9");
}

/// The stream states the length of the answer and its connection itself, and the cookies apart.
#[tokio::test]
async fn an_answer_keeps_its_status_headers_cookies_and_body() {
    let answer = Answer {
        status: 302,
        headers: headers([
            ("location", "/api/auth/callback"),
            ("cache-control", "no-store"),
            ("transfer-encoding", "chunked"),
            ("content-length", "8"),
            ("connection", "keep-alive"),
            ("set-cookie", "forged=1"),
        ]),
        cookies: vec!["one=1; HttpOnly; Secure".to_owned(), "two=2; HttpOnly; Secure".to_owned()],
        body: "redirect".into(),
    };
    let echo = Arc::new(Echo { answer: Some(answer), ..Echo::default() });
    let answer = echo.answer(&event(b"", false)).await;
    assert_eq!(answer.status(), 302);
    let expected = [
        ("location", "/api/auth/callback"),
        ("cache-control", "no-store"),
        ("set-cookie", "one=1; HttpOnly; Secure"),
        ("set-cookie", "two=2; HttpOnly; Secure"),
    ];
    assert_eq!(head(&answer), expected);
    assert_eq!(answer.body(), "redirect");
}

#[tokio::test]
async fn a_failed_load_is_answered_not_ready_and_made_again() {
    let lines = Lines::default();
    let loads = Arc::new(AtomicUsize::new(0));
    let loading = loads.clone();
    let function = Function::new(
        move |_| {
            let first = loading.fetch_add(1, Ordering::Relaxed) == 0;
            async move {
                let server: Arc<dyn Server> = Arc::new(Echo::default());
                if first { Err(err!("private diagnostics")) } else { Ok(server) }
            }
            .boxed()
        },
        lines.log(),
    );
    let mut unreadable = event(b"payload", false);
    unreadable.object_mut("headers").unwrap().delete("x-amz-content-sha256");
    let readable = event(b"", false);
    for (event, status, loaded) in
        [(&unreadable, 400, 0), (&readable, 503, 1), (&readable, 200, 2), (&readable, 200, 2)]
    {
        let answer = function.respond(&Ctx::background(), event.to_json().as_bytes()).await;
        assert_eq!((answer.status().as_u16(), loads.load(Ordering::Relaxed)), (status, loaded));
        if status == 503 {
            assert_eq!(answer.body(), r#"{"error":{"code":"not_ready"}}"#);
        }
        assert_eq!(lines.take(), if status == 503 { vec![failure_line()] } else { vec![] });
    }
}

#[tokio::test]
async fn a_panic_while_serving_is_answered_not_ready() {
    struct Panicking;
    #[async_trait]
    impl Server for Panicking {
        async fn serve(&self, _: &Ctx, _: Request) -> Answer {
            panic!("private transport failure")
        }
    }
    let lines = Lines::default();
    let function = Function::new(|_| async { Ok(Arc::new(Panicking) as Arc<dyn Server>) }.boxed(), lines.log());
    let answer = function.respond(&Ctx::background(), event(b"", false).to_json().as_bytes()).await;
    assert_eq!(
        (answer.status().as_u16(), &answer.body()[..]),
        (503, br#"{"error":{"code":"not_ready"}}"#.as_slice())
    );
    assert_eq!(lines.take(), [failure_line()]);
}
