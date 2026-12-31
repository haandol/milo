//! The messages of the worker's channel. What the task sends is an [`Order`], what the worker sends a [`Message`]; each
//! is one JSON object whose `type` names it.

use std::fmt;
use std::path::Path;

use cruntime::{DiscardHook, HookResult, Nullable, RuntimeInput, RuntimeObservationPhase, RuntimeProbeReadiness};
use domain::RUNTIME_PHASES;
use jsjson::{Object, Value};
use rt_process::watch::Event;
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::{DiscardResult, Outcome};

/// What the task sends the worker.
#[derive(Serialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum Order<'a> {
    /// Starts the worker's operation, once it booted.
    Launch(Launch<'a>),
    /// Hands a ready worker the loopback model gateway, which starts the work.
    #[serde(rename_all = "camelCase")]
    Run { base_url: &'a str },
    /// Asks the worker to stop its work and report what it has.
    Cancel,
    /// Orders the worker's waiting model process stopped as stalled if it stayed that quiet.
    #[serde(rename_all = "camelCase")]
    Stall { quiet_ms: i64 },
}

impl Order<'_> {
    /// Whether the operation cannot go on when the order never reaches the worker.
    pub(crate) fn required(&self) -> bool {
        matches!(self, Order::Launch(_) | Order::Run { .. })
    }
}

/// The operation the worker performs: a round of `input`, a probe without one, or a cached workspace's removal when
/// `discard` is present, null for a removal without a hook. It carries only operation data and image tool paths; keys
/// and signed object grants never enter it.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Launch<'a> {
    pub input: Option<&'a RuntimeInput>,
    pub model: &'a str,
    /// The isolation the worker builds.
    pub sandbox: &'a rt_sandbox::sandbox::Options,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace_cache: Option<&'a Path>,
    #[serde(skip_serializing_if = "Nullable::is_absent")]
    pub discard: Nullable<&'a DiscardHook>,
}

/// What the worker sends the task.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum Message {
    /// The worker listens for its launch.
    Boot,
    /// The worker's readiness once its native probe passed; the work waits for its run.
    Ready { readiness: RuntimeProbeReadiness },
    /// The work actually started, at a Unix time in milliseconds.
    Started { at: i64 },
    /// The step the running work reached.
    Phase { phase: RuntimeObservationPhase },
    /// What the work's model process did.
    Model { event: Event },
    /// The round's outcome; it proves nothing until the worker ended normally.
    Completed { outcome: Outcome },
    /// The answer to a probe.
    Probed { readiness: RuntimeProbeReadiness },
    /// The answer to a cached workspace's removal.
    Discarded(DiscardResult),
}

/// A line of the channel that is no message of the worker's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InvalidMessage;

impl fmt::Display for InvalidMessage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("invalid worker message")
    }
}

impl std::error::Error for InvalidMessage {}

impl Message {
    /// Reads one line of the channel strictly: each message has all of its members and no other, each of its own type.
    /// None is a message of Node's own channel, which never reaches the task.
    pub fn parse(line: &[u8]) -> Result<Option<Message>, InvalidMessage> {
        let Ok(Value::Object(message)) = jsjson::parse_bytes(line) else { return Err(InvalidMessage) };
        let command = message.string("cmd").and_then(|command| command.strip_prefix("NODE_"));
        if command.is_some_and(|command| !command.is_empty()) {
            return Ok(None);
        }
        read(message).map(Some).ok_or(InvalidMessage)
    }
}

fn read(mut message: Object) -> Option<Message> {
    let kind = message.delete("type")?;
    Some(match kind.as_js()?.to_str()? {
        "boot" => {
            let [] = members(message, [])?;
            Message::Boot
        }
        "ready" => {
            let [readiness] = members(message, ["readiness"])?;
            Message::Ready { readiness: read_readiness(readiness)? }
        }
        "started" => {
            let [at] = members(message, ["at"])?;
            // A time past what an i64 holds cannot be one the worker read from its clock.
            Message::Started { at: whole(&at).filter(|at| *at < i64::MAX as f64)? as i64 }
        }
        "phase" => {
            let [phase] = members(message, ["phase"])?;
            let phase = RuntimeObservationPhase::parse(phase.as_js()?.to_str()?)?;
            Message::Phase { phase: RUNTIME_PHASES.contains(&phase).then_some(phase)? }
        }
        "model" => {
            let [event] = members(message, ["event"])?;
            Message::Model { event: Event::parse(event.as_js()?.to_str()?)? }
        }
        "completed" => {
            let [outcome] = members(message, ["outcome"])?;
            Message::Completed { outcome: read_outcome(outcome)? }
        }
        "probed" => {
            let [readiness] = members(message, ["readiness"])?;
            Message::Probed { readiness: read_readiness(readiness)? }
        }
        "discarded" => {
            let [discarded, hook] = members(message, ["discarded", "hook"])?;
            let hook = nullable(hook, |hook| document::<HookResult>("hookResult", hook))?;
            Message::Discarded(DiscardResult { discarded: discarded.as_bool()?, hook })
        }
        _ => return None,
    })
}

/// The object's values of exactly these keys; None when it lacks one or has another.
fn members<const N: usize>(mut object: Object, keys: [&str; N]) -> Option<[Value; N]> {
    if object.len() != N {
        return None;
    }
    let values = keys.map(|key| object.delete(key));
    values.iter().all(Option::is_some).then(|| values.map(Option::unwrap_or_default))
}

/// A value that may be null: Some(None) for null and None when it is neither null nor what `read` takes.
fn nullable<T>(value: Value, read: impl FnOnce(Value) -> Option<T>) -> Option<Option<T>> {
    if value.is_null() { Some(None) } else { read(value).map(Some) }
}

fn text(value: Value) -> Option<String> {
    value.as_js().map(|text| text.well_formed().into_owned())
}

/// A whole number that is not negative.
fn whole(value: &Value) -> Option<f64> {
    value.as_number().filter(|number| *number >= 0.0 && number.trunc() == *number)
}

/// A valid instance of the named contract document.
fn document<T: DeserializeOwned>(name: &str, value: Value) -> Option<T> {
    cruntime::check(name, &value).ok()?;
    jsjson::from_value(value).ok()
}

fn read_readiness(value: Value) -> Option<RuntimeProbeReadiness> {
    const KEYS: [&str; 5] = ["runtime", "codex", "adrWriter", "ontologyWriter", "modelConfigured"];
    let Value::Object(readiness) = value else { return None };
    let [runtime, codex, adr_writer, ontology_writer, model_configured] = members(readiness, KEYS)?;
    Some(RuntimeProbeReadiness {
        runtime: runtime.as_bool()?,
        codex: nullable(codex, text)?,
        adr_writer: nullable(adr_writer, text)?,
        ontology_writer: nullable(ontology_writer, text)?,
        model_configured: model_configured.as_bool()?,
    })
}

fn read_outcome(value: Value) -> Option<Outcome> {
    /// The largest integer a JSON number carries exactly.
    const MAX_SAFE_INTEGER: f64 = ((1_i64 << 53) - 1) as f64;
    let Value::Object(outcome) = value else { return None };
    let [result, error, terminated, active_ms] = members(outcome, ["result", "error", "terminated", "activeMs"])?;
    Some(Outcome {
        result: nullable(result, |result| document("runtimeResult", result))?,
        error: nullable(error, |error| document("runtimeError", error))?,
        terminated: terminated.as_bool()?,
        active_ms: whole(&active_ms).filter(|ms| *ms <= MAX_SAFE_INTEGER)? as i64,
    })
}
