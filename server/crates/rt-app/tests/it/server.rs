//! The HTTP surface AgentCore calls.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use base::err;
use cruntime::RuntimeError;
use futures::FutureExt;
use http::{Method, Request};
use rt_app::{Answer, SESSION_HEADER, Server, Service};
use rt_process::RuntimeFailure;
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_util::sync::CancellationToken;

use crate::support::{
    Fake, Harness, REVISION, Round, SESSION, Work, assert_matches, eventually, header, json_of, pass, ping, post,
    probe, refusal, send, serve, url,
};

/// The answer of a [`Fake`].
const ANSWER: &str = r#"{"discarded":false,"hook":null,"revision":"","sessionId":"","version":0}"#;

const NO_CONTROL: &str = r#"{"version":1,"error":"invalid_input"}"#;

#[tokio::test]
async fn a_control_needs_the_bearer_token_before_anything_is_read_and_a_ping_does_not() {
    let work = Work::of(Round::Works);
    let runtime = Harness::start(work.clone()).await;
    let token = "a".repeat(64);
    let server = serve(runtime.runtime.clone(), Some(&token)).await;
    let start = json_of(&runtime.start);
    ping(server.address()).await.unwrap();
    let (other, longer) = (format!("Bearer {}", "b".repeat(64)), format!("Bearer {token}a"));
    let refused = (401, json!({ "version": 1, "error": "unauthenticated" }));
    for authorization in ["", "Bearer ", &token, &other, &longer] {
        let headers = [(SESSION_HEADER, SESSION), ("authorization", authorization)];
        assert_eq!(post(server.address(), &start, &headers).await, refused, "{authorization}");
    }
    assert_eq!(post(server.address(), &start, &[(SESSION_HEADER, SESSION)]).await, refused);
    assert_eq!((runtime.provider.reads(), runtime.key_loads()), (0, 0));
    let authorization = format!("Bearer {token}");
    let headers = [(SESSION_HEADER, SESSION), ("authorization", &authorization)];
    assert_eq!(post(server.address(), &start, &headers).await.0, 200);
    work.release();
    assert_matches(&runtime.settled().await, json!({ "state": "succeeded" }));
}

#[tokio::test]
async fn a_bearer_token_is_of_32_to_1024_characters_without_spaces() {
    let listen = |token: String| async move {
        Server::listen(Arc::new(Fake::default()), ([127, 0, 0, 1], 0).into(), Some(&token)).await
    };
    let long = "a".repeat(32);
    let spaced = [format!("{long} "), format!("{long}\u{feff}"), format!("{} ", "a".repeat(31))];
    for token in [String::new(), "a".repeat(31), "a".repeat(1025)].into_iter().chain(spaced) {
        assert_eq!(refusal(listen(token.clone()).await), Some(RuntimeError::InvalidInput), "{token:?}");
    }
    for token in [long, "é".repeat(1024)] {
        listen(token).await.unwrap();
    }
}

/// A server of a service whose controls all end like this, and how many it was given.
async fn answering(end: impl Fn() -> base::Result<Answer> + Send + Sync + 'static) -> (Server, Arc<AtomicUsize>) {
    let invoked = Arc::<AtomicUsize>::default();
    let count = invoked.clone();
    let invoke = Box::new(move || {
        count.fetch_add(1, Ordering::SeqCst);
        std::future::ready(end()).boxed()
    });
    (serve(Arc::new(Fake { invoke, ..Fake::default() }), None).await, invoked)
}

#[tokio::test]
async fn only_the_two_routes_are_answered_and_only_a_control_is_invoked() {
    let (server, invoked) = answering(|| Ok(Answer::Discard(Default::default()))).await;
    let answer = send(Request::get(url(server.address(), "/ping")), "").await.unwrap();
    assert_eq!(
        (answer.status().as_u16(), &answer.body()[..]),
        (200, &br#"{"status":"Healthy","time_of_last_update":1}"#[..])
    );
    assert_eq!(header(answer.headers(), "content-type"), "application/json");
    assert_eq!(header(answer.headers(), "cache-control"), "no-store");

    let control = probe().to_string();
    let request = |method: Method, path: &str, kind: Option<&str>, session: Option<&str>| {
        let mut request = Request::builder().method(method).uri(url(server.address(), path));
        if let Some(kind) = kind {
            request = request.header("content-type", kind);
        }
        if let Some(session) = session {
            request = request.header(SESSION_HEADER, session);
        }
        request
    };
    for (method, path) in [
        (Method::GET, "/ping?x=1"),
        (Method::HEAD, "/ping"),
        (Method::POST, "/ping"),
        (Method::GET, "/invocations"),
        (Method::POST, "/invocations?x=1"),
        (Method::POST, "/invocations/"),
        (Method::POST, "/other"),
    ] {
        let request = request(method.clone(), path, Some("application/json"), Some(SESSION));
        let answer = send(request, control.clone()).await.unwrap();
        assert_eq!(answer.status(), 404, "{method} {path}");
        let expected: &[u8] = if method == Method::HEAD { b"" } else { br#"{"version":1,"error":"not_found"}"# };
        assert_eq!(&answer.body()[..], expected, "{method} {path}");
    }
    let json = Some("application/json");
    let with = |member: &str| control.replace("{", &format!("{{{member},")).into_bytes();
    let padding = format!(r#""pad":"{}""#, "x".repeat(64 * 1024));
    for (kind, session, body) in [
        (Some("text/plain"), Some(SESSION), control.clone().into_bytes()),
        (None, Some(SESSION), control.clone().into_bytes()),
        (json, None, control.clone().into_bytes()),
        (json, Some(SESSION), b"{".to_vec()),
        (json, Some(SESSION), format!("{control}x").into_bytes()),
        (json, Some(SESSION), [b"\xff", control.as_bytes()].concat()),
        (json, Some(SESSION), with(r#""x":1"#)),
        (json, Some(SESSION), with(&padding)),
    ] {
        let answer = send(request(Method::POST, "/invocations", kind, session), body.clone()).await.unwrap();
        let shown = String::from_utf8_lossy(&body[..body.len().min(200)]);
        assert_eq!(
            (answer.status().as_u16(), &answer.body()[..]),
            (400, NO_CONTROL.as_bytes()),
            "{kind:?} {shown}"
        );
    }
    assert_eq!(invoked.load(Ordering::SeqCst), 0);
    // The media type counts without its parameters and case, and a byte order mark before the control does not.
    for (kind, body) in
        [("Application/JSON; charset=utf-8", control.clone()), ("application/json", format!("\u{feff}{control}"))]
    {
        let answer = send(request(Method::POST, "/invocations", Some(kind), Some(SESSION)), body).await.unwrap();
        assert_eq!((answer.status().as_u16(), &answer.body()[..]), (200, ANSWER.as_bytes()), "{kind}");
    }
    let beyond_ascii = head(control.len()).replace("application/json", "application/json; title=\u{e9}");
    let answer = last_answer(connection(&server, &(beyond_ascii + &control)).await).await;
    assert!(answer.starts_with("HTTP/1.1 200 OK"), "{answer}");
    assert_eq!(invoked.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn a_failure_answers_its_code_and_nothing_else() {
    for (code, status) in [
        (RuntimeError::InvalidInput, 400),
        (RuntimeError::NotFound, 404),
        (RuntimeError::Conflict, 409),
        (RuntimeError::NotReady, 409),
        (RuntimeError::OutcomeUnknown, 409),
        (RuntimeError::ToolUnavailable, 503),
        (RuntimeError::Cancelled, 503),
        (RuntimeError::BudgetExhausted, 503),
        (RuntimeError::ProviderUnavailable, 503),
        (RuntimeError::InternalError, 503),
    ] {
        let (server, _) = answering(move || Err(RuntimeFailure(code).caused_by(err!("secret detail")))).await;
        let answer = post(server.address(), &probe(), &[(SESSION_HEADER, SESSION)]).await;
        assert_eq!(answer, (status, json!({ "version": 1, "error": code.as_str() })));
    }
    let (server, _) = answering(|| Err(err!("provider said: secret detail"))).await;
    let answer = post(server.address(), &probe(), &[(SESSION_HEADER, SESSION)]).await;
    assert_eq!(answer, (503, json!({ "version": 1, "error": "internal_error" })));
}

/// A defect that a control meets costs its connection and nothing else.
#[tokio::test]
async fn a_control_that_panics_leaves_the_server_answering() {
    let (server, invoked) = answering(|| panic!("the operation has a defect")).await;
    let request = Request::post(url(server.address(), "/invocations"))
        .header("content-type", "application/json")
        .header(SESSION_HEADER, SESSION);
    assert!(send(request, probe().to_string()).await.is_err());
    assert_eq!(invoked.load(Ordering::SeqCst), 1);
    ping(server.address()).await.unwrap();
}

/// A connection that sent this so far.
async fn connection(server: &Server, sent: &str) -> TcpStream {
    let mut stream = TcpStream::connect(server.address()).await.unwrap();
    stream.write_all(sent.as_bytes()).await.unwrap();
    stream
}

/// The head of a control whose body has this many bytes.
fn head(bytes: usize) -> String {
    format!(
        "POST /invocations HTTP/1.1\r\nHost: runtime\r\nContent-Type: application/json\r\n\
         {SESSION_HEADER}: {SESSION}\r\nContent-Length: {bytes}\r\n\r\n"
    )
}

/// AgentCore may give up on a control that the runtime then still carries out, such as a cancel.
#[tokio::test]
async fn a_control_runs_to_its_end_after_its_caller_hung_up() {
    let (invoked, gate, ended) = (CancellationToken::new(), CancellationToken::new(), CancellationToken::new());
    let invoke = {
        let (invoked, gate, ended) = (invoked.clone(), gate.clone(), ended.clone());
        Box::new(move || {
            let (invoked, gate, ended) = (invoked.clone(), gate.clone(), ended.clone());
            async move {
                invoked.cancel();
                gate.cancelled().await;
                ended.cancel();
                Ok(Answer::Discard(Default::default()))
            }
            .boxed()
        })
    };
    let server = serve(Arc::new(Fake { invoke, ..Fake::default() }), None).await;
    let control = probe().to_string();
    let caller = connection(&server, &(head(control.len()) + &control)).await;
    invoked.cancelled().await;
    drop(caller);
    // The server has seen the caller go once it answered another one.
    ping(server.address()).await.unwrap();
    gate.cancel();
    tokio::time::timeout(Duration::from_secs(20), ended.cancelled()).await.unwrap();
}

/// What the server sent until it closed the connection.
async fn rest(mut stream: TcpStream) -> String {
    let mut text = Vec::new();
    let read = tokio::time::timeout(Duration::from_secs(20), stream.read_to_end(&mut text)).await;
    // A connection that the server cut may end with a reset.
    let _ = read.expect("the server kept the connection open");
    String::from_utf8(text).unwrap()
}

/// What the server sends a client that sends nothing more.
async fn last_answer(mut client: TcpStream) -> String {
    client.shutdown().await.unwrap();
    rest(client).await
}

#[tokio::test]
async fn a_client_that_sends_nothing_more_still_reads_its_answer() {
    let gate = CancellationToken::new();
    let invoke = {
        let gate = gate.clone();
        Box::new(move || {
            let gate = gate.clone();
            async move {
                gate.cancelled().await;
                Ok(Answer::Discard(Default::default()))
            }
            .boxed()
        })
    };
    let server = serve(Arc::new(Fake { invoke, ..Fake::default() }), None).await;
    let control = probe().to_string();
    let caller = connection(&server, &(head(control.len()) + &control)).await;
    let answered = tokio::spawn(last_answer(caller));
    ping(server.address()).await.unwrap();
    gate.cancel();
    let answer = answered.await.unwrap();
    assert!(answer.starts_with("HTTP/1.1 200 OK") && answer.ends_with(ANSWER), "{answer}");
}

#[tokio::test]
async fn a_client_that_stops_sending_does_not_keep_its_connection() {
    let (server, invoked) = answering(|| Ok(Answer::Discard(Default::default()))).await;
    let stalled_head = connection(&server, "GET /ping HTTP/1.1\r\nHost: run").await;
    let stalled_body = connection(&server, &(head(100) + "{")).await;
    let ping_text = "GET /ping HTTP/1.1\r\nHost: runtime\r\n\r\n";
    let mut idle = connection(&server, ping_text).await;
    let mut answer = [0; 15];
    idle.read_exact(&mut answer).await.unwrap();
    assert_eq!(&answer, b"HTTP/1.1 200 OK");
    // The server reads what arrived earlier before it answers this one.
    ping(server.address()).await.unwrap();
    pass(Duration::from_secs(6)).await;
    rest(stalled_head).await;
    assert!(rest(idle).await.ends_with(r#""time_of_last_update":1}"#));
    pass(Duration::from_secs(5)).await;
    let answer = rest(stalled_body).await;
    assert!(answer.starts_with("HTTP/1.1 503") && answer.contains("internal_error"), "{answer}");
    assert_eq!(invoked.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn a_head_that_is_too_long_is_refused() {
    let (server, _) = answering(|| Ok(Answer::Discard(Default::default()))).await;
    let answer = |padding: usize| {
        let request =
            format!("GET /ping HTTP/1.1\r\nConnection: close\r\nX-Padding: {}\r\n\r\n", "x".repeat(padding));
        let server = &server;
        async move { rest(connection(server, &request).await).await }
    };
    assert!(answer(8 * 1024).await.starts_with("HTTP/1.1 200"));
    let refused = answer(32 * 1024).await;
    assert!(refused.starts_with("HTTP/1.1 431"), "{refused}");
}

/// Several session headers are one that no session has.
#[tokio::test]
async fn a_control_belongs_to_the_one_session_it_names() {
    let runtime = Harness::start(Work::of(Round::Works)).await;
    let headers = [(SESSION_HEADER, SESSION), (SESSION_HEADER, SESSION)];
    let refused = (400, json!({ "version": 1, "error": "invalid_input" }));
    assert_eq!(post(runtime.server.address(), &probe(), &headers).await, refused);
    for session in ["", "-session", "a b", "../invalid"] {
        assert_eq!(runtime.call_as(&probe(), session).await, refused, "{session:?}");
    }
    assert_eq!(runtime.call_as(&probe(), &"s".repeat(256)).await.0, 200);
    assert_eq!(runtime.call(&probe()).await.0, 409);
}

/// The surface keeps no lock while a control waits: a second one is answered meanwhile.
#[tokio::test]
async fn controls_are_served_beside_each_other() {
    let gates = [CancellationToken::new(), CancellationToken::new()];
    let waiting = Arc::<AtomicUsize>::default();
    let invoke = {
        let (gates, waiting) = (gates.clone(), waiting.clone());
        Box::new(move || {
            let gate = gates[waiting.fetch_add(1, Ordering::SeqCst)].clone();
            async move {
                gate.cancelled().await;
                Ok(Answer::Discard(Default::default()))
            }
            .boxed()
        })
    };
    let server = serve(Arc::new(Fake { invoke, ..Fake::default() }), None).await;
    let address = server.address();
    let call = || tokio::spawn(async move { post(address, &probe(), &[(SESSION_HEADER, SESSION)]).await });
    let first = call();
    eventually(|| async { waiting.load(Ordering::SeqCst) == 1 }).await;
    let second = call();
    eventually(|| async { waiting.load(Ordering::SeqCst) == 2 }).await;
    gates[1].cancel();
    assert_eq!(second.await.unwrap().0, 200);
    assert!(!first.is_finished());
    gates[0].cancel();
    assert_eq!(first.await.unwrap().0, 200);
}

#[tokio::test]
async fn a_closed_runtime_takes_no_new_work() {
    let runtime = Harness::start(Work::of(Round::Works)).await;
    runtime.runtime.close().await;
    let not_ready = (409, json!({ "version": 1, "error": "not_ready" }));
    let start = json_of(&runtime.start);
    let discard = json!({ "version": 1, "operation": "discard", "expectedRevision": REVISION, "hook": null });
    for control in [start, discard, probe()] {
        assert_eq!(runtime.call(&control).await, not_ready, "{control}");
    }
    assert_eq!(runtime.provider.reads(), 0);
}
