use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use async_trait::async_trait;
use base::{Error, Result};
use connectors::source::Authority;
use ctx::Ctx;
use jsjson::Value;
use store::{Kind, Store};
use storetest::{Document, Table};

use super::{Call, Case, Fixture, Rules, sorted_json};
use crate::Time;
use crate::world::records;

/// What the ports of a recorded call answer. A question is answered by the first recorded answer to the same question
/// that was not given yet; before that, the records are changed as they were then, and Milo's authority for a write is
/// checked. A question that was not recorded fails and is noted.
pub struct Recording {
    fixture: &'static Fixture,
    table: Arc<Table>,
    store: Arc<Store>,
    time: Time,
    progress: Mutex<Progress>,
}

#[derive(Default)]
struct Progress {
    source: Vec<Recorded>,
    runner: Vec<Recorded>,
    differences: Vec<String>,
    bystander: Option<Arc<dyn Bystander>>,
}

struct Recorded {
    call: Arc<Call>,
    /// The input as questions are compared.
    input: String,
    is_given: bool,
}

/// Which port a question goes to.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Asked {
    Source,
    Runner,
}

/// A question that a port is about to answer.
pub struct Question<'a> {
    pub ctx: &'a Ctx,
    /// The name of the port's operation, as [`Call::operation`] is.
    pub operation: &'static str,
    /// The arguments as [`Call::input`] keeps them.
    pub input: &'a Value,
    /// Milo's authority for a write to the provider.
    pub authority: Option<&'a dyn Authority>,
    /// Whether the recording answers it.
    pub is_recorded: bool,
}

/// What a test puts before the recording.
#[async_trait]
pub trait Bystander: Send + Sync {
    /// Sees each question before it is answered, and may answer it instead; None leaves it to the recording.
    async fn asked(&self, question: Question<'_>) -> Option<Result<Value>>;
}

impl Recording {
    pub(super) fn new(
        fixture: &'static Fixture,
        case: &Case,
        table: Arc<Table>,
        store: Arc<Store>,
        time: Time,
    ) -> Recording {
        let recorded = |calls: &[Call]| calls.iter().cloned().map(Recorded::new).collect();
        let progress =
            Progress { source: recorded(&case.source), runner: recorded(&case.runner), ..Progress::default() };
        Recording { fixture, table, store, time, progress: Mutex::new(progress) }
    }

    /// Adds an answer of the source provider after the recorded ones.
    pub fn expect(&self, call: Call) {
        self.progress().source.push(Recorded::new(call));
    }

    /// Puts the bystander before the recording, in the place of the one before it.
    pub fn watch(&self, bystander: Arc<dyn Bystander>) {
        self.progress().bystander = Some(bystander);
    }

    /// What was asked otherwise than recorded so far.
    pub fn unexpected(&self) -> Vec<String> {
        self.progress().differences.clone()
    }

    /// The same, with the recorded questions nobody asked.
    pub fn differences(&self) -> Vec<String> {
        let progress = self.progress();
        let missing = progress.source.iter().chain(&progress.runner).filter(|recorded| !recorded.is_given);
        let missing =
            missing.map(|Recorded { call, input, .. }| format!("{} was not asked: {input}", call.operation));
        progress.differences.iter().cloned().chain(missing).collect()
    }

    /// Notes a difference that a port or a hook of the suite itself found.
    pub fn note(&self, difference: String) {
        self.progress().differences.push(difference);
    }

    /// Fails a question that no recording has.
    pub(super) fn unrecorded<T>(&self, question: &str) -> Result<T> {
        self.note(format!("an unrecorded question: {question}"));
        Err(Error::msg("a question that was not recorded"))
    }

    /// The recorded answer to a question to the source provider.
    pub(super) async fn answer(
        &self,
        ctx: &Ctx,
        operation: &'static str,
        input: Vec<Value>,
        authority: Option<&dyn Authority>,
    ) -> Result<Value> {
        let input = Value::from(input);
        if let Some(answer) = self.bystander_answer(ctx, Asked::Source, operation, &input, authority).await {
            return answer;
        }
        let call = self.take(Asked::Source, operation, &input)?;
        self.apply(call.before_authorize, call.injected).await;
        if let (Some(recorded), Some(authority)) = (&call.authorized, authority) {
            let checked = authority.check(ctx).await;
            if checked.is_ok() != (recorded == "ok") {
                self.note(format!("the authority for {operation} was {checked:?}, recorded {recorded}"));
            }
            if let Err(refused) = checked {
                self.arrive(&call);
                return Err(refused);
            }
        }
        self.finish(&call).await
    }

    /// What the bystander answers instead of the recording.
    pub(super) async fn bystander_answer(
        &self,
        ctx: &Ctx,
        asked: Asked,
        operation: &'static str,
        input: &Value,
        authority: Option<&dyn Authority>,
    ) -> Option<Result<Value>> {
        let bystander = self.progress().bystander.clone()?;
        let is_recorded = self.progress().next(asked, operation, &self.asked(operation, input)).is_some();
        bystander.asked(Question { ctx, operation, input, authority, is_recorded }).await
    }

    /// The first recorded call of the question that was not given yet.
    pub(super) fn take(&self, asked: Asked, operation: &'static str, input: &Value) -> Result<Arc<Call>> {
        let input = self.asked(operation, input);
        let mut progress = self.progress();
        if let Some(recorded) = progress.next(asked, operation, &input) {
            recorded.is_given = true;
            return Ok(recorded.call.clone());
        }
        let recorded = progress.of(asked).iter().filter(|recorded| recorded.call.operation == operation);
        let recorded = recorded.map(|Recorded { input, is_given, .. }| {
            format!("\n recorded{} {input}", if *is_given { " and given" } else { "" })
        });
        let recorded: String = recorded.collect();
        progress.differences.push(format!("{operation} was asked otherwise: {input}{recorded}"));
        Err(Error::msg("a question that was not recorded"))
    }

    fn asked(&self, operation: &str, input: &Value) -> String {
        (self.fixture.rules.asked)(operation, sorted_json(input))
    }

    /// Changes the records as they were when the answer came, moves the time and gives the answer.
    pub(super) async fn finish(&self, call: &Call) -> Result<Value> {
        self.apply(call.after_answer, call.injected).await;
        self.arrive(call);
        call.error().map_or_else(|| Ok(call.answer.clone()), Err)
    }

    /// Moves the time to when the answer came. Answers to concurrent questions come in any order, so it never goes back.
    pub(super) fn arrive(&self, call: &Call) {
        let _one_at_a_time = self.progress();
        self.time.set(call.now.unwrap_or_default().max(self.time.now()));
    }

    /// Writes the state's records that the store holds at an earlier revision, and those it lacks unless the services
    /// write such themselves, and removes the memberships the state lacks: what changed while a port answered, such as a
    /// revoked role or a paused project.
    async fn apply(&self, state: Option<usize>, injected: bool) {
        let Some(state) = state else { return };
        let Rules { kinds, created, .. } = self.fixture.rules;
        let held = records(&self.store, kinds).await;
        let is_change = |document: &Document| {
            let kind = Kind::parse(&document.kind).expect("a recorded kind");
            match held.json(kind, &document.id) {
                Some(_) => held.object(kind, &document.id).number("revision") < Some(document.revision as f64),
                None => injected || !created.contains(&kind),
            }
        };
        let mut changed = self.fixture.documents(state).documents;
        changed.retain(is_change);
        self.table.write(&changed).await;
        let kept = self.fixture.records(state);
        let removed = held.of(Kind::Memberships).map(|(id, _)| id);
        let removed: Vec<&str> = removed.filter(|id| kept.json(Kind::Memberships, id).is_none()).collect();
        for id in removed {
            self.table.remove(Kind::Memberships, id).await;
        }
    }

    fn progress(&self) -> MutexGuard<'_, Progress> {
        self.progress.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Progress {
    fn of(&mut self, asked: Asked) -> &mut Vec<Recorded> {
        match asked {
            Asked::Source => &mut self.source,
            Asked::Runner => &mut self.runner,
        }
    }

    /// The recorded question that this one is, if it was not answered yet.
    fn next(&mut self, asked: Asked, operation: &str, input: &str) -> Option<&mut Recorded> {
        let mut recorded = self.of(asked).iter_mut();
        recorded.find(|next| !next.is_given && next.call.operation == operation && next.input == input)
    }
}

impl Recorded {
    fn new(call: Call) -> Recorded {
        Recorded { input: sorted_json(&call.input), call: Arc::new(call), is_given: false }
    }
}
