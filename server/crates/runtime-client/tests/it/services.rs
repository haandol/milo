//! AWS services that answer as a test says.

use std::sync::{Arc, Mutex};

use awsconf::{Credentials, SdkConfig};
use bytes::Bytes;
use http::{Request, Response};
use httpc::Body;
use jsjson::Value;

use crate::controls::answer;
use crate::fixture::locked;

/// The requests a service got.
pub type Requests = Arc<Mutex<Vec<Request<Bytes>>>>;

/// What an SDK client that sends its requests to `client` is configured with.
pub fn config(client: impl httpc::Client + 'static) -> SdkConfig {
    let token = Some("fixture-token".to_owned());
    let credentials = Credentials::new("AKIDEXAMPLE", "fixture-secret", token, None, "test");
    awsconf::with_credentials("us-east-1", credentials, awsconf::http_client(client))
}

/// The configuration of a client whose service answers so, and what that service was asked.
pub fn service(
    answers: impl Fn(&Request<Bytes>) -> Result<Response<Body>, httpc::Error> + Send + Sync + 'static,
) -> (SdkConfig, Requests) {
    let requests = Requests::default();
    let seen = requests.clone();
    let client = move |request: Request<Bytes>| {
        let answer = answers(&request);
        locked(&seen).push(request);
        std::future::ready(answer)
    };
    (config(client), requests)
}

/// The configuration of a client whose service never answers.
pub fn silent() -> SdkConfig {
    config(|_: Request<Bytes>| std::future::pending::<Result<Response<Body>, httpc::Error>>())
}

/// A refusal, whose text is the provider's own.
pub fn refusal(status: u16, kind: &str) -> Response<Body> {
    let headers = [("content-type", "application/json"), ("x-amzn-errortype", kind)];
    answer(status, &headers, r#"{"message":"secret provider detail"}"#)
}

pub fn header<'a>(request: &'a Request<Bytes>, name: &str) -> &'a str {
    request.headers().get(name).map(|value| value.to_str().unwrap()).unwrap_or_default()
}

/// The operation a request of a JSON protocol names, and its input.
pub fn called(request: &Request<Bytes>) -> (&str, Value) {
    let operation = header(request, "x-amz-target").rsplit('.').next().unwrap_or_default();
    (operation, jsjson::parse_bytes(request.body()).unwrap())
}
