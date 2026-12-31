//! The control protocol, which both transports speak: a control's bytes and bound, and what the runtime's answer means.

use std::sync::LazyLock;
use std::time::Duration;

use base::{Error, Result};
use bytes::Bytes;
use cruntime::{Record, RuntimeControl, RuntimeControlOperation as Operation, RuntimeError, RuntimeObservation};
use ctx::Ctx;
use domain::{Code, Failure, ensure};
use httpc::Body;
use jsjson::{Object, Value, obj};
use regex::Regex;

use crate::failures::code_of;
use crate::transport::{
    CONTROL_MAX_BYTES, POLL_TIMEOUT_MS, PROBE_TIMEOUT_MS, Reply, TERMINATION_MS, Target, TransportFailure,
};

static SESSION: LazyLock<Regex> = LazyLock::new(|| js::ascii_pattern("^[A-Za-z0-9][A-Za-z0-9._:-]{0,255}$"));
static REVISION: LazyLock<Regex> = LazyLock::new(|| js::ascii_pattern("^[a-f0-9]{40}$"));

/// How long a session stop may take.
pub const STOP_TIMEOUT: Duration = Duration::from_millis(TERMINATION_MS);

/// Whether the text is a runtime image's revision.
pub fn is_revision(text: &str) -> bool {
    REVISION.is_match(text)
}

/// How long one control may take: a probe and a workspace's removal may wait for a new compute, a cancel has the
/// termination grace, anything else a poll's time.
pub fn control_timeout(operation: &Operation) -> Duration {
    Duration::from_millis(match operation {
        Operation::Cancel => TERMINATION_MS,
        Operation::Discard | Operation::Probe => PROBE_TIMEOUT_MS,
        Operation::Stall | Operation::Start | Operation::Status => POLL_TIMEOUT_MS,
    })
}

/// The control's body, refused before anything is sent when it cannot be the target's control.
pub fn request_body(ctx: &Ctx, session: &str, control: &RuntimeControl, target: &Target) -> Result<String> {
    let accept = |condition: bool, code: Code| match condition {
        true => Ok(()),
        false => Err(TransportFailure::rejected(code)),
    };
    accept(!ctx.is_ended(), Code::Cancelled)?;
    ensure(SESSION.is_match(session), Code::InvalidInput)?;
    let value = Value::from(control_value(control));
    accept(cruntime::check("runtimeControl", &value).is_ok(), Code::InvalidInput)?;
    accept(control.expected_revision == target.revision, Code::NotReady)?;
    let body = value.to_json();
    accept(body.len() <= CONTROL_MAX_BYTES, Code::InvalidInput)?;
    Ok(body)
}

/// The control as it is written: the members in the order of the contract's shapes and a record's entries in theirs. A
/// control with members its operation does not have keeps them, so the contract refuses it.
pub fn control_value(control: &RuntimeControl) -> Object {
    let mut value = obj! { "version" => control.version, "operation" => control.operation.as_str() };
    if let Some(work_id) = &control.work_id {
        value.set("workId", work_id);
    }
    if let Some(digest) = &control.input_digest {
        value.set("inputDigest", digest);
    }
    value.set("expectedRevision", &control.expected_revision);
    if let Some(input) = &control.input {
        value.set(
            "input",
            obj! {
                "url" => &input.url, "sha256" => &input.sha256, "bytes" => input.bytes, "expiresAt" => input.expires_at,
            },
        );
    }
    if let Some(output) = &control.output {
        value.set(
            "output",
            obj! {
                "url" => &output.url, "fields" => record_value(&output.fields), "expiresAt" => output.expires_at,
                "maxBytes" => output.max_bytes,
            },
        );
    }
    if !control.hook.is_absent() {
        let hook = control.hook.get().map(|hook| {
            let mut written = obj! { "script" => &hook.script, "timeoutMs" => hook.timeout_ms };
            if let Some(tools) = &hook.tools {
                written.set("tools", record_value(tools));
            }
            written
        });
        value.set("hook", Value::or_null(hook));
    }
    if let Some(quiet_ms) = control.quiet_ms {
        value.set("quietMs", quiet_ms);
    }
    value
}

fn record_value(record: &Record<String>) -> Object {
    record.iter().map(|(name, value)| (name.as_str(), value)).collect()
}

/// Waits for one exchange with the runtime. The end of the context wins over an answer that came meanwhile: one the end
/// cut short is not the provider's.
pub async fn wait<T>(ctx: &Ctx, exchange: impl Future<Output = T>) -> Result<T> {
    let answer = ctx.run(exchange).await;
    ensure(!ctx.is_ended(), Code::Cancelled)?;
    answer
}

/// Reads an answer's body, UTF-8 JSON of at most [`CONTROL_MAX_BYTES`], until `ctx` ends.
pub async fn read_json(ctx: &Ctx, body: Body) -> Result<Bytes> {
    let mut body = wait(ctx, body.read_all(CONTROL_MAX_BYTES)).await?.map_err(|_| Code::ProviderUnavailable)?;
    ensure(std::str::from_utf8(&body).is_ok(), Code::ProviderUnavailable)?;
    // Reading text drops a leading byte order mark.
    if body.starts_with(b"\xEF\xBB\xBF") {
        body = body.slice(3..);
    }
    ensure(jsjson::parse_bytes(&body).is_ok(), Code::ProviderUnavailable)?;
    Ok(body)
}

/// The runtime's answer to `control`, from an answer of this status and JSON body. A failure status is the runtime's
/// error; an answer for another session, work, revision or input is a conflict.
pub fn reply(session: &str, control: &RuntimeControl, status: u16, body: &[u8]) -> Result<Reply> {
    if !(200..300).contains(&status) {
        let code = reported_error(body).unwrap_or(Code::ProviderUnavailable);
        // Below 500, these errors say that the control was refused before anything ran.
        let is_rejection = status < 500
            && matches!(code, Code::Unauthenticated | Code::InvalidInput | Code::Conflict | Code::NotReady);
        Err(if is_rejection { TransportFailure::rejected(code) } else { TransportFailure::uncertain(code) })?;
    }
    match control.operation {
        Operation::Probe => {
            let probe: cruntime::RuntimeProbe = cruntime::decode(body).map_err(|_| Code::Conflict)?;
            ensure(probe.revision == control.expected_revision, Code::Conflict)?;
            Ok(Reply::Probe(probe))
        }
        Operation::Discard => {
            let discard: cruntime::RuntimeDiscard =
                cruntime::decode(body).map_err(|_| Code::ProviderUnavailable)?;
            ensure(discard.session_id == session && discard.revision == control.expected_revision, Code::Conflict)?;
            Ok(Reply::Discard(discard))
        }
        Operation::Cancel | Operation::Stall | Operation::Start | Operation::Status => {
            let observed: RuntimeObservation = cruntime::decode(body).map_err(|_| Code::ProviderUnavailable)?;
            let started = control.input.as_ref().filter(|_| control.operation == Operation::Start);
            let digest = started.map(|input| &input.sha256).or(control.input_digest.as_ref());
            ensure(
                observed.session_id == session
                    && control.work_id.as_ref() == Some(&observed.work_id)
                    && observed.revision == control.expected_revision
                    && observed.input_digest == digest.map_or("", String::as_str),
                Code::Conflict,
            )?;
            Ok(Reply::Observation(observed))
        }
    }
}

/// The error a failed control's body states, when it is one of the runtime contract's.
fn reported_error(body: &[u8]) -> Option<Code> {
    let answer = jsjson::parse_bytes(body).ok()?;
    let answer = answer.as_object().filter(|answer| answer.number("version") == Some(1.0))?;
    RuntimeError::parse(answer.string("error")?.to_str()?).map(code_of)
}

/// What a failed call means: the caller's end is a cancellation, the operation's own bound an unavailable provider, and
/// a refusal the provider states in `provider_code` its fixed category, never its text. Only such a refusal is a
/// confirmed rejection: after anything else the control may have arrived.
pub fn failure(error: Error, provider_code: Option<&str>, bounded: &Ctx, caller: &Ctx) -> Error {
    if caller.is_ended() {
        return TransportFailure::uncertain(Code::Cancelled).into();
    }
    if bounded.is_ended() {
        return TransportFailure::uncertain(Code::ProviderUnavailable).into();
    }
    if error.has::<Failure>() {
        return error;
    }
    let refused = match provider_code {
        Some("AccessDeniedException") => Code::ProviderDenied,
        Some("ValidationException") => Code::InvalidInput,
        Some("ResourceNotFoundException") => Code::NotFound,
        Some("ThrottlingException" | "ServiceQuotaExceededException") => Code::ProviderUnavailable,
        _ => return TransportFailure::uncertain(Code::ProviderUnavailable).into(),
    };
    TransportFailure::rejected(refused).into()
}

/// Whether a Content-Type names JSON: its media type, trimmed and in lower case, is `application/json`.
pub fn is_json(content_type: &str) -> bool {
    let media = content_type.split(';').next().unwrap_or_default();
    js::to_lower_case(&jsjson::JsStr::new(media).trim().lossy()) == "application/json"
}
