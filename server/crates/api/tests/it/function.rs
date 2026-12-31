use std::time::Duration;

use apitest::{Installation, OPERATOR_TOKEN};
use jsjson::{Object, Value, obj};
use sha2::{Digest, Sha256};

use crate::API;

/// An event of the Function URL, as CloudFront signs it.
fn event(method: &str, path: &str, headers: Object, body: &str) -> String {
    let headers = headers.with("authorization", "AWS4-HMAC-SHA256 Credential=signed");
    let headers = headers.with("x-amz-content-sha256", hex::encode(Sha256::digest(body)));
    obj! {
        "version" => "2.0",
        "rawPath" => path,
        "rawQueryString" => "",
        "requestContext" => obj! { "http" => obj! { "method" => method } },
        "headers" => headers,
        "body" => body,
        "isBase64Encoded" => false,
    }
    .to_json()
}

/// An answer the function streamed.
struct Streamed {
    head: Object,
    body: Object,
}

impl Streamed {
    fn status(&self) -> Option<f64> {
        self.head.number("statusCode")
    }

    fn error(&self) -> String {
        self.body.object("error").unwrap().text("code")
    }
}

/// What the function answered to each event, and its log.
async fn answers(program: &mut tokio::process::Command, events: &[&str]) -> (Vec<Streamed>, String) {
    let (told, output) = lambda::testing::invoke(program, events, Duration::from_secs(60)).await;
    let log = String::from_utf8(output.stderr).unwrap();
    assert_eq!(told.len(), events.len(), "{log}");
    let answers = told.iter().map(|request| {
        assert!(request.uri().path().ends_with("/response"), "{log}");
        assert_eq!(request.headers()["content-type"], "application/vnd.awslambda.http-integration-response");
        let (head, body) = std::str::from_utf8(request.body()).unwrap().split_once("\0\0\0\0\0\0\0\0").unwrap();
        let object = |text: &str| jsjson::parse(text).unwrap().as_object().unwrap().clone();
        Streamed { head: object(head), body: object(body) }
    });
    (answers.collect(), log)
}

#[tokio::test]
async fn the_function_answers_the_events_of_its_url() {
    let Some(installation) = Installation::create().await else { return };
    let sign_in = obj! { "token" => OPERATOR_TOKEN }.to_json();
    let json = obj! { "content-type" => "application/json", "origin" => "http://127.0.0.1:4310" };
    let events = [
        &*event("GET", "/health", obj! {}, ""),
        &*event("POST", "/api/session", json, &sign_in),
        &*event("GET", "/api/session", obj! {}, ""),
        &*event("GET", "/api/nothing", obj! {}, ""),
        r#"{"version":"1.0"}"#,
    ];
    let (answers, log) = answers(&mut installation.program(API), &events).await;
    let [health, session, anonymous, unknown, unread] = answers.as_slice() else { unreachable!() };
    assert_eq!((health.status(), health.body.get("ready")), (Some(200.0), Some(&Value::from(true))), "{log}");
    assert_eq!(session.status(), Some(200.0), "{}", session.body.to_json());
    assert_eq!(session.body.object("user").unwrap().text("name"), "운영자");
    let cookie = session.head.get("cookies").unwrap().to_json();
    assert!(cookie.starts_with(r#"["milo_session="#) && cookie.contains("HttpOnly"), "a cookie of the session");
    assert_eq!((anonymous.status(), &*anonymous.error()), (Some(401.0), "unauthenticated"));
    assert_eq!((unknown.status(), &*unknown.error()), (Some(404.0), "not_found"));
    assert_eq!((unread.status(), &*unread.error()), (Some(400.0), "invalid_input"));
    assert!(!log.contains(OPERATOR_TOKEN) && !log.contains("milo_api_request_failed"), "{log}");
}

/// The next invocation tries to start again.
#[tokio::test]
async fn a_function_that_cannot_start_answers_not_ready() {
    let Some(installation) = Installation::create().await else { return };
    let mut program = installation.program(API);
    program.env("MILO_PUBLIC_URL", "a secret of the environment");
    let health = event("GET", "/health", obj! {}, "");
    let (answers, log) = answers(&mut program, &[&health, &health]).await;
    for answer in answers {
        assert_eq!((answer.status(), &*answer.error()), (Some(503.0), "not_ready"));
    }
    assert_eq!(log.matches(r#""msg":"milo_api_request_failed","code":"not_ready""#).count(), 2, "{log}");
    assert!(!log.contains("secret"), "{log}");
}
