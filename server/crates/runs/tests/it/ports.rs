//! The runner, the conductors and the picks of a recorded call. Each answers in turn as it was recorded and moves the time to
//! when that answer came. What it is asked in another way it notes, and it fails a question that was not the next one.

use std::collections::HashSet;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use async_trait::async_trait;
use base::{Error, Result, err};
use cruntime::{RuntimeCheckResult, RuntimeReviewResult};
use cstore::Run;
use ctx::Ctx;
use domain::Failure;
use jsjson::{Object, Value};
use ports::{
    CONDUCTOR_FIRST_STEP_MS, CollectedRounds, ConductorPort, Lifecycle, Observation, Recovery, Runner,
    ToolReadiness, Unsupported, WorkResult,
};
use replaytest::ports::sorted_json;
use replaytest::{RenamedIds, Time};
use runs::ClaimPicks;
use storetest::Table;
use tickets::ClaimPick;

use crate::recording::{
    Collected, ConductorCall, HookCall, LifecycleEvent, PickCall, Replay, RunnerCall, Write, work_result,
};

/// What came out differently from the recording.
#[derive(Default)]
pub struct Notes(Mutex<Noted>);

#[derive(Default)]
struct Noted {
    differences: Vec<String>,
    /// What was compared, what it was and what was recorded; the ids of the records the call created are matched later.
    compared: Vec<(String, String, String)>,
}

impl Notes {
    fn noted(&self) -> MutexGuard<'_, Noted> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn note(&self, difference: impl Into<String>) {
        self.noted().differences.push(difference.into());
    }

    /// Notes the value unless it is the recorded one.
    pub fn same<T: PartialEq + std::fmt::Debug>(&self, what: &str, value: T, recorded: T) {
        if value != recorded {
            self.note(format!("{what}: {value:?}, recorded {recorded:?}"));
        }
    }

    /// The differences so far, those of texts judged with the ids in their place.
    pub fn differences(&self, ids: &RenamedIds) -> Vec<String> {
        let noted = self.noted();
        let mut differences: Vec<String> =
            noted.differences.iter().map(|difference| ids.applied(difference)).collect();
        for (what, text, recorded) in &noted.compared {
            let text = ids.applied(text);
            if text != *recorded {
                differences.push(format!("{what}:\n got {text}\nwant {recorded}"));
            }
        }
        differences
    }
}

/// A recorded call of a port or a follower.
pub trait Named {
    fn name(&self) -> &str;
}

impl Named for RunnerCall {
    fn name(&self) -> &str {
        &self.operation
    }
}

impl Named for ConductorCall {
    fn name(&self) -> &str {
        &self.operation
    }
}

impl Named for PickCall {
    fn name(&self) -> &str {
        "pick"
    }
}

impl Named for HookCall {
    fn name(&self) -> &str {
        &self.hook
    }
}

/// Recorded calls that are made again one after another.
pub struct Turns<T> {
    calls: Vec<T>,
    made: Mutex<usize>,
    pub notes: Arc<Notes>,
}

impl<T: Named> Turns<T> {
    pub fn new(calls: Vec<T>, notes: Arc<Notes>) -> Turns<T> {
        Turns { calls, made: Mutex::default(), notes }
    }

    /// The next recorded call, which must be one of this name.
    pub fn next(&self, name: &str) -> Result<&T> {
        let mut made = self.made.lock().unwrap_or_else(PoisonError::into_inner);
        let call = self.calls.get(*made);
        *made += 1;
        match call {
            Some(call) if call.name() == name => return Ok(call),
            Some(call) => self.notes.note(format!("call {made} is {name}, recorded {}", call.name())),
            None => self.notes.note(format!("an extra call of {name}")),
        }
        Err(err!("a call that was not recorded"))
    }

    /// Notes when not every recorded call was made.
    pub fn end(&self) {
        let made = *self.made.lock().unwrap_or_else(PoisonError::into_inner);
        if made < self.calls.len() {
            let recorded: Vec<&str> = self.calls.iter().map(Named::name).collect();
            self.notes.note(format!("{made} calls were made of {recorded:?}"));
        }
    }
}

/// The code of a public failure, `thrown` for any other error.
pub fn code(error: &Error) -> String {
    error.find::<Failure>().map_or_else(|| "thrown".to_owned(), |failure| failure.code.to_string())
}

/// Puts records into the table as another writer left them.
pub async fn write(table: &Table, writes: &[Write], ids: &RenamedIds) {
    for write in writes {
        table.write(&[write.document(ids.applied(&write.record.to_json()))]).await;
    }
}

/// Tells the step what the recorded runner or executor told it, and fails with the callback that fails.
pub async fn tell(ctx: &Ctx, notes: &Notes, events: &[LifecycleEvent], lifecycle: &Lifecycle) -> Result<()> {
    for event in events {
        let Some(step) = &lifecycle.callbacks else {
            notes.note(format!("nobody was told of {}", event.event));
            continue;
        };
        let told = match &*event.event {
            "waiting" => step.waiting(ctx).await,
            "started" => {
                let started = step.started(ctx, event.work_id.as_deref().unwrap_or_default()).await;
                started.map(|allowance| {
                    if let Some(recorded) = event.answer {
                        notes.same("the remaining time", allowance.remaining_ms, recorded);
                    }
                })
            }
            _ => {
                step.model_calls(event.round.clone().expect("the event's round").into());
                continue;
            }
        };
        notes.same(
            &format!("the failure of {}", event.event),
            told.as_ref().err().map(code),
            event.failure.clone(),
        );
        told?;
    }
    Ok(())
}

/// The runner of a recorded call.
pub struct RecordedRunner {
    turns: Turns<RunnerCall>,
    observes: bool,
    time: Time,
    table: Arc<Table>,
    /// The results it answered, each with the recorded object.
    results: Mutex<Vec<(WorkResult, Object)>>,
}

impl RecordedRunner {
    pub fn new(replay: &Replay, time: Time, table: Arc<Table>, notes: Arc<Notes>) -> RecordedRunner {
        let turns = Turns::new(replay.runner.clone(), notes);
        RecordedRunner { turns, observes: replay.observes, time, table, results: Mutex::default() }
    }

    pub fn end(&self) {
        self.turns.end();
    }

    /// The result as it was recorded, with its members in that order.
    pub fn result_object(&self, result: &WorkResult) -> Object {
        let results = self.results.lock().unwrap_or_else(PoisonError::into_inner);
        let answered = results.iter().rev().find(|(answered, _)| answered == result);
        answered.expect("a result the runner answered").1.clone()
    }

    async fn arrive(&self, call: &RunnerCall) {
        self.time.set(call.now);
        write(&self.table, &call.writes, &RenamedIds::default()).await;
    }

    fn collect(&self, call: &RunnerCall, report: &CollectedRounds) {
        for Collected { round, run_id } in &call.collected {
            report(round.clone().into(), run_id.as_deref());
        }
    }
}

/// The work input's JSON. Its snapshot is the provider's answer, whose members come in no order that says anything.
fn input_json(input: &Object) -> String {
    let mut input = input.clone();
    if let Some(snapshot) = input.get_mut("snapshot") {
        *snapshot = jsjson::parse(sorted_json(snapshot)).expect("the snapshot");
    }
    input.to_json()
}

#[async_trait]
impl Runner for RecordedRunner {
    async fn readiness(&self, _: &Ctx) -> Result<ToolReadiness> {
        self.turns.next("readiness").map(|_| ToolReadiness::default())
    }

    async fn perform(&self, ctx: &Ctx, input: Object, lifecycle: &Lifecycle) -> Result<WorkResult> {
        let call = self.turns.next("perform")?;
        let notes = &self.turns.notes;
        let recorded = call.input.as_object().map(input_json).unwrap_or_default();
        notes.noted().compared.push(("the work input".to_owned(), input_json(&input), recorded));
        notes.same("the execution it follows", &lifecycle.attach, &call.attach);
        notes.same("whether the step may detach", lifecycle.detach.is_some(), call.detach);
        let told = tell(ctx, notes, &call.events, lifecycle).await;
        self.arrive(call).await;
        told?;
        if let Some(failure) = call.failed.error() {
            return Err(failure);
        }
        let result = work_result(&call.answer).map_err(Error::msg)?;
        let object = call.answer.as_object().expect("a work result").clone();
        self.results.lock().unwrap_or_else(PoisonError::into_inner).push((result.clone(), object));
        Ok(result)
    }

    async fn assess(&self, _: &Ctx, _: Object, _: &Lifecycle) -> Result<RuntimeReviewResult> {
        self.turns.next("assess").map(|_| unreachable!("no recorded call assesses"))
    }

    async fn check(&self, _: &Ctx, _: Object, _: &Lifecycle) -> Result<RuntimeCheckResult> {
        self.turns.next("check").map(|_| unreachable!("no recorded call checks"))
    }

    async fn recover(&self, _: &Ctx, followed: &HashSet<String>, collected: CollectedRounds) -> Result<Recovery> {
        let call = self.turns.next("recover")?;
        let recorded: HashSet<String> = call.followed.iter().flatten().cloned().collect();
        self.turns.notes.same("the executions it leaves", followed, &recorded);
        self.collect(call, &collected);
        self.arrive(call).await;
        if let Some(failure) = call.failed.error() {
            return Err(failure);
        }
        let live = call.answer.member("followed").as_array().unwrap_or_default();
        Ok(Recovery {
            terminated: call.answer.member("terminated").truthy(),
            followed: live.iter().filter_map(|id| Some(id.as_js()?.to_str()?.to_owned())).collect(),
        })
    }

    async fn observe(&self, _: &Ctx, run_id: &str, collected: CollectedRounds) -> Result<Observation> {
        if !self.observes {
            Err(Unsupported)?;
        }
        let call = self.turns.next("observe")?;
        self.turns.notes.same("the run it reads", run_id, &call.run_id);
        self.collect(call, &collected);
        self.arrive(call).await;
        if let Some(failure) = call.failed.error() {
            return Err(failure);
        }
        let answer = call.answer.as_js().and_then(|answer| answer.to_str());
        Ok(match answer {
            Some("ended") => Observation::Ended,
            Some("running") => Observation::Running,
            Some("unknown") => Observation::Unknown,
            answer => panic!("a recorded observation {answer:?}"),
        })
    }
}

/// The conductor port of a recorded call.
pub struct RecordedConductors {
    turns: Turns<ConductorCall>,
    first_step_ms: Option<i64>,
    time: Time,
    /// The conductors it was asked to start, each as `run conductor`.
    started: Mutex<Vec<String>>,
}

impl RecordedConductors {
    pub fn new(replay: &Replay, time: Time, notes: Arc<Notes>) -> RecordedConductors {
        let turns = Turns::new(replay.conductors.clone(), notes);
        RecordedConductors { turns, first_step_ms: replay.first_step_ms, time, started: Mutex::default() }
    }

    pub fn end(&self) {
        self.turns.end();
    }

    pub fn started(&self) -> Vec<String> {
        self.started.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

#[async_trait]
impl ConductorPort for RecordedConductors {
    async fn start(&self, _: &Ctx, run_id: &str, conductor: &str) -> Result<()> {
        let call = self.turns.next("start")?;
        self.started.lock().unwrap_or_else(PoisonError::into_inner).push(format!("{run_id} {conductor}"));
        self.time.set(call.now);
        call.failed.error().map_or(Ok(()), Err)
    }

    async fn live(&self, _: &Ctx) -> Result<Option<HashSet<String>>> {
        let call = self.turns.next("live")?;
        self.time.set(call.now);
        if let Some(failure) = call.failed.error() {
            return Err(failure);
        }
        Ok(call.answer.as_ref().map(|live| live.iter().cloned().collect()))
    }

    fn first_step_ms(&self) -> i64 {
        self.first_step_ms.unwrap_or(CONDUCTOR_FIRST_STEP_MS)
    }
}

/// The claim session of a recorded pass.
pub struct RecordedPicks {
    pub turns: Turns<PickCall>,
    pub time: Time,
}

#[async_trait]
impl ClaimPicks for RecordedPicks {
    async fn pick(&mut self, _: &Ctx, run: &Run) -> Result<ClaimPick> {
        let call = self.turns.next("pick")?;
        self.turns.notes.same("the picked run", &run.id, &call.run_id);
        self.time.set(call.now);
        if let Some(failure) = call.failed.error() {
            return Err(failure);
        }
        Ok(match call.answer.as_deref() {
            Some("claim") => ClaimPick::Claim,
            Some("wait") => ClaimPick::Wait,
            Some("skip") => ClaimPick::Skip,
            answer => panic!("a recorded pick {answer:?}"),
        })
    }
}

/// The recorded value of a member that may be the text of an infinite number.
pub fn number(value: &Value) -> f64 {
    match value.as_js().and_then(|text| text.to_str()) {
        Some("Infinity") => f64::INFINITY,
        Some("-Infinity") => f64::NEG_INFINITY,
        _ => value.as_number().expect("a recorded number"),
    }
}
