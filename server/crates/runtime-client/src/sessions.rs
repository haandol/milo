//! Which runtime session a task runs in.

use cruntime::{Kind, RuntimeInput, RuntimeReviewEvidenceSessionProfileStage as RunKind, RuntimeWorkInputPhase};
use cstore::RuntimeExecutionProcess;
use sha2::{Digest, Sha256};

const CHANGE_SESSION_PREFIX: &str = "milo-change-";

/// The runtime session of one task. A request's modifying rounds (its builds, and its pull request's conflict
/// resolution and CI repair rounds) share one session, so the session storage keeps their workspace between rounds.
/// Every other task, reviews, check re-runs and a change run's plan and evaluation phases included, gets its own, so
/// neither a plan nor an evaluation reaches the request's workspace. The name derives only from the project and request
/// identifiers.
///
/// Each attempt stops its session when it ends, which flushes the session storage. If that stop was lost and the
/// previous compute still holds its finished task, the runtime rejects the new start as a conflict before it runs; that
/// is a confirmed rejection, so the round retries as an infrastructure failure after this attempt's own stop, on a
/// fresh compute.
pub fn session_for(input: &RuntimeInput, work_id: &str) -> String {
    let modifying = match (&input.kind, &input.work) {
        (Kind::Perform, Some(work)) if work.run.kind == RunKind::Change => {
            matches!(work.phase, None | Some(RuntimeWorkInputPhase::Build)).then_some(&work.run)
        }
        _ => None,
    };
    match modifying {
        Some(run) => change_session(&run.project_id, run.request_id.as_ref().unwrap_or(&run.id)),
        None => format!("milo-work-{work_id}"),
    }
}

/// The session a request's modifying rounds share, or a run's without a request; `owner` is the request or the run.
pub fn change_session(project_id: &str, owner: &str) -> String {
    let digest = hex::encode(Sha256::digest(format!("{project_id}\0{owner}")));
    let name: String = digest.chars().take(48).collect();
    format!("{CHANGE_SESSION_PREFIX}{name}")
}

/// Whether a request's modifying rounds share the session.
pub(crate) fn is_shared(session: &str) -> bool {
    session.starts_with(CHANGE_SESSION_PREFIX)
}

/// The use of the session that a stop after `id` (an execution, a removal or a probe) ends: `id` itself in the session a
/// request's modifying rounds share, and none in a session only `id` ever used.
pub(crate) fn stopped_use<'a>(session: &str, id: &'a str) -> Option<&'a str> {
    is_shared(session).then_some(id)
}

/// The model process a stall of this work names: a change run's plan plans, its evaluation evaluates and its build
/// modifies; other work names none.
pub fn process_of(input: &RuntimeInput) -> Option<RuntimeExecutionProcess> {
    let work =
        input.work.as_ref().filter(|work| input.kind == Kind::Perform && work.run.kind == RunKind::Change)?;
    Some(match work.phase {
        Some(RuntimeWorkInputPhase::Plan) => RuntimeExecutionProcess::Planning,
        Some(RuntimeWorkInputPhase::Evaluate) => RuntimeExecutionProcess::Evaluating,
        Some(RuntimeWorkInputPhase::Build) | None => RuntimeExecutionProcess::Modifying,
    })
}
