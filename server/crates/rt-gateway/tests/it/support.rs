//! What the tests share.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use bytes::Bytes;
use ctx::Ctx;
use futures::stream::{self, Stream};
use http::header::CONTENT_TYPE;
use http::{Request, Response, StatusCode};
use http_body::Frame;
use http_body_util::StreamBody;
use httpc::testing::Server;
use httpc::{Body, Client, HttpClient};
use rt_gateway::{Backend, Gateway, LoadKey, ResponsesKeyBackend, ResponsesKeyOptions};

pub const MODEL: &str = "fixture-model";
pub const KEY: &str = "fixture-private-key";

/// The request of a CLI: the conversation so far, with an earlier round's reasoning sent back.
pub const REQUEST: &str = concat!(
    r#"{"model":"fixture-model","instructions":"You are Codex.","input":["#,
    r#"{"type":"message","role":"developer","content":[{"type":"input_text","text":"Follow AGENTS.md."}]},"#,
    r#"{"type":"message","role":"user","content":[{"type":"input_text","text":"Fix the guide."}]},"#,
    r#"{"type":"reasoning","summary":[{"type":"summary_text","text":"hidden plan"}],"encrypted_content":"opaque"},"#,
    r#"{"type":"function_call","call_id":"call-1","name":"shell","arguments":"{\"command\":[\"cat\",\"guide.md\"]}"},"#,
    r#"{"type":"function_call_output","call_id":"call-1","output":"Teh guide"}],"#,
    r#""tools":[{"type":"function","name":"shell"}],"stream":true}"#,
);

/// An answer of 120 input and 30 output tokens.
pub const EVENTS: &str = concat!(
    "event: response.created\r\n",
    r#"data: {"type":"response.created","response":{"id":"resp-1"}}"#,
    "\r\n\r\nevent: response.output_text.delta\r\n",
    r#"data: {"type":"response.output_text.delta","delta":"I will"}"#,
    "\r\n\r\nevent: response.completed\r\n",
    r#"data: {"type":"response.completed","response":{"id":"resp-1","model":"fixture-model","status":"completed","output":["#,
    r#"{"type":"reasoning","summary":[{"type":"summary_text","text":"hidden plan"}],"content":[]},"#,
    r#"{"type":"message","role":"assistant","content":[{"type":"output_text","text":"<think>more hidden plan</think>I will fix the typo."}]},"#,
    r#"{"type":"function_call","call_id":"call-2","name":"apply_patch","arguments":"{\"patch\":\"...\"}"}],"#,
    r#""usage":{"input_tokens":120,"output_tokens":30,"total_tokens":150}}}"#,
    "\r\n\r\n",
);

/// A backend that answers every request with what the closure does.
pub struct Answering<F>(pub F);

#[async_trait]
impl<F: Fn(Bytes) -> base::Result<Response<Body>> + Send + Sync> Backend for Answering<F> {
    async fn probe(&self, _: &Ctx) -> base::Result<()> {
        Ok(())
    }

    async fn respond(&self, _: &Ctx, request: Bytes) -> base::Result<Response<Body>> {
        (self.0)(request)
    }
}

pub fn answer(kind: &str, body: impl Into<Body>) -> Response<Body> {
    Response::builder().header(CONTENT_TYPE, kind).body(body.into()).unwrap()
}

/// An event stream whose chunks arrive as `chunks` gives them.
pub fn event_stream(
    chunks: impl Stream<Item = Result<Bytes, httpc::Error>> + Send + Sync + 'static,
) -> Response<Body> {
    let frames = futures::StreamExt::map(chunks, |chunk| chunk.map(Frame::data));
    answer("text/event-stream", Body::new(StreamBody::new(frames)))
}

/// An event stream of a text that arrives in chunks of `size` bytes.
pub fn in_chunks(text: &'static str, size: usize) -> Response<Body> {
    event_stream(stream::iter(text.as_bytes().chunks(size).map(|chunk| Ok(Bytes::from_static(chunk)))))
}

pub async fn start(backend: impl Backend + 'static) -> Gateway {
    Gateway::start(&Ctx::background(), MODEL, Arc::new(backend)).await.unwrap()
}

/// Posts to a path below the gateway's base URL as a client that states a key of its own.
pub async fn post_to(gateway: &Gateway, path: &str, body: impl Into<Bytes>) -> Response<Body> {
    let request = Request::post(format!("{}{path}", gateway.base_url()))
        .header(CONTENT_TYPE, "application/json")
        .header("authorization", "Bearer attacker-header")
        .body(body.into())
        .unwrap();
    HttpClient::new(httpc::Options::default()).send(request).await.unwrap()
}

/// The status and the whole body a request is answered.
pub async fn post(gateway: &Gateway, body: impl Into<Bytes>) -> (StatusCode, Bytes) {
    let answer = post_to(gateway, "/responses", body).await;
    (answer.status(), answer.into_body().read_all(1 << 20).await.unwrap())
}

/// A local Responses endpoint that keeps what reaches it: the path, the authorization and the body of each request.
pub struct Provider {
    server: Server,
    requests: Arc<Mutex<Vec<[String; 3]>>>,
}

impl Provider {
    pub async fn start() -> Provider {
        let requests = Arc::<Mutex<Vec<_>>>::default();
        let arrived = requests.clone();
        let server = Server::start(move |request: Request<Bytes>| {
            let path = request.uri().path().to_owned();
            let answered = match path.as_str() {
                "/v1/models/fixture-model" => answer("application/json", r#"{"id":"fixture-model"}"#),
                "/v1/responses" => answer("application/json", r#"{"id":"fixture-response"}"#),
                _ => Response::builder().status(404).body(Body::empty()).unwrap(),
            };
            let authorization = request.headers()["authorization"].to_str().unwrap().to_owned();
            let body = String::from_utf8(request.into_body().to_vec()).unwrap();
            arrived.lock().unwrap().push([path, authorization, body]);
            std::future::ready(Ok(answered))
        })
        .await;
        Provider { server, requests }
    }

    pub fn requests(&self) -> Vec<[String; 3]> {
        self.requests.lock().unwrap().clone()
    }

    /// A key backend for this endpoint.
    pub fn backend(&self) -> ResponsesKeyBackend {
        self.backend_with(Arc::new(|| Ok(KEY.into())))
    }

    pub fn backend_with(&self, load_key: LoadKey) -> ResponsesKeyBackend {
        ResponsesKeyBackend::new(ResponsesKeyOptions {
            model: MODEL.into(),
            load_key,
            endpoint: Some(format!("{}/v1/", self.server.url())),
            allow_local_test_urls: true,
        })
    }
}
