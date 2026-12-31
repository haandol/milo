use cstore::{Pull, RemotePullState, WorkRequest, WorkRequestCanary, WorkRequestCanaryOutcome};
use domain::external_checks_passed;

/// How long after its request was made a factory canary has to pass: a request's default 240 active minutes, plus two
/// hours for the waits active time leaves out (the concurrency queue, external CI and infrastructure retries at most
/// five minutes apart). It is shorter than a day, so each day's canary is judged before the next one starts.
pub const CANARY_BOUND_MS: i64 = 6 * 60 * 60 * 1000;

/// How long into a UTC day the day's canary may still be missing before that counts as a failure to start.
const START_GRACE_MS: i64 = 15 * 60 * 1000;

const DAY_MS: i64 = 24 * 60 * 60 * 1000;

/// The UTC day (`YYYY-MM-DD`) of an instant.
pub fn canary_day(at: i64) -> String {
    let date = js::civil(at);
    format!("{:04}-{:02}-{:02}", date.year, date.month, date.day)
}

/// Starts the title of every canary request, and so of its pull request.
pub const CANARY_TITLE_PREFIX: &str = "팩토리 카나리 · ";

/// The text of a canary's request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CanaryRequest {
    pub title: String,
    pub body: String,
}

/// The fixed canary request of a day: the same title and body in every installation and repository, only the day
/// changes. It asks for a one-line file and the test that checks it, a small bug fix the project's normal path turns
/// into a pull request.
pub fn canary_request(day: &str) -> CanaryRequest {
    let file = format!("milo-canary/{day}.txt");
    let line = format!("milo canary {day}");
    let body = format!(
        "\
이 요청은 Milo 팩토리 카나리입니다. 운영자가 팩토리가 요청을 등록 검사를 통과한 PR로 바꾸는지 매일 확인하려고 Milo가 만듭니다. PR은 확인 뒤 병합하지 않고 닫습니다.

비즈니스 의도: 팩토리가 작은 버그 수정을 요청부터 검사를 통과한 PR까지 처리하는지 매일 확인한다.

목표(버그): 저장소 루트의 `{file}` 파일이 없어 오늘의 카나리 기록을 읽지 못한다. 이 파일이 정확히 한 줄 `{line}`을 담게 고친다.

성공 조건: 저장소가 이미 쓰는 테스트 방식으로 그 파일이 있고 내용이 그 한 줄인지 확인하는 테스트를 더하고, 등록 검사가 모두 통과한다.

범위: 그 파일과 그 테스트만 더한다. 다른 파일, 의존성, CI·검사 설정은 바꾸지 않는다."
    );
    CanaryRequest { title: format!("{CANARY_TITLE_PREFIX}{day}"), body }
}

/// Whether a pull request of the canary's request passes it: open, not a draft, every registered check passed on its
/// current head, and, when the project requires external CI, that CI passed for exactly the head and target. Review
/// tiers, approvals and merging are no part of it.
pub fn canary_passed(pull: &Pull, required_ci: &[String]) -> bool {
    let remote = &pull.remote;
    remote.state == RemotePullState::Open
        && !remote.draft
        && pull.development_passed
        && pull.tested_head_sha.as_ref() == Some(&remote.head_sha)
        && (required_ci.is_empty() || external_checks_passed(required_ci, remote))
}

/// Whether the canary fails at `now`, judged from the canary project's requests: the latest canary with an outcome
/// failed, where a running one whose deadline came counts as failed even before its judgment is recorded, or the day's
/// canary is still missing 15 minutes into the day.
pub fn canary_failing<'a>(requests: impl IntoIterator<Item = &'a WorkRequest>, now: i64) -> bool {
    let outcome = |canary: &WorkRequestCanary| match canary.outcome {
        WorkRequestCanaryOutcome::Running if now as f64 >= canary.deadline => WorkRequestCanaryOutcome::Failed,
        outcome => outcome,
    };
    let canaries: Vec<&WorkRequestCanary> =
        requests.into_iter().filter_map(|request| request.canary.as_ref()).collect();
    let today = canary_day(now);
    let is_missing = now.rem_euclid(DAY_MS) >= START_GRACE_MS && !canaries.iter().any(|canary| canary.day == today);
    let latest = canaries
        .into_iter()
        .filter(|canary| outcome(canary) != WorkRequestCanaryOutcome::Running)
        .reduce(|latest, canary| if canary.day > latest.day { canary } else { latest });
    is_missing || latest.is_some_and(|canary| outcome(canary) == WorkRequestCanaryOutcome::Failed)
}
