use domain::REPEATED_FAILURE_ROUNDS;
use jsjson::{JsStr, JsString};

/// Why a build that changes behavior without adding a test of it is built again.
pub const MISSING_TEST_REASON: &str = "바뀌는 동작을 검사하는 새 테스트 파일이 없습니다. 기준 커밋에 없던 테스트 파일에 그 동작의 테스트를 추가해야 합니다.";

/// Why a run stops building after the same failure repeated.
pub fn repeated_failure_reason() -> String {
    format!("같은 실패가 {REPEATED_FAILURE_ROUNDS}라운드 연속 반복되어 다시 빌드하지 않습니다.")
}

/// The harness files a baseline reads.
pub const HARNESS_FILES: [&str; 3] = ["AGENTS.md", "DESIGN.md", "docs/adr/.mapping.json"];

/// The files that guide development in a repository.
pub const GUIDANCE_FILES: [&str; 2] = ["AGENTS.md", "docs/development.md"];

/// Whether a baseline candidate may propose the file: `AGENTS.md`, `DESIGN.md`, `docs/development.md`,
/// `.codex/config.toml` or a file under `docs/adr/`. Business code, CI and other settings stay untouched. A path is
/// matched whole, and one with a line break after `docs/adr/` never matches.
pub fn is_harness_path(path: &str) -> bool {
    match path {
        "AGENTS.md" | "DESIGN.md" | "docs/development.md" | ".codex/config.toml" => true,
        _ => {
            path.strip_prefix("docs/adr/").is_some_and(|rest| !rest.contains(['\n', '\r', '\u{2028}', '\u{2029}']))
        }
    }
}

/// The question a clarification carries when the analysis named none.
pub const UNSTATED_QUESTION: &str = "분석이 확인할 질문을 남기지 않았습니다. 요청이 기존 계약의 수정인지 새 결정이 필요한 변경인지, 영향을 받는 업무와 기대하는 결과를 확인해 주세요.";

/// Why a re-analysis of a ticket's reviewed content waits: it did not keep the success conditions the review fixed.
pub const FIXED_SCENARIOS_CHANGED: &str = "티켓 리뷰가 정한 필수 업무 시나리오와 검사 방법을 바꾸지 않고 다시 분석해야 합니다. 바꿔야 하면 티켓 본문을 고치고, 리뷰됨 라벨이 있으면 떼어 다시 리뷰받아 주세요.";

/// The question asked when the request also needs a repository the connected project does not contain. It names the
/// repository by its first 500 UTF-16 code units, which can end in half a surrogate pair.
pub fn other_repository_question(repository: impl AsRef<JsStr>) -> JsString {
    let mut question = JsString::from(
        "요청이 연결한 프로젝트 밖의 저장소도 필요로 합니다. 이 프로젝트에서 처리할 범위와 다른 저장소의 작업을 어떻게 나눌지 확인해 주세요: ",
    );
    question.push_str(js::prefix_utf16(repository, 500));
    question
}

/// How many accepted plan and evaluation executions a run keeps, so a later step never follows one again.
const PHASE_WORK_IDS_MAX: usize = 10;

/// The run's record of the plan and evaluation executions whose result it accepted, once it accepts the one of
/// `work_id` too: that one last, and only the latest ten. None when there is no work id (it is empty), and the record
/// does not change.
pub fn consumed(phase_work_ids: &[String], work_id: &str) -> Option<Vec<String>> {
    if work_id.is_empty() {
        return None;
    }
    let earlier = &phase_work_ids[phase_work_ids.len().saturating_sub(PHASE_WORK_IDS_MAX - 1)..];
    Some(earlier.iter().map(String::as_str).chain([work_id]).map(str::to_owned).collect())
}
