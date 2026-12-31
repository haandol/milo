//! What is forwarded, what is refused and what is recorded.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use bytes::Bytes;
use cruntime::{ModelMessage, ModelMessagePart, ModelMessageRole};
use ctx::Ctx;
use http::{Request, StatusCode};
use httpc::{Client, HttpClient};
use rt_gateway::Gateway;

use crate::support::{Answering, EVENTS, KEY, MODEL, Provider, REQUEST, answer, in_chunks, post, post_to, start};

const REFUSAL: &str = r#"{"error":{"message":"Model request unavailable."}}"#;

#[tokio::test]
async fn records_the_calls_it_forwards_without_changing_what_the_client_receives() {
    let gateway = start(Answering(|_| Ok(in_chunks(EVENTS, 11)))).await;
    let answered = post_to(&gateway, "/responses", REQUEST).await;
    assert_eq!(answered.status(), StatusCode::OK);
    assert_eq!(answered.headers()["content-type"], "text/event-stream");
    assert_eq!(answered.headers()["cache-control"], "no-store");
    assert_eq!(answered.into_body().read_all(1 << 20).await.unwrap(), EVENTS);
    let other = REQUEST.replace(MODEL, "other");
    assert_eq!(post(&gateway, other).await, (StatusCode::BAD_GATEWAY, REFUSAL.into()));
    // A request that is refused before it is forwarded is not a model call.
    let calls = gateway.calls();
    let [call] = calls.as_slice() else { panic!("{calls:?}") };
    assert_eq!((call.model.as_str(), call.failed), (MODEL, false));
    assert_eq!((call.input_tokens, call.output_tokens), (Some(120), Some(30)));
    assert!(!jsjson::encode(&calls).unwrap().contains("hidden plan"));
}

#[tokio::test]
async fn holds_the_key_only_at_the_loopback_broker_and_refuses_other_models_and_routes() {
    let provider = Provider::start().await;
    let gateway = start(provider.backend()).await;
    assert!(gateway.base_url().starts_with("http://127.0.0.1:"), "{}", gateway.base_url());
    for (path, body, status) in [
        ("/responses", r#"{"model":"other","input":[],"tools":[]}"#, StatusCode::BAD_GATEWAY),
        ("/files", r#"{"model":"fixture-model"}"#, StatusCode::FORBIDDEN),
        ("/responses?", r#"{"model":"fixture-model","input":[]}"#, StatusCode::FORBIDDEN),
        ("/responses/", r#"{"model":"fixture-model","input":[]}"#, StatusCode::FORBIDDEN),
        (
            "/responses",
            r#"{"model":"fixture-model","input":[],"tools":[{"type":"web_search"}]}"#,
            StatusCode::BAD_GATEWAY,
        ),
        ("/responses", r#"{"model":"fixture-model","input":[],"tools":[],"store":true}"#, StatusCode::OK),
    ] {
        let answered = post_to(&gateway, path, body).await;
        assert_eq!(answered.status(), status, "{path} {body}");
        if status != StatusCode::OK {
            assert_eq!(answered.into_body().read_all(1000).await.unwrap(), REFUSAL);
        }
    }
    let get = Request::get(format!("{}/responses", gateway.base_url())).body(Bytes::new()).unwrap();
    let answered = HttpClient::new(httpc::Options::default()).send(get).await.unwrap();
    assert_eq!(answered.status(), StatusCode::FORBIDDEN);
    let forwarded = r#"{"model":"fixture-model","input":[],"tools":[],"store":false}"#;
    assert_eq!(provider.requests(), [["/v1/responses".to_owned(), format!("Bearer {KEY}"), forwarded.to_owned()]]);
}

#[tokio::test]
async fn refuses_a_hosted_tool_wherever_a_request_declares_it() {
    let provider = Provider::start().await;
    let gateway = start(provider.backend()).await;
    for members in [
        r#""input":[],"tools":[{"type":"tool_search"}]"#,
        r#""input":[],"tools":[{"type":"namespace","name":"n","tools":[{"type":"web_search"}]}]"#,
        r#""input":[{"type":"additional_tools","role":"developer","tools":[{"type":"function","name":"f"},{"type":"web_search"}]}]"#,
        r#""input":[{"type":"additional_tools","tools":[{"type":"namespace","name":"n","tools":[{"type":"mcp"}]}]}]"#,
        r#""input":[{"type":"tool_search_output","tools":[{"type":"code_interpreter"}]}]"#,
        r#""input":[{"type":"additional_tools","tools":[{"name":"f"}]}]"#,
        r#""input":[{"type":"additional_tools","tools":{"type":"function"}}]"#,
    ] {
        let (status, _) = post(&gateway, format!(r#"{{"model":"fixture-model",{members}}}"#)).await;
        assert_eq!(status, StatusCode::BAD_GATEWAY, "{members}");
    }
    assert!(provider.requests().is_empty());
    // Tools that act only through the client pass at each of those places.
    let own = concat!(
        r#"{"model":"fixture-model","input":[{"type":"additional_tools","tools":[{"type":"custom","name":"c"},"#,
        r#"{"type":"namespace","name":"n","tools":[{"type":"function","name":"f"}]}]}],"tools":[{"type":"function","name":"g"}]}"#,
    );
    assert_eq!(post(&gateway, own).await.0, StatusCode::OK);
}

#[tokio::test]
async fn records_neither_the_key_nor_the_text_of_a_request() {
    let provider = Provider::start().await;
    let gateway = start(provider.backend()).await;
    let body = concat!(
        r#"{"model":"fixture-model","input":[{"type":"message","role":"user","content":"#,
        r#"[{"type":"input_text","text":"Fix the guide."}]}],"tools":[]}"#,
    );
    let answered = post_to(&gateway, "/responses", body).await;
    assert_eq!(answered.status(), StatusCode::OK);
    let head = format!("{:?}", answered.headers());
    let answered = answered.into_body().read_all(1000).await.unwrap();
    assert!(!head.contains(KEY) && !String::from_utf8_lossy(&answered).contains(KEY));
    let calls = gateway.calls();
    let [call] = calls.as_slice() else { panic!("{calls:?}") };
    assert_eq!((call.model.as_str(), call.failed), (MODEL, false));
    // A message is recorded by its length and never by its text.
    let text = ModelMessagePart { length: 14, ..ModelMessagePart::new(cruntime::Type::Text) };
    assert_eq!(call.input, [ModelMessage { parts: vec![text], role: ModelMessageRole::User }]);
    assert!(call.output.is_empty());
    let calls = jsjson::encode(&calls).unwrap();
    assert!(!calls.contains(KEY) && !calls.contains("Fix the guide"), "{calls}");
}

#[tokio::test]
async fn refuses_a_request_that_is_too_large() {
    let forwarded = Arc::new(AtomicUsize::new(0));
    let counted = forwarded.clone();
    let gateway = start(Answering(move |_| {
        counted.fetch_add(1, Ordering::Relaxed);
        Ok(answer("application/json", "{}"))
    }))
    .await;
    let request = |length: usize| {
        let rest = r#"{"model":"fixture-model","input":[""]}"#;
        format!(r#"{{"model":"fixture-model","input":["{}"]}}"#, "x".repeat(length - rest.len()))
    };
    let largest = 8 * 1024 * 1024;
    assert_eq!(post(&gateway, request(largest)).await.0, StatusCode::OK);
    for length in [largest + 1, 2 * largest] {
        assert_eq!(post(&gateway, request(length)).await, (StatusCode::BAD_GATEWAY, REFUSAL.into()), "{length}");
    }
    assert_eq!(forwarded.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn refuses_requests_once_its_context_ended() {
    let forwarded = Arc::new(AtomicUsize::new(0));
    let counted = forwarded.clone();
    let backend = Answering(move |_| {
        counted.fetch_add(1, Ordering::Relaxed);
        Ok(answer("application/json", "{}"))
    });
    let (ctx, work) = Ctx::background().with_cancel();
    let gateway = Gateway::start(&ctx, MODEL, Arc::new(backend)).await.unwrap();
    work.cancel();
    assert_eq!(post(&gateway, r#"{"model":"fixture-model","input":[]}"#).await.0, StatusCode::FORBIDDEN);
    assert_eq!(forwarded.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn refuses_calls_once_the_forwarded_ones_reported_the_token_limit() {
    let forwarded = Arc::new(AtomicUsize::new(0));
    let exhausted = Arc::new(AtomicUsize::new(0));
    let counted = forwarded.clone();
    let gateway = start(Answering(move |_| {
        counted.fetch_add(1, Ordering::Relaxed);
        Ok(in_chunks(EVENTS, 64))
    }))
    .await;
    let limit = |tokens| {
        let exhausted = exhausted.clone();
        gateway.limit_tokens(tokens, move || {
            exhausted.fetch_add(1, Ordering::Relaxed);
        });
    };
    limit(300);
    for _ in 0..2 {
        assert_eq!(post(&gateway, REQUEST).await.0, StatusCode::OK);
    }
    for _ in 0..2 {
        assert_eq!(post(&gateway, REQUEST).await, (StatusCode::FORBIDDEN, REFUSAL.into()));
    }
    assert_eq!((forwarded.load(Ordering::Relaxed), exhausted.load(Ordering::Relaxed)), (2, 1));
    assert_eq!(gateway.tokens(), (240, 60));
    // Another limit counts from the start of the work too: one that is not reached lets calls pass again, and one that
    // is reached already says so at once.
    limit(301);
    assert_eq!(post(&gateway, REQUEST).await.0, StatusCode::OK);
    limit(450);
    assert_eq!((forwarded.load(Ordering::Relaxed), exhausted.load(Ordering::Relaxed)), (3, 3));
    assert_eq!(post(&gateway, REQUEST).await.0, StatusCode::FORBIDDEN);
}
