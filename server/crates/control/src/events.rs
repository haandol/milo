//! What an event asks of the dispatcher or of a conductor step. No event carries authority: at most it names the run and
//! the conductor of a step, says when a pass was due, or starts a pass that reads what to do from the canonical store.

use std::sync::LazyLock;

use base::Result;
use jsjson::{JsStr, Object, Value, parse_bytes};
use ports::{CONTROL_EVENT_SOURCE, CONTROL_EVENT_TYPE};
use regex::Regex;

/// What the state machine passes to each step: the run and the conductor, and how many steps the conductor took.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StepEvent {
    pub run_id: String,
    pub conductor: String,
    pub steps_taken: i64,
}

/// The event is no step event of the state machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MalformedEvent;

impl std::fmt::Display for MalformedEvent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the step event is malformed")
    }
}

impl std::error::Error for MalformedEvent {}

fn object(event: &[u8]) -> Option<Object> {
    match parse_bytes(event) {
        Ok(Value::Object(event)) => Some(event),
        _ => None,
    }
}

/// The member as a text of one to `limit` characters.
fn name(event: &Object, key: &str, limit: usize) -> Option<String> {
    let name = event.string(key).filter(|name| (1..=limit).contains(&name.code_point_count()))?;
    Some(name.well_formed().into_owned())
}

impl StepEvent {
    /// Reads the event strictly: `runId` (1 to 64 characters), `conductor` (1 to 80) and `loop` (a whole number up to
    /// 1,000,000, 0 when absent), and nothing else.
    pub fn read(event: &[u8]) -> Result<StepEvent, MalformedEvent> {
        StepEvent::of(&object(event).ok_or(MalformedEvent)?).ok_or(MalformedEvent)
    }

    fn of(event: &Object) -> Option<StepEvent> {
        let known = ["runId", "conductor", "loop"].map(JsStr::new);
        if event.keys().any(|key| !known.contains(&key)) {
            return None;
        }
        let steps_taken = match event.get("loop") {
            None => 0.0,
            Some(steps) => steps.as_number().filter(|steps| is_step_count(*steps))?,
        };
        let (run_id, conductor) = (name(event, "runId", 64)?, name(event, "conductor", 80)?);
        Some(StepEvent { run_id, conductor, steps_taken: steps_taken as i64 })
    }
}

fn is_step_count(steps: f64) -> bool {
    steps.fract() == 0.0 && (0.0..=1_000_000.0).contains(&steps)
}

/// The conductor whose execution of the state machine the event reports as ended: SUCCEEDED, FAILED, TIMED_OUT or
/// ABORTED. None for any other event: the schedule's, a change announcement, an execution of another machine or one still
/// running, a malformed one.
///
/// A conductor is its execution's name, so it counts as ended even while the running executions still list it. The event
/// grants nothing else: at most the run that names this conductor gets a new one, which continues it, and a step of a
/// superseded conductor changes nothing.
pub fn ended_conductor(event: &[u8], state_machine_arn: &str) -> Option<String> {
    let event = object(event)?;
    if event.string("source")? != "aws.states"
        || event.string("detail-type")? != "Step Functions Execution Status Change"
    {
        return None;
    }
    let detail = event.object("detail")?;
    let conductor = name(detail, "name", 80)?;
    let status = detail.string("status")?;
    if !["SUCCEEDED", "FAILED", "TIMED_OUT", "ABORTED"].into_iter().any(|ended| status == ended) {
        return None;
    }
    let execution = format!("{}:{conductor}", state_machine_arn.replacen(":stateMachine:", ":execution:", 1));
    let is_ours = detail.string("stateMachineArn")? == state_machine_arn
        && detail.string("executionArn")? == execution.as_str();
    is_ours.then_some(conductor)
}

/// A date and time of UTC in the form of ISO 8601, with seconds and any fraction of them, as EventBridge Scheduler writes
/// a scheduled time. Only days that exist match.
static SCHEDULED_TIME: LazyLock<Regex> = LazyLock::new(|| {
    let leap_day = r"(?:\d\d[2468][048]|\d\d[13579][26]|\d\d0[48]|[02468][048]00|[13579][26]00)-02-29";
    let day = r"\d{4}-(?:(?:0[13578]|1[02])-(?:0[1-9]|[12]\d|3[01])|(?:0[469]|11)-(?:0[1-9]|[12]\d|30)|02-(?:0[1-9]|1\d|2[0-8]))";
    let time = r"(?:[01]\d|2[0-3]):[0-5]\d:[0-5]\d(?:\.\d+)?Z";
    js::ascii_pattern(&format!("^(?:{leap_day}|{day})T{time}$"))
});

/// When the schedule started the pass the event asks for, in milliseconds since the epoch; None for any other event, or an
/// input the schedule did not fill. It only times the pass, which hands over before the next one, a minute later.
pub fn scheduled_for(event: &[u8]) -> Option<i64> {
    let event = object(event)?;
    let at = event.string("scheduledAt")?.to_str().filter(|at| SCHEDULED_TIME.is_match(at))?;
    let at = js::date_parse(at);
    (!at.is_nan()).then_some(at as i64)
}

/// Whether the event is a change announcement of the API. What else it says is ignored.
pub fn is_announcement(event: &[u8]) -> bool {
    let is_ours = |event: Object| {
        event.string("source").is_some_and(|source| source == CONTROL_EVENT_SOURCE)
            && event.string("detail-type").is_some_and(|kind| kind == CONTROL_EVENT_TYPE)
    };
    object(event).is_some_and(is_ours)
}
