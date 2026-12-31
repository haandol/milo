//! How the server's functions run on AWS Lambda: [`run`] gives a handler one event after another and hands Lambda what it
//! answers.

#[doc(hidden)]
pub mod testing;

use std::fmt;
use std::panic::AssertUnwindSafe;
use std::time::{Duration, SystemTime};

use base::{Error, Result, err};
use bytes::Bytes;
use ctx::Ctx;
use futures::{FutureExt, stream};
use http::header::SET_COOKIE;
use http::{HeaderMap, Response};
use httpc::Client;
use lambda_runtime::{
    Diagnostic, FunctionResponse, LambdaEvent, MetadataPrelude, Runtime, StreamResponse, service_fn,
};
use serde_json::value::RawValue;
use tokio::time::Instant;

/// The variable that names the address of the Runtime API, which only a Lambda function has.
const RUNTIME_API: &str = "AWS_LAMBDA_RUNTIME_API";

/// What a function answers.
pub enum Answer {
    /// The JSON text of a value.
    Json(String),
    /// An answer to an HTTP request that came through a function URL which streams its answers. Each `Set-Cookie` header is
    /// a cookie of the answer.
    Http(Response<Bytes>),
}

/// How an invocation failed. Its caller sees both parts, and Step Functions picks a retry by the kind: neither may state
/// what a provider answered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failure {
    kind: &'static str,
    message: String,
}

impl Failure {
    pub fn new(kind: &'static str, message: impl Into<String>) -> Failure {
        Failure { kind, message: message.into() }
    }
}

/// The message.
impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl From<Failure> for Diagnostic {
    fn from(failure: Failure) -> Diagnostic {
        Diagnostic { error_type: failure.kind.to_owned(), error_message: failure.message }
    }
}

/// Whether this process runs as a Lambda function.
pub fn is_function() -> bool {
    std::env::var_os(RUNTIME_API).is_some()
}

/// Answers the function's invocations with what `handler` makes of their events, which are JSON text. The context a handler
/// runs under ends with the invocation's time and once the handler is done. A panic fails its invocation and no other.
///
/// It goes on until the Runtime API cannot be reached, which is the error it ends with.
pub async fn run(handler: impl AsyncFn(&Ctx, &[u8]) -> Result<Answer, Failure>) -> Result<()> {
    let handler = &handler;
    let service = service_fn(async |event: LambdaEvent<Box<RawValue>>| {
        #[expect(clippy::disallowed_methods, reason = "compared with the invocation's end")]
        let left = event.context.deadline().duration_since(SystemTime::now()).unwrap_or_default();
        let (ctx, _ended) = Ctx::background().with_deadline(Instant::now() + left).with_cancel();
        let answer = AssertUnwindSafe(handler(&ctx, event.payload.get().as_bytes())).catch_unwind().await;
        answer.unwrap_or_else(|_| Err(Failure::new("Panic", "the handler panicked"))).and_then(response)
    });
    Runtime::new(service).run().await.map_err(|error| Error::because(error.to_string(), []))
}

type Body = stream::Iter<std::option::IntoIter<Result<Bytes, lambda_runtime::Error>>>;

fn response(answer: Answer) -> Result<FunctionResponse<Box<RawValue>, Body>, Failure> {
    let answer = match answer {
        Answer::Json(text) => {
            let value =
                RawValue::from_string(text).map_err(|_| Failure::new("InvalidAnswer", "the answer is no JSON"))?;
            return Ok(FunctionResponse::BufferedResponse(value));
        }
        Answer::Http(answer) => answer,
    };
    let (head, body) = answer.into_parts();
    let mut headers = HeaderMap::new();
    let mut cookies = Vec::new();
    for (name, value) in &head.headers {
        // The runtime writes the headers as JSON texts and gives up on one that it cannot write.
        let text =
            value.to_str().map_err(|_| Failure::new("InvalidAnswer", "a header of the answer is no text"))?;
        if name == SET_COOKIE {
            cookies.push(text.to_owned());
        } else {
            headers.append(name, value.clone());
        }
    }
    let metadata_prelude = MetadataPrelude { status_code: head.status, headers, cookies };
    let stream = stream::iter((!body.is_empty()).then_some(Ok(body)));
    Ok(FunctionResponse::StreamingResponse(StreamResponse { metadata_prelude, stream }))
}

/// Tells Lambda why the function cannot start, before the process ends: its callers get the failure instead of only that
/// the process exited.
pub async fn report_start_failure(failure: &Failure) -> Result<()> {
    let api = std::env::var(RUNTIME_API).map_err(|_| err!("the process runs in no Lambda function"))?;
    let body = serde_json::to_vec(&Diagnostic::from(failure.clone()))?;
    let request = http::Request::post(format!("http://{api}/2018-06-01/runtime/init/error"))
        .header("lambda-runtime-function-error-type", failure.kind)
        .body(Bytes::from(body))?;
    let ctx = Ctx::background().with_timeout(Duration::from_secs(2));
    ctx.run(httpc::HttpClient::new(httpc::Options::default()).send(request)).await??;
    Ok(())
}
