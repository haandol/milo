//! A tracker that answers a call's questions as it once did.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, PoisonError};

use async_trait::async_trait;
use base::{Result, err};
use cruntime::TicketEvent;
use cstore::{EventConnection, EventConnectionWriteAccessState, EventProvider, Nullable};
use ctx::Ctx;
use domain::Code;
use events::{
    BeforeTransition, Capabilities, Credential, LabelChange, PollOptions, PollResult, Port, TicketAccess,
    TicketReviewOutcome, TicketReviewWrite, TicketWrite, TicketWriteOutcome, Unchanged,
};
use jsjson::{JsStr, JsString, Object, Value, obj};
use replaytest::Time;
use serde::Deserialize;

/// One question to the tracker port with its answer.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Question {
    pub operation: String,
    connection: Asked,
    credential: Object,
    input: Value,
    /// Whether a transition was announced before it was sent.
    sending: bool,
    /// What the tracker asked the service before it answered.
    callbacks: Vec<Object>,
    pub answer: Value,
    failure: Option<String>,
    /// When the answer came.
    pub now: i64,
}

/// The connection a question was asked of.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
struct Asked {
    id: String,
    revision: f64,
}

/// Answers the questions of one call as recorded, moves the clock to when each answer came, and notes every question that
/// was asked otherwise. The questions of one connection come in their recorded order, and those of a call that asks its
/// connections one after the other in the order of them all.
pub struct RecordedTracker {
    capabilities: HashMap<EventProvider, Capabilities>,
    questions: Vec<Question>,
    is_side_by_side: bool,
    time: Time,
    progress: Mutex<Progress>,
}

#[derive(Default)]
struct Progress {
    answered: Vec<bool>,
    differences: Vec<String>,
}

impl RecordedTracker {
    pub fn new(
        capabilities: HashMap<EventProvider, Capabilities>,
        questions: Vec<Question>,
        is_side_by_side: bool,
        time: Time,
    ) -> RecordedTracker {
        let progress = Progress { answered: vec![false; questions.len()], differences: Vec::new() };
        RecordedTracker { capabilities, questions, is_side_by_side, time, progress: Mutex::new(progress) }
    }

    fn progress(&self) -> MutexGuard<'_, Progress> {
        self.progress.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn differ(&self, difference: String) {
        self.progress().differences.push(difference);
    }

    /// How many questions were answered.
    pub fn asked(&self) -> usize {
        self.progress().answered.iter().filter(|answered| **answered).count()
    }

    /// The questions asked otherwise than recorded, and how many were not asked.
    pub fn differences(&self) -> Vec<String> {
        let mut differences = self.progress().differences.clone();
        if self.asked() != self.questions.len() {
            differences.push(format!("{} of {} questions to the tracker", self.asked(), self.questions.len()));
        }
        differences
    }

    fn ask(
        &self,
        operation: &str,
        connection: &EventConnection,
        credential: &Credential,
        input: impl Into<Value>,
    ) -> Result<&Question> {
        let mut progress = self.progress();
        let is_next = |(at, question): &(usize, &Question)| {
            !progress.answered[*at] && (!self.is_side_by_side || question.connection.id == connection.id)
        };
        let next = self.questions.iter().enumerate().find(is_next);
        let Some((at, question)) = next.filter(|(_, question)| question.operation == operation) else {
            progress.differences.push(format!("{operation} of {}, which was not asked", connection.id));
            return Err(Code::InternalError.into());
        };
        progress.answered[at] = true;
        // The contract changed since the recording: a connection's stored webhook secret is no longer given to its tracker.
        let mut recorded = question.credential.clone();
        recorded.delete("webhookSecret");
        let credential =
            obj! { "token" => &credential.token, "username" => Value::or_null(credential.username.as_ref()) };
        let compared = [
            ("connection", obj! { "id" => &connection.id, "revision" => connection.revision }.into(), {
                let Asked { id, revision } = &question.connection;
                obj! { "id" => id, "revision" => *revision }.into()
            }),
            ("credential", credential.into(), recorded.into()),
            ("input", input.into(), question.input.clone()),
        ];
        for (what, got, wanted) in compared {
            let (got, wanted) = (canonical(&got), canonical(&wanted));
            if got != wanted {
                progress.differences.push(format!("{operation} {what}:\n got {got}\nwant {wanted}"));
            }
        }
        Ok(question)
    }

    /// Moves the clock and answers as recorded.
    fn answer<'a>(&self, question: &'a Question) -> Result<&'a Value> {
        self.time.set(question.now);
        match question.failure.as_deref() {
            None => Ok(&question.answer),
            Some("thrown") => Err(err!("the tracker failed")),
            Some(code) => Err(Code::parse(code).expect("a recorded code").into()),
        }
    }
}

#[async_trait]
impl Port for RecordedTracker {
    fn capabilities(&self, provider: EventProvider) -> Capabilities {
        self.capabilities.get(&provider).copied().unwrap_or_default()
    }

    async fn poll(
        &self,
        _: &Ctx,
        connection: &EventConnection,
        credential: &Credential,
        options: PollOptions,
    ) -> Result<PollResult> {
        let options = obj! { "timeoutMs" => Value::or_null(options.timeout_ms), "now" => options.now };
        let input: Value = [options].into_iter().collect();
        let answer = self.answer(self.ask("poll", connection, credential, input)?)?;
        let sweep = match answer.member("sweep") {
            Value::Undefined => Nullable::Absent,
            Value::Null => Nullable::Null,
            sweep => Nullable::Value(jsjson::from_value(sweep.clone())?),
        };
        Ok(PollResult {
            events: recorded_events(answer.member("events")),
            cursor: answer.member("cursor").as_js().map(|cursor| cursor.to_string()),
            more: answer.member("more").truthy(),
            sweep,
        })
    }

    async fn fetch_issues(
        &self,
        _: &Ctx,
        connection: &EventConnection,
        credential: &Credential,
        object_ids: &[String],
        identifiers: &HashMap<String, String>,
        timeout_ms: Option<i64>,
    ) -> Result<Vec<TicketEvent>> {
        let identifiers: Object = identifiers.iter().map(|(id, identifier)| (id.as_str(), identifier)).collect();
        let timeout = Value::or_null(timeout_ms.map(|timeout_ms| obj! { "timeoutMs" => timeout_ms }));
        let input: Value = [Value::from(object_ids), identifiers.into(), timeout].into_iter().collect();
        let answer = self.answer(self.ask("fetchIssues", connection, credential, input)?)?;
        Ok(recorded_events(answer))
    }

    async fn ticket_access(
        &self,
        _: &Ctx,
        connection: &EventConnection,
        credential: &Credential,
    ) -> Result<TicketAccess> {
        let question = self.ask("ticketAccess", connection, credential, Value::Array(Vec::new()))?;
        let answer = self.answer(question)?;
        let state = answer.member("state").as_js().map(|state| state.to_string()).unwrap_or_default();
        Ok(TicketAccess {
            state: EventConnectionWriteAccessState::parse(&state).expect("a recorded access"),
            reason: answer.member("reason").as_js().map(|reason| reason.to_string()),
        })
    }

    async fn ticket_write(
        &self,
        ctx: &Ctx,
        connection: &EventConnection,
        credential: &Credential,
        input: &TicketWrite,
        before: Option<&dyn BeforeTransition>,
    ) -> Result<TicketWriteOutcome> {
        let given = obj! {
            "objectId" => &input.object_id,
            "url" => Value::or_null(input.url.as_ref()),
            "commentId" => Value::or_null(input.comment_id.as_ref()),
            "body" => &input.body,
            "marker" => &input.marker,
            "stage" => Value::or_null(input.stage.map(|stage| stage.as_str())),
            "states" => jsjson::to_value(&input.states)?,
        };
        let question = self.ask("ticketWrite", connection, credential, given)?;
        if question.sending != before.is_some() {
            self.differ("ticketWrite was given the announcement of a transition differently".to_owned());
        }
        if let Some(before) = before {
            for callback in &question.callbacks {
                before.sending(ctx, &callback.text("sending")).await?;
            }
        }
        let answer = self.answer(question)?;
        Ok(TicketWriteOutcome {
            comment_id: answer.member("commentId").as_js().map(|id| id.to_string()).unwrap_or_default(),
            transitioned: answer.member("transitioned").truthy(),
            state: match answer.member("state") {
                Value::Undefined => Nullable::Absent,
                state => state.as_js().map_or(Nullable::Null, |state| Nullable::Value(state.to_string())),
            },
        })
    }

    async fn ticket_review(
        &self,
        _: &Ctx,
        connection: &EventConnection,
        credential: &Credential,
        input: &TicketReviewWrite,
        unchanged: &Unchanged<'_>,
    ) -> Result<TicketReviewOutcome> {
        let label = input.label.map(|label| match label {
            LabelChange::Add => "add",
            LabelChange::Remove => "remove",
        });
        let given = obj! {
            "objectId" => &input.object_id,
            "url" => Value::or_null(input.url.as_ref()),
            "section" => Value::or_null(input.section.as_ref()),
            "label" => Value::or_null(label),
        };
        let question = self.ask("ticketReview", connection, credential, given)?;
        for callback in &question.callbacks {
            let (title, text) = (callback.text("title"), callback.text("text"));
            let is_unchanged = unchanged(&title, &text);
            if Some(is_unchanged) != callback.bool("unchanged") {
                self.differ(format!("a ticket of {title:?} and {text:?} counts as unchanged: {is_unchanged}"));
            }
        }
        let answer = self.answer(question)?;
        Ok(match answer.member("outcome").as_js() {
            Some(outcome) if outcome == "written" => TicketReviewOutcome::Written,
            _ => TicketReviewOutcome::Skipped,
        })
    }
}

/// The recorded events a tracker answered with.
pub fn recorded_events(events: &Value) -> Vec<TicketEvent> {
    let events = events.as_array().expect("recorded events").iter();
    events
        .map(|event| event_of(event).unwrap_or_else(|| panic!("a tracker's event: {}", event.to_json())))
        .collect()
}

/// The event as the tracker port gives it; None for one whose members are of other names or types than the event
/// contract's, which no tracker connector makes.
pub fn event_of(event: &Value) -> Option<TicketEvent> {
    const NEEDED: [&str; 6] = ["objectId", "revision", "occurredAt", "kind", "title", "body"];
    const TICKET: [&str; 5] = ["identifier", "state", "labels", "priority", "createdAt"];
    let is_one_of = |key: &JsStr, names: &[&str]| names.iter().any(|name| key == *name);
    let given = event.as_object()?;
    let mut is_known = NEEDED.iter().all(|key| !given.member(key).is_nullish())
        && given.keys().all(|key| is_one_of(key, &NEEDED) || is_one_of(key, &["url", "ticket"]));
    if let Some(ticket) = given.object("ticket") {
        is_known &= ticket.keys().all(|key| is_one_of(key, &TICKET));
    }
    is_known.then(|| jsjson::from_value(event.clone()).ok()).flatten()
}

/// The value's JSON with the members of each object in the order of their names and without null ones, for what no rule
/// orders.
pub fn canonical(value: &Value) -> String {
    fn sorted(value: &Value) -> Value {
        match value {
            Value::Array(items) => items.iter().map(sorted).collect(),
            Value::Object(object) => {
                let given = object.iter().filter(|(_, value)| !value.is_nullish());
                let mut members: Vec<(JsString, Value)> =
                    given.map(|(key, value)| (key.into(), sorted(value))).collect();
                members.sort_unstable_by(|(a, _), (b, _)| a.cmp(b));
                members.into_iter().collect::<Object>().into()
            }
            value => value.clone(),
        }
    }
    sorted(value).to_json()
}
