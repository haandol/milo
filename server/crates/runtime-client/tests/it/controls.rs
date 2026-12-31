//! What both transports are told and answered in their tests.

use bytes::Bytes;
use cruntime::{RuntimeControl, RuntimeControlOperation as Operation, RuntimeStartInput, RuntimeStartOutput};
use http::Response;
use httpc::Body;
use jsjson::{Object, Value, obj};
use runtime_client::{Reply, TransportFailure};

use crate::fixture::{IMAGE_REVISION, ready_probe};

pub const DIGEST: &str = "dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd";

pub fn control(operation: Operation) -> RuntimeControl {
    RuntimeControl { version: 1, expected_revision: IMAGE_REVISION.to_owned(), ..RuntimeControl::new(operation) }
}

pub fn probe() -> RuntimeControl {
    control(Operation::Probe)
}

/// An exact control about the execution `work-1`.
pub fn exact(operation: Operation) -> RuntimeControl {
    RuntimeControl {
        work_id: Some("work-1".to_owned()),
        input_digest: Some(DIGEST.to_owned()),
        ..control(operation)
    }
}

/// The start of `work-1`, whose upload grant has the policy.
pub fn start(policy: String) -> RuntimeControl {
    let mut fields = cruntime::Record::new();
    fields.set("Policy", policy);
    let bucket = "https://private.s3.us-east-1.amazonaws.com/";
    let input =
        RuntimeStartInput { url: format!("{bucket}input"), sha256: DIGEST.to_owned(), bytes: 10, expires_at: 1 };
    let output = RuntimeStartOutput { url: bucket.to_owned(), fields, expires_at: 1, max_bytes: 10 };
    RuntimeControl {
        work_id: Some("work-1".to_owned()),
        input: Some(input),
        output: Some(output),
        ..control(Operation::Start)
    }
}

/// The runtime's answer to a probe.
pub fn probed() -> Object {
    jsjson::to_value(&ready_probe()).unwrap().as_object().unwrap().clone()
}

/// The runtime's answer to a control about an execution.
pub fn observed(session: &str, work_id: &str, digest: &str) -> Object {
    obj! {
        "version" => 1,
        "sessionId" => session,
        "workId" => work_id,
        "inputDigest" => digest,
        "revision" => IMAGE_REVISION,
        "state" => "running",
        "startedAt" => 10,
        "completedAt" => Value::Null,
        "activeMs" => 1,
        "terminated" => false,
        "error" => Value::Null,
        "upload" => Value::Null,
        "quietMs" => Value::Null,
    }
}

pub fn answer(status: u16, headers: &[(&str, &str)], body: impl Into<Bytes>) -> Response<Body> {
    let mut answer = Response::builder().status(status);
    for (name, value) in headers {
        answer = answer.header(*name, *value);
    }
    answer.body(Body::from(body.into())).unwrap()
}

/// The failure of a control call: its category and whether the control was surely refused before anything ran.
#[track_caller]
pub fn assert_failure<T: std::fmt::Debug>(answer: &base::Result<T>, failure: TransportFailure) {
    let error = answer.as_ref().expect_err("a failure");
    assert_eq!(error.find::<TransportFailure>(), Some(&failure), "{error:?}");
    assert_eq!(domain::code_of(error), failure.code());
}

/// The control was answered, but not with what it asks for.
#[track_caller]
pub fn assert_unusable(answer: &base::Result<Reply>, code: domain::Code) {
    let error = answer.as_ref().expect_err("a failure");
    assert_eq!(error.find::<TransportFailure>(), None);
    assert_eq!(error.find::<domain::Failure>().map(|failure| failure.code), Some(code), "{error:?}");
}
