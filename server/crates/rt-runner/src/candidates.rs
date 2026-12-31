//! The candidates of change runs, made of what the runner observed.

use cruntime::{
    Candidate, CandidateCheck, Change, ProbeReceiptBaseStatus, RuntimeWorkInput, RuntimeWorkInputRunChange,
};
use domain::{CheckResult, Stage};

/// A change candidate of exactly these values.
pub(crate) fn change(
    changes: Vec<Change>,
    checks: Vec<CandidateCheck>,
    summary: &str,
    scope_changed: bool,
) -> Candidate {
    Candidate {
        changes: Some(changes),
        checks: Some(checks),
        summary: Some(summary.into()),
        scope_changed: Some(scope_changed),
        ..Candidate::new(Stage::Change)
    }
}

/// The candidate a plan or an evaluation phase returns: the change it worked from, as the control service sent it.
pub(crate) fn unchanged(work: &RuntimeWorkInput, summary: &str) -> Candidate {
    change(start_changes(work), recorded_checks(work), summary, false)
}

/// The changes of the run's start point.
pub(crate) fn start_changes(work: &RuntimeWorkInput) -> Vec<Change> {
    let change = |change: &RuntimeWorkInputRunChange| Change {
        content: change.content.clone(),
        encoding: change.encoding,
        executable: Some(change.executable.unwrap_or(false)),
        path: change.path.clone(),
    };
    work.run.changes.iter().map(change).collect()
}

/// The checks the run has recorded.
pub(crate) fn recorded_checks(work: &RuntimeWorkInput) -> Vec<CandidateCheck> {
    let checks = work.run.checks.iter().cloned();
    checks
        .map(|check| CandidateCheck {
            command: check.command,
            duration_ms: check.duration_ms,
            exit_code: check.exit_code,
            name: check.name,
            status: check.status,
            summary: check.summary,
        })
        .collect()
}

/// The checks the runner ran, as a candidate carries them.
pub(crate) fn candidate_checks(results: Vec<CheckResult>) -> Vec<CandidateCheck> {
    results
        .into_iter()
        .map(|result| CandidateCheck {
            command: result.command,
            duration_ms: result.duration_ms,
            exit_code: result.exit_code,
            name: result.name,
            status: result.status,
            summary: result.summary,
        })
        .collect()
}

pub(crate) fn all_passed(checks: &[CheckResult]) -> bool {
    checks.iter().all(|check| check.status == ProbeReceiptBaseStatus::Passed)
}
