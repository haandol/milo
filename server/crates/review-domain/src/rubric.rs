//! When a tier rubric may be validated and activated.

use base::Result;
use domain::{Code, ensure};
use jsjson::{Object, Value};

use crate::digest::{digest, or_null};

/// How long one rubric validation may take, in milliseconds.
pub const VALIDATION_DEADLINE_MS: i64 = 30 * 60 * 1000;

/// What validations of a project's revisions judged under: the cases, which every later validation includes, and the
/// rubric contents (see [`rubric_content`]) of the revisions that recorded them, which never activate.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UnderTierRecord {
    pub cases: Vec<String>,
    pub contents: Vec<String>,
}

/// The digest of a rubric's content whatever the order of its keys and lists: revisions of equal content judge every pull
/// request to the same tier (list order only picks which satisfied fast lane is named). No rubric has the content of null.
pub fn rubric_content(rubric: &Value) -> String {
    digest(&unordered(or_null(rubric)))
}

/// The value with every object's keys, and every list's items by their JSON, in UTF-16 order.
fn unordered(value: &Value) -> Value {
    match value {
        Value::Array(items) => {
            let mut items: Vec<_> = items.iter().map(unordered).map(|item| (item.to_json(), item)).collect();
            items.sort_by(|(a, _), (b, _)| js::compare_utf16(a, b));
            items.into_iter().map(|(_, item)| item).collect()
        }
        Value::Object(object) => {
            let mut members: Vec<_> = object.iter().collect();
            members.sort_by(|(a, _), (b, _)| js::compare_utf16(a, b));
            members.into_iter().map(|(key, member)| (key, unordered(member))).collect::<Object>().into()
        }
        other => other.clone(),
    }
}

/// Refuses validating a policy revision that recorded an under-tier, or whose content equals one that did (only a changed
/// revision is validated), with `Conflict`; and a validation without every case that recorded an under-tier in the project
/// or without every case of an earlier validation that left unknown outcomes, with `InvalidInput`.
pub fn revalidation(policy: &Object, example_ids: &[String], record: &UnderTierRecord) -> Result<()> {
    let is_barred =
        policy.truthy("underTier") || record.contents.contains(&rubric_content(policy.member("rubric")));
    ensure(!is_barred, Code::Conflict)?;
    let is_included = |case: &Value| example_ids.iter().any(|id| case.as_js().is_some_and(|case| case == id));
    let includes_unknown = policy.array("unknownCases").unwrap_or_default().iter().all(is_included);
    ensure(includes_unknown && record.cases.iter().all(|case| example_ids.contains(case)), Code::InvalidInput)
}

/// Why a rubric revision cannot be activated yet, given the project's under-tier record; none when it can. A management
/// screen shows exactly these reasons.
pub fn activation_problems(policy: &Object, record: &UnderTierRecord) -> Vec<String> {
    let rubric = or_null(policy.member("rubric"));
    let mut problems = Vec::new();
    let mut require = |met: bool, problem: &str| {
        if !met {
            problems.push(problem.to_owned());
        }
    };
    if policy.truthy("underTier") {
        require(false, "과소 등급이 기록된 개정은 활성화하지 않습니다. 새 개정으로 다시 검증하세요.");
    } else {
        require(
            !record.contents.contains(&rubric_content(rubric)),
            "과소 등급이 기록된 개정과 내용이 같은 기준은 활성화하지 않습니다. 기준을 바꾼 새 개정으로 검증하세요.",
        );
    }
    let validation = policy.array("validation").unwrap_or_default();
    let is_text = |value: &Value, text: &str| value.as_js().is_some_and(|value| value == text);
    let is_validated = |case: &String| validation.iter().any(|row| is_text(row.member("exampleId"), case));
    require(record.cases.iter().all(is_validated), "과소 등급이 기록된 사례를 모두 포함한 검증이 아닙니다.");
    require(reviewtier::parse_tier_rubric(rubric).is_ok(), "등급 기준이 없거나 필수 항목이 빠졌습니다.");
    require(is_text(policy.member("validatedRulesDigest"), &digest(rubric)), "현재 기준으로 검증하지 않았습니다.");
    require(policy.truthy("validatedReview"), "검증에 쓴 리뷰 작업 개정이 없습니다.");

    let rows: Vec<&Object> = validation
        .iter()
        .filter_map(Value::as_object)
        .filter(|row| row.has("outcome") && row.has("judged"))
        .collect();
    require(rows.len() == validation.len() && !rows.is_empty(), "등급 검증 결과가 없습니다.");
    let any_row = |key: &str, text: &str| rows.iter().any(|row| is_text(row.member(key), text));
    // Without a fast lane nothing is judged low, so no low case is needed.
    let has_lanes = rubric.member("fastLanes").as_array().is_some_and(|lanes| !lanes.is_empty());
    let judgeable = if has_lanes { &["low", "medium", "high"][..] } else { &["medium", "high"] };
    for tier in judgeable {
        require(any_row("expected", tier), &format!("{tier}로 확인한 검증 사례가 없습니다."));
    }
    // A fast lane is what merges without a person, so its low path must have judged a confirmed low case low.
    let is_judged_low =
        |row: &&Object| is_text(row.member("expected"), "low") && is_text(row.member("judged"), "low");
    require(
        !has_lanes || rows.iter().any(is_judged_low),
        "low로 확인한 검증 사례 중 low로 판정한 사례가 없습니다.",
    );
    require(!any_row("outcome", "under"), "과소 등급 사례가 있습니다.");
    require(!any_row("outcome", "unknown"), "미확인 사례가 있습니다.");
    problems
}
