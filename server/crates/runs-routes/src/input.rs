//! The bodies these routes read themselves. Whatever does not fit is `invalid_input`.

use base::Result;
use cstore::{TaskKind, WriteSettlementOutcome};
use jsjson::{Object, Value};
use projects::FeedbackInput;
use records::input::{bounded_text, positive_integer, strict_object};
use routes::input::{name, optional, text, trimmed_text};
use runs::Settlement;

/// The work a member starts, and the request it is for.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct NewRun {
    pub kind: TaskKind,
    pub request_id: Option<String>,
}

impl NewRun {
    /// Reviews are no work a member starts here.
    pub fn read(body: &Value) -> Result<NewRun> {
        let body = strict_object(body, &["kind", "requestId"])?;
        let startable = |kind: &str| TaskKind::parse(kind).filter(|kind| *kind != TaskKind::Review);
        let request_id = match body.member("requestId") {
            Value::Undefined | Value::Null => None,
            request_id => Some(text(request_id)?),
        };
        Ok(NewRun { kind: name(body.member("kind"), startable)?, request_id })
    }
}

/// An administrator's settlement of a run's end: the revision they reviewed and why.
pub(crate) fn settlement(body: &Value) -> Result<Settlement> {
    settlement_of(strict_object(body, &["revision", "reason"])?)
}

fn settlement_of(body: &Object) -> Result<Settlement> {
    Ok(Settlement {
        revision: positive_integer(body, "revision")?,
        reason: trimmed_text(body.member("reason"), 2000)?,
    })
}

/// An administrator's settlement of a write, as not applied when it names no outcome.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct WriteSettlement {
    pub settlement: Settlement,
    pub outcome: Option<WriteSettlementOutcome>,
}

impl WriteSettlement {
    pub fn read(body: &Value) -> Result<WriteSettlement> {
        // Milo itself settles a write as ended with its improvement batch.
        let settleable = |outcome: &str| {
            WriteSettlementOutcome::parse(outcome)
                .filter(|outcome| *outcome != WriteSettlementOutcome::EndedWithBatch)
        };
        let body = strict_object(body, &["revision", "reason", "outcome"])?;
        Ok(WriteSettlement {
            settlement: settlement_of(body)?,
            outcome: optional(body, "outcome", |outcome| name(outcome, settleable))?,
        })
    }
}

/// A contributor's feedback on a run, pull request, rubric or request.
pub(crate) fn feedback_input(body: &Value) -> Result<FeedbackInput> {
    let body = strict_object(body, &["targetType", "targetId", "body"])?;
    let target = |target: &str| ["run", "pull", "policy", "request"].contains(&target).then(|| target.to_owned());
    Ok(FeedbackInput {
        target_type: name(body.member("targetType"), target)?,
        target_id: text(body.member("targetId"))?,
        body: bounded_text(body.string("body"), 1, 100_000)?.well_formed().into_owned(),
    })
}
