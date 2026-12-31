//! The key endpoint for development.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use ctx::{Ctx, DeadlineExceeded};
use domain::{Code, code_of};
use http::{Request, Response};
use httpc::testing::Server;
use httpc::{Body, Error};
use rt_gateway::{Backend, ResponsesKeyBackend, ResponsesKeyOptions, probe_model};

use crate::support::{KEY, MODEL, Provider, answer};

fn backend(key: &'static str, endpoint: Option<&str>, allow_local_test_urls: bool) -> ResponsesKeyBackend {
    ResponsesKeyBackend::new(ResponsesKeyOptions {
        model: MODEL.into(),
        load_key: Arc::new(move || Ok(key.into())),
        endpoint: endpoint.map(str::to_owned),
        allow_local_test_urls,
    })
}

#[tokio::test]
async fn a_probe_verifies_the_model_with_the_key_it_reads_then() {
    let provider = Provider::start().await;
    let loads = Arc::new(AtomicUsize::new(0));
    let counted = loads.clone();
    let backend = provider.backend_with(Arc::new(move || {
        let load = counted.fetch_add(1, Ordering::Relaxed);
        Ok(format!("{KEY}-{load}"))
    }));
    assert_eq!(loads.load(Ordering::Relaxed), 0);
    let ctx = Ctx::background();
    for _ in 0..2 {
        probe_model(&ctx, &backend).await.unwrap();
    }
    // A request goes with the key of the latest probe.
    backend.respond(&ctx, "{}".into()).await.unwrap();
    let requests: Vec<_> = provider.requests().iter().map(|[path, bearer, _]| format!("{path} {bearer}")).collect();
    assert_eq!(
        requests,
        [
            format!("/v1/models/fixture-model Bearer {KEY}-0"),
            format!("/v1/models/fixture-model Bearer {KEY}-1"),
            format!("/v1/responses Bearer {KEY}-1"),
        ]
    );
}

#[tokio::test]
async fn the_first_request_reads_the_key_when_no_probe_did() {
    let provider = Provider::start().await;
    let backend = provider.backend();
    for _ in 0..2 {
        let answered = backend.respond(&Ctx::background(), "{}".into()).await.unwrap();
        assert_eq!(answered.into_body().read_all(100).await.unwrap(), r#"{"id":"fixture-response"}"#);
    }
    assert_eq!(provider.requests().len(), 2);
}

#[tokio::test]
async fn a_model_the_endpoint_does_not_describe_is_unavailable() {
    fn description(status: u16, body: impl Into<Body>) -> Result<Response<Body>, Error> {
        let mut answered = answer("application/json", body);
        *answered.status_mut() = status.try_into().unwrap();
        Ok(answered)
    }
    let answers: [fn() -> Result<Response<Body>, Error>; 8] = [
        || description(200, r#"{"id":"other-model"}"#),
        || description(200, r#"{"id":["fixture-model"]}"#),
        || description(200, r#"["fixture-model"]"#),
        || description(200, r#"{"id":"fixture-model""#),
        || description(200, format!(r#"{{"id":"fixture-model","more":"{}"}}"#, "x".repeat(64 * 1024))),
        || description(302, r#"{"id":"fixture-model"}"#),
        || description(401, r#"{"id":"fixture-model"}"#),
        || Err(Error::unanswered(base::err!("the connection ended"))),
    ];
    for (index, answered) in answers.into_iter().enumerate() {
        let server = Server::start(move |_: Request<Bytes>| std::future::ready(answered())).await;
        let backend = backend(KEY, Some(&format!("{}/v1/", server.url())), true);
        let error = probe_model(&Ctx::background(), &backend).await.unwrap_err();
        assert_eq!(code_of(&error), Code::ToolUnavailable, "{index}");
        assert!(!format!("{error} {error:?}").contains(KEY), "{index}");
    }
}

#[tokio::test]
async fn an_endpoint_other_than_openais_is_refused_unless_it_is_an_allowed_loopback_url() {
    let probed = async |endpoint: &str, allow_local_test_urls| {
        // A context that ended lets no request out.
        let (ctx, work) = Ctx::background().with_cancel();
        work.cancel();
        code_of(&backend(KEY, Some(endpoint), allow_local_test_urls).probe(&ctx).await.unwrap_err())
    };
    for endpoint in [
        "http://127.0.0.1:1/v1/",
        "http://api.openai.com/v1/",
        "https://api.openai.com/v1",
        "https://api.openai.com/v2/",
        "https://api.openai.com/v1/?debug=1",
        "https://api.openai.com/v1/#fragment",
        "https://user:secret@api.openai.com/v1/",
        "https://api.openai.com.attacker.example/v1/",
        "/v1/",
        "",
    ] {
        assert_eq!(probed(endpoint, false).await, Code::InvalidInput, "{endpoint}");
    }
    for endpoint in
        ["http://127.1:1/v1/", "http://localhost:1/v1/", "http://192.0.2.1/v1/", "http://127.0.0.1:1/v1"]
    {
        assert_eq!(probed(endpoint, true).await, Code::InvalidInput, "{endpoint}");
    }
    for (endpoint, is_local) in [
        ("https://api.openai.com/v1/", false),
        ("HTTPS://API.openai.com:443/v1/", false),
        ("http://127.0.0.1:1/any/", true),
        ("http://[::1]:1/v1/", true),
    ] {
        assert_eq!(probed(endpoint, is_local).await, Code::ToolUnavailable, "{endpoint}");
    }
}

#[tokio::test]
async fn a_key_that_cannot_be_used_is_not_ready() {
    let ctx = Ctx::background();
    for key in ["", "multi\nline", "multi\rline"] {
        let error = backend(key, None, false).probe(&ctx).await.unwrap_err();
        assert_eq!(code_of(&error), Code::NotReady, "{key:?}");
        assert!(backend(key, None, false).respond(&ctx, "{}".into()).await.is_err(), "{key:?}");
    }
    // The failure of a key's loader is the loader's own.
    let provider = Provider::start().await;
    let error = provider.backend_with(Arc::new(|| domain::fail(Code::Forbidden))).probe(&ctx).await.unwrap_err();
    assert_eq!(code_of(&error), Code::Forbidden);
    assert!(provider.requests().is_empty());
}

/// A backend whose probe takes as long as its context.
struct Silent;

#[async_trait]
impl Backend for Silent {
    async fn probe(&self, ctx: &Ctx) -> base::Result<()> {
        Err(ctx.done().await)
    }

    async fn respond(&self, ctx: &Ctx, _: Bytes) -> base::Result<Response<Body>> {
        Err(ctx.done().await)
    }
}

#[tokio::test(start_paused = true)]
async fn a_probe_takes_at_most_ten_seconds() {
    let started = tokio::time::Instant::now();
    assert!(probe_model(&Ctx::background(), &Silent).await.unwrap_err().is(&DeadlineExceeded));
    assert_eq!(started.elapsed(), Duration::from_secs(10));
}
