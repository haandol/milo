//! The transport to a development host, and what both transports take an answer for.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use cruntime::{Nullable, RuntimeControl, RuntimeControlOperation as Operation, RuntimeError};
use domain::Code;
use http::{Request, Response};
use httpc::Body;
use httpc::testing::Server;
use jsjson::{Value, obj};
use runtime_client::{LocalTransport, Reply, SESSION_HEADER, Transport, TransportFailure};

use crate::controls::{
    DIGEST, answer, assert_failure, assert_unusable, control, exact, observed, probe, probed, start,
};
use crate::fixture::{IMAGE_REVISION, OTHER_REVISION, assert_code, background, ended, locked};

fn token() -> String {
    "t".repeat(64)
}

pub fn transport(url: &str) -> LocalTransport {
    LocalTransport::new(url, &token(), IMAGE_REVISION).unwrap()
}

/// A host that answers every request so.
async fn host(answers: impl Fn() -> Response<Body> + Send + Sync + 'static) -> Server {
    Server::start(move |_: Request<Bytes>| std::future::ready(Ok(answers()))).await
}

const JSON: (&str, &str) = ("content-type", "application/json");

#[tokio::test]
async fn a_control_carries_the_token_and_the_session_and_keeps_the_hosts_refusal() {
    let requests = Arc::<Mutex<Vec<Request<Bytes>>>>::default();
    let seen = requests.clone();
    let server = Server::start(move |request: Request<Bytes>| {
        locked(&seen).push(request);
        std::future::ready(Ok(answer(409, &[JSON], r#"{"version":1,"error":"not_ready"}"#)))
    })
    .await;
    let transport = transport(server.url());
    let refused = transport.invoke(&background(), "session", &probe()).await;
    assert_failure(&refused, TransportFailure::rejected(Code::NotReady));
    // A stop is not the host's to do.
    transport.stop(&background(), "session", None).await.unwrap();
    let requests = locked(&requests);
    let [request] = &requests[..] else { panic!("{requests:?}") };
    let stated =
        ["authorization", SESSION_HEADER, "content-type"].map(|name| request.headers()[name].to_str().unwrap());
    assert_eq!(stated, [&*format!("Bearer {}", token()), "session", "application/json"]);
    assert_eq!((request.method().as_str(), request.uri().path()), ("POST", "/invocations"));
    // Neither the target nor a rendering of the transport tells the URL or the token.
    assert_eq!((transport.target().arn.contains("http"), &*transport.target().qualifier), (false, "local"));
    assert!(!format!("{transport:?}").contains(&token()));
}

#[tokio::test]
async fn a_redirect_is_never_followed_and_an_oversized_answer_refused() {
    let (reached, count) = (Arc::<AtomicUsize>::default(), Arc::<AtomicUsize>::default());
    let counted = reached.clone();
    let elsewhere = Server::start(move |_: Request<Bytes>| {
        counted.fetch_add(1, Ordering::SeqCst);
        std::future::ready(Ok(answer(200, &[JSON], probed().to_json())))
    })
    .await;
    let location = elsewhere.url().to_owned();
    for status in [301, 302, 303, 307, 308] {
        let location = location.clone();
        let server =
            host(move || answer(status, &[JSON, ("location", &location)], r#"{"version":1,"error":"not_ready"}"#))
                .await;
        let answer = transport(server.url()).invoke(&background(), "session", &probe()).await;
        assert_unusable(&answer, Code::ProviderUnavailable);
        count.fetch_add(1, Ordering::SeqCst);
    }
    assert_eq!((count.load(Ordering::SeqCst), reached.load(Ordering::SeqCst)), (5, 0));
    let huge = probed().with("huge", "x".repeat(70_000)).to_json();
    let server = host(move || answer(200, &[JSON], huge.clone())).await;
    let answer = transport(server.url()).invoke(&background(), "session", &probe()).await;
    assert_unusable(&answer, Code::ProviderUnavailable);
}

/// Nothing listens there: whether the control arrived is not established.
#[tokio::test]
async fn an_unreachable_host_confirms_nothing() {
    let url = host(|| answer(200, &[JSON], "{}")).await.url().to_owned();
    let answer = transport(&url).invoke(&background(), "session", &start("p".to_owned())).await;
    assert_failure(&answer, TransportFailure::uncertain(Code::ProviderUnavailable));
}

#[tokio::test]
async fn a_control_that_cannot_be_the_targets_is_refused_before_it_is_sent() {
    let requests = Arc::<AtomicUsize>::default();
    let seen = requests.clone();
    let server = host(move || {
        seen.fetch_add(1, Ordering::SeqCst);
        answer(200, &[], "")
    })
    .await;
    let transport = transport(server.url());
    let refused = transport.invoke(&ended(), "session", &probe()).await;
    assert_failure(&refused, TransportFailure::rejected(Code::Cancelled));
    let too_long = "s".repeat(257);
    for session in ["", "-leading", "has space", &too_long, "세션", "line\n"] {
        assert_unusable(&transport.invoke(&background(), session, &probe()).await, Code::InvalidInput);
    }
    let of_version_2 = RuntimeControl { version: 2, ..probe() };
    // A member that the operation does not have.
    let with_digest = RuntimeControl { input_digest: Some(DIGEST.to_owned()), ..probe() };
    let too_large = start("p".repeat(70_000));
    for control in [of_version_2, with_digest, too_large] {
        let refused = transport.invoke(&background(), "session", &control).await;
        assert_failure(&refused, TransportFailure::rejected(Code::InvalidInput));
    }
    let of_another_image = RuntimeControl { expected_revision: OTHER_REVISION.to_owned(), ..probe() };
    let refused = transport.invoke(&background(), "session", &of_another_image).await;
    assert_failure(&refused, TransportFailure::rejected(Code::NotReady));
    assert_eq!(requests.load(Ordering::SeqCst), 0);
    // The longest session name is sent.
    let longest = format!("a{}", "b".repeat(255));
    assert_unusable(&transport.invoke(&background(), &longest, &probe()).await, Code::ProviderUnavailable);
    assert_eq!(requests.load(Ordering::SeqCst), 1);
}

/// What an answer of the runtime is taken for.
enum Taken {
    Reply,
    /// Not what the control asks for.
    Unusable(Code),
    /// The runtime's own failure.
    Failure(TransportFailure),
}

#[tokio::test]
async fn an_answer_is_checked_against_the_control() {
    let probed_text = probed().to_json();
    let status = || exact(Operation::Status);
    let observing = |session, work_id, digest| observed(session, work_id, digest).to_json().into_bytes();
    let rejected = |code| Taken::Failure(TransportFailure::rejected(code));
    let uncertain = |code| Taken::Failure(TransportFailure::uncertain(code));
    let error = |version: i64, error: &str| obj! { "version" => version, "error" => error }.to_json().into_bytes();
    let json = "application/json; charset=utf-8";
    let cases: Vec<(&str, RuntimeControl, u16, &str, Vec<u8>, Taken)> = vec![
        (
            "a probe of another image",
            probe(),
            200,
            json,
            probed().with("revision", OTHER_REVISION).to_json().into_bytes(),
            Taken::Unusable(Code::Conflict),
        ),
        (
            "a malformed probe",
            probe(),
            200,
            json,
            probed().with("extra", true).to_json().into_bytes(),
            Taken::Unusable(Code::Conflict),
        ),
        ("an observation", status(), 200, json, observing("session", "work-1", DIGEST), Taken::Reply),
        (
            "one of other work",
            status(),
            200,
            json,
            observing("session", "work-2", DIGEST),
            Taken::Unusable(Code::Conflict),
        ),
        (
            "one of another session",
            status(),
            200,
            json,
            observing("other", "work-1", DIGEST),
            Taken::Unusable(Code::Conflict),
        ),
        (
            "one of another input",
            status(),
            200,
            json,
            observing("session", "work-1", &"e".repeat(64)),
            Taken::Unusable(Code::Conflict),
        ),
        (
            "a malformed observation",
            status(),
            200,
            json,
            br#"{"version":1}"#.to_vec(),
            Taken::Unusable(Code::ProviderUnavailable),
        ),
        ("no JSON", probe(), 200, json, br#"{"version":"#.to_vec(), Taken::Unusable(Code::ProviderUnavailable)),
        ("no UTF-8", probe(), 200, json, b"\"\xff\"".to_vec(), Taken::Unusable(Code::ProviderUnavailable)),
        ("a byte order mark", probe(), 200, json, [b"\xEF\xBB\xBF", probed_text.as_bytes()].concat(), Taken::Reply),
        (
            "another media type",
            probe(),
            200,
            "text/json",
            probed_text.clone().into_bytes(),
            Taken::Unusable(Code::ProviderUnavailable),
        ),
        ("a refusal", probe(), 401, json, error(1, "unauthenticated"), rejected(Code::Unauthenticated)),
        (
            "an error of the runtime",
            probe(),
            409,
            json,
            error(1, "tool_unavailable"),
            uncertain(Code::ToolUnavailable),
        ),
        ("a refusal at 500", probe(), 503, json, error(1, "not_ready"), uncertain(Code::NotReady)),
        ("an unknown error", probe(), 400, json, error(1, "forbidden"), uncertain(Code::ProviderUnavailable)),
        ("one of another version", probe(), 400, json, error(2, "conflict"), uncertain(Code::ProviderUnavailable)),
        ("no error", probe(), 404, json, b"[]".to_vec(), uncertain(Code::ProviderUnavailable)),
    ];
    for (name, control, status, media, body, taken) in cases {
        let media = media.to_owned();
        let server = host(move || answer(status, &[("content-type", &media)], body.clone())).await;
        let answer = transport(server.url()).invoke(&background(), "session", &control).await;
        println!("{name}");
        match taken {
            Taken::Reply => assert!(matches!(answer, Ok(Reply::Probe(_) | Reply::Observation(_))), "{answer:?}"),
            Taken::Unusable(code) => assert_unusable(&answer, code),
            Taken::Failure(failure) => assert_failure(&answer, failure),
        }
    }
}

/// Below 500 only the errors that say so confirm that the control was refused before anything ran.
#[tokio::test]
async fn every_error_of_the_runtime_keeps_its_category() {
    let confirming = ["unauthenticated", "invalid_input", "conflict", "not_ready"];
    for error in RuntimeError::ALL.iter().map(|error| error.as_str()) {
        let body = obj! { "version" => 1, "error" => error }.to_json();
        let server = host(move || answer(400, &[JSON], body.clone())).await;
        let answer = transport(server.url()).invoke(&background(), "session", &probe()).await;
        let code = Code::parse(error).unwrap();
        let is_confirmed = confirming.contains(&error);
        let failure =
            if is_confirmed { TransportFailure::rejected(code) } else { TransportFailure::uncertain(code) };
        assert_failure(&answer, failure);
    }
}

#[tokio::test]
async fn a_removals_answer_names_its_session_and_image() {
    let discard = RuntimeControl { hook: Nullable::Null, ..control(Operation::Discard) };
    let discarded = |session: &str| {
        let answer = obj! {
            "version" => 1,
            "sessionId" => session,
            "revision" => IMAGE_REVISION,
            "discarded" => true,
            "hook" => Value::Null,
        };
        answer.to_json()
    };
    let cases = [
        (discarded("session"), None),
        (discarded("other"), Some(Code::Conflict)),
        (r#"{"version":1}"#.to_owned(), Some(Code::ProviderUnavailable)),
    ];
    for (body, code) in cases {
        let server = host(move || answer(200, &[JSON], body.clone())).await;
        let answer = transport(server.url()).invoke(&background(), "session", &discard).await;
        match code {
            Some(code) => assert_unusable(&answer, code),
            None => assert!(matches!(answer, Ok(Reply::Discard(discarded)) if discarded.discarded)),
        }
    }
}

#[test]
fn the_transport_needs_a_plain_development_host_a_token_and_an_image() {
    for url in [
        "https://127.0.0.1:8080",
        "http://user:pass@127.0.0.1:8080",
        "http://user@127.0.0.1:8080",
        "http://127.0.0.1:8080/path",
        "http://127.0.0.1:8080/?query=1",
        "http://127.0.0.1:8080/#fragment",
        "http:///",
        "not a url",
    ] {
        assert_code(&LocalTransport::new(url, &token(), IMAGE_REVISION), Code::NotReady);
    }
    let host = "http://127.0.0.1:8080";
    let (short, long) = ("t".repeat(31), "t".repeat(1025));
    let with_space = [" x", " ", "\n"].map(|space| format!("{}{space}", "t".repeat(40)));
    for token in [&short, &long].into_iter().chain(&with_space) {
        assert_code(&LocalTransport::new(host, token, IMAGE_REVISION), Code::NotReady);
    }
    assert_code(&LocalTransport::new(host, &token(), "x"), Code::NotReady);
    let named = [
        ("http://127.0.0.1:8080", "local:127.0.0.1:8080"),
        ("http://LocalHost:80/", "local:localhost"),
        ("http://localhost:9000/", "local:localhost:9000"),
    ];
    for (url, arn) in named {
        // The length of a token counts as JavaScript counts it.
        let transport = LocalTransport::new(url, &"😀".repeat(16), IMAGE_REVISION).unwrap();
        assert_eq!(transport.target().arn, arn);
    }
}
