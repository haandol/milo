use cruntime::ProbeReceiptBaseStatus;
use cstore::{
    BenchmarkArmResultStatus, CiCheckStatus, OperationKind, PullTierLabel, RemotePull, RunKind, RunStatus,
    ScenarioVerificationKind,
};

/// A check a profile registers: its name and the command that runs it.
pub type DevelopmentCheck = cruntime::Check;

/// The observed result of running one registered check.
pub type CheckResult = cruntime::RuntimeWorkflowObservationCheck;

/// What identifies a registered check and the results of running it: its name and its command.
pub type CheckIdentity<'a> = (&'a str, &'a [String]);

/// The identity of the check of this name and command.
pub fn check_identity<'a>(name: &'a str, command: &'a [String]) -> CheckIdentity<'a> {
    (name, command)
}

/// Whether every registered occurrence has a successful result: one passed result with exit code 0 per registered
/// check, matched by identity, so duplicate names cannot hide a failed run. No registered check never passes.
pub fn development_checks_passed(registered: &[DevelopmentCheck], results: &[CheckResult]) -> bool {
    every_occurrence_passed(
        registered.iter().map(|check| check_identity(&check.name, &check.command)).collect(),
        results.iter().map(|result| {
            let passed = result.status == ProbeReceiptBaseStatus::Passed && result.exit_code == Some(0);
            passed.then(|| check_identity(&result.name, &result.command))
        }),
    )
}

/// [`development_checks_passed`] over a run's registered checks and the results it recorded, as the canonical store
/// keeps them.
pub fn recorded_checks_passed(registered: &[cstore::DevelopmentCheck], results: &[cstore::CheckResult]) -> bool {
    every_occurrence_passed(
        registered.iter().map(|check| check_identity(&check.name, &check.command)).collect(),
        results.iter().map(|result| {
            let passed = result.status == BenchmarkArmResultStatus::Passed && result.exit_code == Some(0.0);
            passed.then(|| check_identity(&result.name, &result.command))
        }),
    )
}

/// Whether the results, None for one that did not pass, are the registered occurrences, in any order.
fn every_occurrence_passed<'a>(
    mut registered: Vec<CheckIdentity<'a>>,
    results: impl Iterator<Item = Option<CheckIdentity<'a>>>,
) -> bool {
    let Some(mut passed) = results.collect::<Option<Vec<_>>>() else { return false };
    registered.sort_unstable();
    passed.sort_unstable();
    !registered.is_empty() && registered == passed
}

/// Whether a change's results hold the checks its kind of delivery needs before it is evaluated and published: every
/// registered check passing, or, for a bootstrap change whose profile registers no check, no result reported at all.
pub fn change_checks_held(registered: &[DevelopmentCheck], results: &[CheckResult]) -> bool {
    if registered.is_empty() { results.is_empty() } else { development_checks_passed(registered, results) }
}

/// Whether every required external check passed for exactly the pull request's head and target: a passed, trusted and
/// enforced result attesting the same head and base commits. An empty requirement list never passes.
pub fn external_checks_passed(required: &[String], pull: &RemotePull) -> bool {
    !required.is_empty()
        && required.iter().all(|name| {
            pull.checks.iter().any(|check| {
                check.name == *name
                    && check.status == CiCheckStatus::Passed
                    && check.trusted
                    && check.enforced
                    && check.head_sha == pull.head_sha
                    && check.base_sha.as_ref() == Some(&pull.base_sha)
            })
        })
}

/// The statuses of work in flight: queued, running or awaiting an external result.
pub const IN_FLIGHT_STATUSES: [RunStatus; 3] = [RunStatus::Queued, RunStatus::Running, RunStatus::AwaitingExternal];

/// The statuses a run ends in: completed, failed or cancelled. A write that records one of them on a run without it
/// ends that run, and its end counts once, by that write.
pub const ENDED_STATUSES: [RunStatus; 3] = [RunStatus::Completed, RunStatus::Failed, RunStatus::Cancelled];

/// Whether a run of the status has ended (see [`ENDED_STATUSES`]).
pub fn run_ended(status: RunStatus) -> bool {
    ENDED_STATUSES.contains(&status)
}

/// The admitted writes that carry a commit and hold the writes of their logical change while their outcome is unclear;
/// an administrator may settle them once reads cannot.
pub const SETTLEABLE_WRITES: [OperationKind; 3] =
    [OperationKind::Publish, OperationKind::Integrate, OperationKind::CiRepair];

/// Whether a run is a change of a project whose frozen profile registers no development check. Such a change is planned,
/// built and evaluated as usual, but its scenarios are judged by execution evidence alone and its result is published
/// only as a draft that people review and merge. It never earns ordinary delivery, a review tier or a Milo merge. Checks
/// it brings in count only once a baseline and profile activation register them, so until then the next change is one
/// too.
pub fn bootstrap_change(kind: RunKind, checks: &[cstore::DevelopmentCheck]) -> bool {
    kind == RunKind::Change && checks.is_empty()
}

/// How many consecutive rounds with the same failure stop a run from building again.
pub const REPEATED_FAILURE_ROUNDS: usize = 3;

/// A ticket state or label name as Milo compares it: trimmed and lowercase, as JavaScript's
/// `value.trim().toLowerCase()` reads it.
pub fn normalize_name(value: &str) -> String {
    js::to_lower_case(value.trim_matches(|character| jsjson::is_space(u32::from(character))))
}

/// A review tier's place in the order of the human review it needs, which is also the number of approvals it requires:
/// low 0, medium 1 and high 2.
pub const fn tier_rank(tier: PullTierLabel) -> u32 {
    match tier {
        PullTierLabel::Low => 0,
        PullTierLabel::Medium => 1,
        PullTierLabel::High => 2,
    }
}

/// Whether tier `a` needs more review than tier `b`.
pub const fn tier_above(a: PullTierLabel, b: PullTierLabel) -> bool {
    tier_rank(a) > tier_rank(b)
}

/// How people read a scenario's check method before the merge.
pub const fn scenario_verification_label(kind: ScenarioVerificationKind) -> &'static str {
    match kind {
        ScenarioVerificationKind::RegisteredCheck => "등록 검사",
        ScenarioVerificationKind::NewTest => "새 테스트",
        ScenarioVerificationKind::RequiredCi => "필수 외부 CI",
        ScenarioVerificationKind::NotCheckable => "병합 전 검사 불가",
    }
}
