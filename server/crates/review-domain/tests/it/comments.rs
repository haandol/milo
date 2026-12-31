//! The one Milo comment that shows a pull request's review tier.

use std::sync::LazyLock;

use cstore::{CheckKind, PullTierJudgment, VerificationGap, VerificationStrength};
use jsjson::Value;
use review_domain::*;

use crate::support::{cases, read};

static RECORDED: LazyLock<Value> =
    LazyLock::new(|| jsjson::parse(include_str!("../../testdata/rules.json")).unwrap());

fn notice(case: &Value) -> Option<String> {
    read(case.member("notice"))
}

#[test]
fn every_judgment_is_shown_byte_for_byte_as_recorded() {
    for case in cases(&RECORDED, "comments") {
        let approvals = case.member("approvals");
        let approvals = approvals.truthy().then(|| Approvals {
            required: read(approvals.member("required")),
            approved: read(approvals.member("approved")),
        });
        let judgment: PullTierJudgment = read(case.member("judgment"));
        let body = tier_comment_body(&judgment, approvals.as_ref(), notice(case).as_deref());
        assert_eq!(&*body, case.member("body").as_js().unwrap(), "{:?}", case.member("name"));
    }
}

#[test]
fn a_pull_request_without_a_tier_is_shown_byte_for_byte_as_recorded() {
    for case in cases(&RECORDED, "untiered") {
        assert_eq!(&*untiered_comment_body(notice(case).as_deref()), case.member("body").as_js().unwrap());
    }
    for case in cases(&RECORDED, "invalidated") {
        let reason: String = read(case.member("reason"));
        let body = invalidated_comment_body(&reason, notice(case).as_deref());
        assert_eq!(&*body, case.member("body").as_js().unwrap(), "{reason}");
    }
}

#[test]
fn the_digests_of_the_comments_without_a_tier_are_the_recorded_ones() {
    let recorded = |value: &Value| read::<Vec<String>>(value);
    assert_eq!(UNTIERED.to_vec(), recorded(RECORDED.member("untieredDigests")));
    let notice_only = RECORDED.member("noticeOnly");
    assert_eq!(NOTICE_ONLY.with.to_vec(), recorded(notice_only.member("with")));
    assert_eq!(NOTICE_ONLY.without.to_vec(), recorded(notice_only.member("without")));
}

/// The first recorded judgment, with this verification strength.
fn shown(strength: Option<VerificationStrength>) -> String {
    let judgment: PullTierJudgment = read(cases(&RECORDED, "comments")[0].member("judgment"));
    let judgment = PullTierJudgment { verification_strength: strength, ..judgment };
    tier_comment_body(&judgment, None, None).into_lossy()
}

fn strength(kinds: &[CheckKind], missing: &[VerificationGap], declared: Option<bool>) -> VerificationStrength {
    VerificationStrength { kinds: kinds.to_vec(), missing: missing.to_vec(), declared }
}

#[test]
fn the_verification_strength_is_shown_under_its_perspective_and_changes_nothing_else() {
    let gaps = [VerificationGap::Static, VerificationGap::Test];
    let weak = shown(Some(strength(&[CheckKind::Other], &gaps, None)));
    let mut lines: Vec<&str> = weak.split('\n').collect();
    let line = "  - 검증 강도 부족: 등록 검사에 정적 검사(type 또는 lint)와 테스트(test)가 없습니다 (선언된 종류 other). 이 표시는 등급을 바꾸지 않습니다.";
    let at = lines.iter().position(|shown| *shown == line).unwrap_or_else(|| panic!("no strength in {weak}"));
    assert!(lines[at - 1].starts_with("- 검증 근거: "), "{weak}");
    lines.remove(at);
    assert_eq!(lines.join("\n"), shown(None));
}

#[test]
fn the_verification_strength_says_what_a_gap_does_to_the_tier() {
    use CheckKind::{Lint, Other, Test};
    let cases = [
        (
            strength(&[Other], &[VerificationGap::Static, VerificationGap::Test], Some(false)),
            "  - 검증 강도 부족: 등록 검사에 정적 검사(type 또는 lint)와 테스트(test)가 없습니다 (선언된 종류 other). 종류를 선언한 검사가 없어 이 표시는 등급을 바꾸지 않습니다.\n",
        ),
        (
            strength(&[Lint], &[VerificationGap::Test], Some(true)),
            "  - 검증 강도 부족: 등록 검사에 테스트(test)가 없습니다 (선언된 종류 lint). 검사 종류를 선언한 프로젝트라 검증 근거 관점이 low가 아닙니다.\n",
        ),
        (strength(&[Lint, Test], &[], None), "  - 검증 강도: 정적 검사와 테스트 있음 (선언된 종류 lint, test)"),
        (
            strength(&[Test], &[VerificationGap::Static], None),
            "등록 검사에 정적 검사(type 또는 lint)가 없습니다 (선언된 종류 test)",
        ),
    ];
    for (strength, line) in cases {
        let body = shown(Some(strength));
        assert!(body.contains(line), "no {line:?} in {body}");
    }
}
