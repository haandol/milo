//! The one Milo comment that shows a pull request's review tier.
//!
//! The digest of a comment is compared with the one stored when it was written, so a body is a [`JsString`]: a cut at a
//! length in UTF-16 units can leave half of a surrogate pair.

use std::sync::LazyLock;

use cstore::{
    FixedCategory, PerspectiveResult, PullTierJudgment, ReviewDefect, ReviewPerspective, VerificationStrength,
};
use domain::strength_enforced;
use jsjson::{JsStr, JsString, format_number};
use reviewtier::{PERSPECTIVES, TIER_COMMENT_MARKER, gap_name};

use crate::digest::digest_text;
use crate::reasons::{REVIEW_AGAIN, UNENFORCED};
use crate::text::{SPACES, trim};

/// The required count Milo merges with and the qualified approvals it counted for the judged head.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Approvals {
    pub required: f64,
    /// None while they are not counted.
    pub approved: Option<f64>,
}

const UNTIERED_HEADING: &str = "## Milo 리뷰 등급: 판정 없음";

/// The longest one line of untrusted text shows, in UTF-16 units.
const MAX_LINE: usize = 300;
/// The longest a comment is, in UTF-16 units.
const MAX_BODY: usize = 9_000;

/// The digests of the comment of a pull request Milo has shown no tier on, with and without [`UNENFORCED`] (see
/// [`untiered_comment_body`]): such a comment carries nothing a withdrawal must keep.
pub static UNTIERED: LazyLock<[String; 2]> =
    LazyLock::new(|| [None, Some(UNENFORCED)].map(|notice| digest_text(untiered_comment_body(notice))));

/// The digests of the comments showing no tier whose notice alone can go out of date while the pull request's state
/// stays: the comment with the notice alone, and the withdrawal a stopped review or a new head's review wrote.
pub struct NoticeOnly {
    /// Those that carry [`UNENFORCED`].
    pub with: [String; 2],
    /// Those that carry no notice.
    pub without: [String; 2],
}

pub static NOTICE_ONLY: LazyLock<NoticeOnly> = LazyLock::new(|| {
    let bodies = |notice| [untiered_comment_body(notice), invalidated_comment_body(REVIEW_AGAIN, notice)];
    NoticeOnly { with: bodies(Some(UNENFORCED)).map(digest_text), without: bodies(None).map(digest_text) }
});

/// The lines of a comment.
struct Lines(JsString);

impl Lines {
    fn new() -> Lines {
        Lines(TIER_COMMENT_MARKER.into())
    }

    fn push(&mut self, line: impl AsRef<JsStr>) {
        self.0.push_str("\n");
        self.0.push_str(line);
    }

    fn extend<L: AsRef<JsStr>>(&mut self, lines: impl IntoIterator<Item = L>) {
        for line in lines {
            self.push(line);
        }
    }

    /// Starts a section of the comment under a heading of its own.
    fn section(&mut self, heading: &str) {
        self.extend(["", heading]);
    }

    /// Milo's own notice, on a line of its own; an empty one is none.
    fn notice(&mut self, notice: Option<&str>) {
        if let Some(notice) = notice.filter(|notice| !notice.is_empty()) {
            self.extend(["", notice]);
        }
    }
}

/// The comment that shows a review tier: the reasons per perspective, suspected defects, confirmed pre-existing defects,
/// fixed categories, weakening and the required approvals. It states that a tier is the amount of human review needed,
/// never an approval to merge.
///
/// With `approvals` (apply mode) it also shows the required count Milo merges with, which the repository's protection may
/// raise, and the qualified approvals Milo counted for the judged head, or that they are not counted yet. A notice of
/// Milo's own, such as why the provider does not enforce the approvals, follows them.
pub fn tier_comment_body(
    judgment: &PullTierJudgment,
    approvals: Option<&Approvals>,
    notice: Option<&str>,
) -> JsString {
    let mut lines = Lines::new();
    let required = format_number(approvals.map_or(judgment.required_approvals, |approvals| approvals.required));
    let tier = judgment.tier.as_str();
    lines.push(format!("## Milo 리뷰 등급: {tier} · 필요 사람 승인 {required}명"));
    if let Some(approvals) = approvals {
        lines.push("");
        lines.push(match approvals.approved {
            None => "현재 자격 승인: 아직 세지 않았습니다.".to_owned(),
            Some(approved) => format!("현재 자격 승인: {}/{required}명", format_number(approved)),
        });
    }
    lines.notice(notice);
    lines.extend(["", "리뷰 등급은 병합 전에 필요한 사람 리뷰의 양이며 병합 승인이 아닙니다."]);
    lines.push(judged_line(judgment));
    if judgment.weakening.weakens {
        lines.section("**약화 변경 — 수동 병합 필요.** Milo는 이 PR을 병합하지 않습니다.");
    }
    if judgment.judged != judgment.tier && judgment.floor.as_ref().is_some_and(|floor| floor.tier == judgment.tier)
    {
        lines.section(&format!("사람이 등급을 {tier}로 올렸습니다 (판정 {}).", judgment.judged.as_str()));
    }
    lines.section("### 관점별 근거");
    for perspective in PERSPECTIVES {
        lines.push(perspective_line(judgment, perspective));
        if let (ReviewPerspective::Verification, Some(strength)) = (perspective, &judgment.verification_strength) {
            lines.push(format!("  - {}", strength_line(strength)));
        }
    }
    if !judgment.fixed.is_empty() {
        lines.section("### 고정 상향 범주");
        lines.extend(judgment.fixed.iter().map(|item| fixed_line(item.category, &item.paths)));
    }
    if judgment.weakening.weakens {
        lines.section("### 약화 근거");
        lines.extend(judgment.weakening.reasons.iter().take(10).map(|reason| item(reason)));
    }
    if !judgment.defects.is_empty() {
        lines.section("### 결함 의심");
        lines.extend(judgment.defects.iter().take(20).map(suspected_line));
    }
    let pre_existing = judgment.pre_existing_defects.as_deref().unwrap_or_default();
    if !pre_existing.is_empty() {
        lines.section("### 기존 결함");
        lines.push("이 변경 전부터 기준 커밋에 있던 결함입니다. 등급을 바꾸지 않습니다.");
        lines.extend(pre_existing.iter().take(20).map(defect_line));
    }
    if !judgment.reasons.is_empty() {
        lines.section("### 판정 이유");
        lines.extend(judgment.reasons.iter().take(10).map(|reason| item(reason)));
    }
    truncated(lines.0, MAX_BODY)
}

/// The comment of a pull request Milo has shown no tier on, while its current change has none: it exists so a notice of
/// Milo's own, such as why the provider does not enforce approvals, reaches the pull request before any tier does, and
/// without the notice it says only that no tier applies yet. It names no tier, reason or person.
pub fn untiered_comment_body(notice: Option<&str>) -> JsString {
    let mut lines = Lines::new();
    lines.extend([
        UNTIERED_HEADING,
        "",
        "현재 변경에는 아직 Milo가 정한 리뷰 등급이 없습니다.",
        "등급이 정해질 때까지 Milo는 이 PR을 병합하지 않습니다.",
    ]);
    lines.notice(notice);
    lines.0
}

/// The comment once no tier applies to the current state: an earlier tier is withdrawn, never left to stand for code that
/// was not reviewed.
pub fn invalidated_comment_body(reason: &str, notice: Option<&str>) -> JsString {
    let mut lines = Lines::new();
    lines.extend([UNTIERED_HEADING, ""]);
    lines.push(joined("이전에 표시한 등급은 현재 변경에 적용되지 않습니다. ", [plain(reason)], ""));
    lines.push("등급이 다시 정해질 때까지 Milo는 이 PR을 병합하지 않습니다.");
    lines.notice(notice);
    lines.0
}

fn judged_line(judgment: &PullTierJudgment) -> JsString {
    let mut line = JsString::from("판정 대상 head: `");
    line.push_str(js::prefix_utf16(&judgment.head_sha, 12));
    line.push_str("` · 등급 기준: ");
    match &judgment.rubric {
        None => line.push_str("활성 기준 없음"),
        Some(rubric) => {
            line.push_str(plain(&rubric.id));
            line.push_str(format!("@{}", format_number(rubric.revision)));
        }
    }
    line
}

fn perspective_line(judgment: &PullTierJudgment, perspective: ReviewPerspective) -> JsString {
    let (name, result) = perspective_result(judgment, perspective);
    let reasons: Vec<JsString> =
        result.conditions.iter().chain(&result.reasons).take(4).map(|reason| plain(reason)).collect();
    let line = format!("- {name}: {}", result.tier.as_str());
    if reasons.is_empty() { line.into() } else { joined(&(line + " — "), reasons, " / ") }
}

/// The perspective's name and what the judgment found from it.
fn perspective_result(
    judgment: &PullTierJudgment,
    perspective: ReviewPerspective,
) -> (&'static str, &PerspectiveResult) {
    let results = &judgment.perspectives;
    match perspective {
        ReviewPerspective::Business => ("업무 중요도", &results.business),
        ReviewPerspective::Complexity => ("복잡도", &results.complexity),
        ReviewPerspective::Novelty => ("기존 코드와의 차이", &results.novelty),
        ReviewPerspective::Verification => ("검증 근거", &results.verification),
    }
}

fn fixed_line(category: FixedCategory, paths: &[String]) -> JsString {
    let name = match category {
        FixedCategory::Permissions => "권한·인증·비밀",
        FixedCategory::Instructions => "실행 지침·하네스",
        FixedCategory::Ci => "CI·검사 설정",
        FixedCategory::Policy => "자동화 정책·등급 기준",
        FixedCategory::Contracts => "ADR 계약",
        FixedCategory::Infrastructure => "인프라·배포",
        FixedCategory::Storage => "저장 구조 이전",
    };
    let line = format!("- {name}");
    if paths.is_empty() {
        line.into()
    } else {
        joined(&(line + ": "), paths.iter().take(10).map(|path| plain(path)), ", ")
    }
}

fn suspected_line(defect: &ReviewDefect) -> JsString {
    let mut line = defect_line(defect);
    if defect.pre_existing == Some(true) {
        line.push_str(" — 기존 결함 표시를 기준 커밋에서 확인하지 못했습니다.");
    }
    line
}

fn defect_line(defect: &ReviewDefect) -> JsString {
    let mut line = item(&defect.summary);
    if let Some(path) = defect.path.as_deref().filter(|path| !path.is_empty()) {
        line.push_str(" (");
        line.push_str(plain(path));
        line.push_str(")");
    }
    line
}

fn item(text: &str) -> JsString {
    joined("- ", [plain(text)], "")
}

fn joined(start: &str, parts: impl IntoIterator<Item = JsString>, separator: &str) -> JsString {
    let mut line = JsString::from(start);
    for (index, part) in parts.into_iter().enumerate() {
        if index > 0 {
            line.push_str(separator);
        }
        line.push_str(part);
    }
    line
}

/// How a judgment shows the project's verification strength beside the verification perspective: the kinds its active
/// registered checks declare, and, when a static check or a test is missing, that fact, what is missing and what it does
/// to the tier: once a check declares a kind it keeps the perspective above low; when none declares one, or the strength
/// was fixed before declarations were recorded, it changes no tier.
fn strength_line(strength: &VerificationStrength) -> String {
    let kinds: Vec<&str> = strength.kinds.iter().map(|kind| kind.as_str()).collect();
    let declared = if kinds.is_empty() {
        "선언된 검사 종류 없음".to_owned()
    } else {
        format!("선언된 종류 {}", kinds.join(", "))
    };
    if strength.missing.is_empty() {
        return format!("검증 강도: 정적 검사와 테스트 있음 ({declared})");
    }
    let missing: Vec<&str> = strength.missing.iter().map(|gap| gap_name(*gap)).collect();
    let missing = missing.join("와 ");
    let effect = if strength_enforced(Some(strength)) {
        "검사 종류를 선언한 프로젝트라 검증 근거 관점이 low가 아닙니다."
    } else if strength.declared.is_some() {
        "종류를 선언한 검사가 없어 이 표시는 등급을 바꾸지 않습니다."
    } else {
        "이 표시는 등급을 바꾸지 않습니다."
    };
    format!("검증 강도 부족: 등록 검사에 {missing}가 없습니다 ({declared}). {effect}")
}

/// Untrusted review output and repository text as plain text on one line: it cannot open HTML, cannot mention or notify
/// anyone, and cannot fake the Milo marker or headings.
fn plain(value: &str) -> JsString {
    let mut line = String::with_capacity(value.len());
    for character in SPACES.replace_all(value, " ").chars() {
        match character {
            '<' => line.push('‹'),
            '>' => line.push('›'),
            '@' => line.push_str("@\u{200b}"),
            '`' | '*' | '_' | '#' | '[' | ']' | '|' => line.extend(['\\', character]),
            _ => line.push(character),
        }
    }
    truncated(trim(&line).into(), MAX_LINE)
}

/// Text longer than the limit, in UTF-16 units, cut to it with an ellipsis as its last character.
fn truncated(text: JsString, limit: usize) -> JsString {
    if text.length() <= limit {
        return text;
    }
    let mut cut = js::prefix_utf16(&text, limit - 1);
    cut.push_str("…");
    cut
}

#[cfg(test)]
#[path = "tier_comment_tests.rs"]
mod tests;
