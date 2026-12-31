use std::sync::Arc;

use ctx::Ctx;
use httpapp::local::{listen, serve};
use httpapp::{
    App, BODY_LIMIT, CONTENT_SECURITY_POLICY, CookieOptions, Method, Options, Request, Response, handler,
};
use jsjson::{Value, obj};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Notify, oneshot};
use tokio::task::JoinHandle;

use crate::{answering, app_of};

/// A served application: its address, what stops it and its end.
struct Served {
    address: std::net::SocketAddr,
    stop: oneshot::Sender<()>,
    ended: JoinHandle<()>,
}

async fn served(app: App) -> Served {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (stop, stopped) = oneshot::channel();
    let ended = tokio::spawn(serve(listener, Arc::new(app), async {
        let _ = stopped.await;
    }));
    Served { address, stop, ended }
}

impl Served {
    /// Sends the bytes on a connection of its own and answers what comes back until the server closes it.
    async fn exchange(&self, sent: impl AsRef<[u8]>) -> String {
        let mut stream = TcpStream::connect(self.address).await.unwrap();
        stream.write_all(sent.as_ref()).await.unwrap();
        everything(&mut stream).await
    }
}

async fn everything(stream: &mut TcpStream) -> String {
    let mut out = Vec::new();
    stream.read_to_end(&mut out).await.unwrap();
    String::from_utf8(out).unwrap()
}

fn echo() -> App {
    let mut app = App::new(Options { web_origins: vec!["http://allowed".to_owned()], ..Options::default() });
    app.handle(
        Method::POST,
        "/api/echo",
        answering(|request, response| {
            response.set_cookie("c", "1", CookieOptions::default());
            response.set_cookie("d", "2", CookieOptions::default());
            Ok(obj! {
                "body" => request.json_body()?,
                "query" => request.query_value(),
                "cookie" => Value::or_null(request.header("cookie")),
                "accept" => Value::or_null(request.header("accept")),
                "from" => Value::or_null(request.header("from")),
            }
            .into())
        }),
    );
    app
}

/// Repeated headers reach the application joined, the cookies among them with a semicolon; of a header that states one
/// thing the first counts.
#[tokio::test]
async fn a_request_reaches_the_application_as_it_was_sent() {
    let served = served(echo()).await;
    let answer = served
        .exchange(
            "POST /api/echo?a=%20b HTTP/1.1\r\nHost: x\r\nContent-Type: application/json\r\nCookie: a=1\r\nCookie: b=2\r\n\
             Accept: x\r\nAccept: y\r\nFrom: one\r\nFrom: two\r\nOrigin: http://allowed\r\nContent-Length: 11\r\n\
             Connection: close\r\n\r\n{\"a\":\"<b>\"}",
        )
        .await;
    let (head, body) = answer.split_once("\r\n\r\n").unwrap();
    assert_eq!(body, r#"{"body":{"a":"<b>"},"query":{"a":" b"},"cookie":"a=1; b=2","accept":"x, y","from":"one"}"#);
    let mut lines = head.lines();
    assert_eq!(lines.next(), Some("HTTP/1.1 200 OK"));
    let lines: Vec<_> = lines.collect();
    let policy = format!("content-security-policy: {CONTENT_SECURITY_POLICY}");
    let length = format!("content-length: {}", body.len());
    for line in ["set-cookie: c=1; SameSite=Lax", "set-cookie: d=2; SameSite=Lax", &policy, &length] {
        assert!(lines.contains(&line), "{line} in {head}");
    }
    assert_eq!(lines.iter().filter(|line| line.starts_with("date: ")).count(), 1);
}

#[tokio::test]
async fn a_body_sent_in_chunks_is_read() {
    let served = served(echo()).await;
    let answer = served
        .exchange(
            "POST /api/echo HTTP/1.1\r\nHost: x\r\nContent-Type: text/plain\r\nTransfer-Encoding: chunked\r\n\
             Connection: close\r\n\r\n2\r\n[1\r\n3\r\n,2]\r\n0\r\n\r\n",
        )
        .await;
    assert!(answer.contains(r#"{"body":[1,2],"#), "{answer}");
}

/// The answer reaches a client that sends its whole body first, also when that is past the limit.
#[tokio::test]
async fn a_body_past_the_limit_is_answered() {
    let served = served(echo()).await;
    let length = 3 * BODY_LIMIT;
    let mut sent = format!(
        "POST /api/echo HTTP/1.1\r\nHost: x\r\nContent-Type: text/plain\r\nContent-Length: {length}\r\n\
         Connection: close\r\n\r\n"
    )
    .into_bytes();
    sent.resize(sent.len() + length, b'1');
    let answer = served.exchange(sent).await;
    assert!(answer.starts_with("HTTP/1.1 400 Bad Request\r\n"), "{answer}");
    assert!(answer.contains(r#""code":"invalid_input""#), "{answer}");
}

#[tokio::test]
async fn a_head_answer_has_no_body() {
    let served = served(app_of(Method::GET, "/a", answering(|_, _| Ok(obj! { "ok" => true }.into())))).await;
    let answer = served.exchange("HEAD /a HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n").await;
    assert!(answer.starts_with("HTTP/1.1 200 OK\r\n") && answer.ends_with("\r\n\r\n"), "{answer}");
}

#[tokio::test]
async fn a_panic_ends_neither_the_connection_nor_the_server() {
    let served = served(app_of(Method::GET, "/a", answering(|_, _| panic!("private")))).await;
    let get = "GET /a HTTP/1.1\r\nHost: x\r\n";
    let answer = served.exchange(format!("{get}\r\n{get}Connection: close\r\n\r\n")).await;
    assert_eq!(answer.matches("HTTP/1.1 500 Internal Server Error\r\n").count(), 2, "{answer}");
    assert!(!answer.contains("private"));
}

/// The steps of a handler that waits: it says when it began and ended, and goes on when it is told to.
#[derive(Default)]
struct Steps {
    began: Notify,
    go_on: Notify,
    ended: Notify,
}

fn waiting(steps: Arc<Steps>) -> App {
    app_of(
        Method::POST,
        "/",
        handler(steps, async |steps: &Arc<Steps>, ctx: &Ctx, _: &Request, _: &mut Response| {
            steps.began.notify_one();
            steps.go_on.notified().await;
            ctx.check()?;
            steps.ended.notify_one();
            Ok(obj! { "ok" => true })
        }),
    )
}

const POST: &str = "POST / HTTP/1.1\r\nHost: x\r\n\r\n";

#[tokio::test]
async fn a_client_that_hangs_up_does_not_end_the_handler() {
    let steps = Arc::new(Steps::default());
    let served = served(waiting(steps.clone())).await;
    let mut stream = TcpStream::connect(served.address).await.unwrap();
    stream.write_all(POST.as_bytes()).await.unwrap();
    steps.began.notified().await;
    drop(stream);
    // Another exchange on the server's only thread lets it see the end of the first connection.
    served.exchange("GET /other HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n").await;
    steps.go_on.notify_one();
    steps.ended.notified().await;
}

#[tokio::test]
async fn a_name_with_two_addresses_is_listened_to_on_the_ipv4_one() {
    let listener = listen("localhost:0").await.unwrap();
    assert_eq!(listener.local_addr().unwrap().ip(), std::net::Ipv4Addr::LOCALHOST);
    assert!(listen("localhost").await.is_err(), "an address without a port");
}

#[tokio::test]
async fn a_client_that_ends_its_side_after_the_request_is_answered() {
    let steps = Arc::new(Steps::default());
    let served = served(waiting(steps.clone())).await;
    let mut stream = TcpStream::connect(served.address).await.unwrap();
    stream.write_all(POST.as_bytes()).await.unwrap();
    stream.shutdown().await.unwrap();
    steps.began.notified().await;
    // Another exchange on the server's only thread lets it see the end of the client's side.
    served.exchange("GET /other HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n").await;
    steps.go_on.notify_one();
    assert!(everything(&mut stream).await.starts_with("HTTP/1.1 200 OK\r\n"));
}

#[tokio::test]
async fn a_server_that_stops_finishes_the_request_of_a_client_that_hung_up() {
    let steps = Arc::new(Steps::default());
    let served = served(waiting(steps.clone())).await;
    let mut stream = TcpStream::connect(served.address).await.unwrap();
    stream.write_all(POST.as_bytes()).await.unwrap();
    steps.began.notified().await;
    drop(stream);
    served.exchange("GET /other HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n").await;
    served.stop.send(()).unwrap();
    while TcpStream::connect(served.address).await.is_ok() {
        tokio::task::yield_now().await;
    }
    assert!(!served.ended.is_finished());
    steps.go_on.notify_one();
    steps.ended.notified().await;
    served.ended.await.unwrap();
}

#[tokio::test]
async fn a_server_that_stops_finishes_the_requests_it_has() {
    let steps = Arc::new(Steps::default());
    let served = served(waiting(steps.clone())).await;
    let mut stream = TcpStream::connect(served.address).await.unwrap();
    stream.write_all(POST.as_bytes()).await.unwrap();
    steps.began.notified().await;
    served.stop.send(()).unwrap();
    while TcpStream::connect(served.address).await.is_ok() {
        tokio::task::yield_now().await;
    }
    assert!(!served.ended.is_finished());
    steps.go_on.notify_one();
    assert!(everything(&mut stream).await.starts_with("HTTP/1.1 200 OK\r\n"));
    served.ended.await.unwrap();
}

#[tokio::test]
async fn a_client_that_never_ends_its_request_head_is_cut_off() {
    let served = served(echo()).await;
    let mut stream = TcpStream::connect(served.address).await.unwrap();
    let head = "GET / HTTP/1.1\r\nHost: x\r\n";
    stream.write_all(format!("{head}\r\n{head}").as_bytes()).await.unwrap();
    // The answer to the first request shows that the server has the start of the second.
    assert_ne!(stream.read(&mut [0; 9]).await.unwrap(), 0);
    // From here on everything waits for the clock, which then moves on by itself.
    tokio::time::pause();
    let started = tokio::time::Instant::now();
    let rest = everything(&mut stream).await;
    assert_eq!(rest.matches("HTTP/1.1").count(), 0, "{rest}");
    assert!((9..=10).contains(&started.elapsed().as_secs()), "{:?}", started.elapsed());
}

#[tokio::test]
async fn a_server_that_stops_waits_five_seconds_at_most() {
    let steps = Arc::new(Steps::default());
    let served = served(waiting(steps.clone())).await;
    let mut stream = TcpStream::connect(served.address).await.unwrap();
    stream.write_all(POST.as_bytes()).await.unwrap();
    steps.began.notified().await;
    // From here on everything waits for the clock, which then moves on by itself.
    tokio::time::pause();
    let started = tokio::time::Instant::now();
    served.stop.send(()).unwrap();
    served.ended.await.unwrap();
    assert_eq!(started.elapsed().as_secs(), 5);
}
