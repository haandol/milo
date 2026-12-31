use cstore::{Cause, EvolutionTargetKind};
use jsjson::{Object, Value};
use sha2::{Digest, Sha256};

/// The members of a request analysis whose strings are free prose: summaries, meanings, responsibilities, conditions,
/// scenario wording and pre-merge method details, uncertainties and the titles and goals of split or discovered work. An
/// analysis a person supplies with a bundle keeps them with the project's secrets redacted; a secret in any other string
/// (an identifier, a path, an evidence digest or quote, a name) refuses the bundle.
pub const ANALYSIS_PROSE: [&str; 18] = [
    "summary",
    "checkCandidates",
    "uncertainties",
    "meaning",
    "responsibility",
    "inputs",
    "outputs",
    "condition",
    "reason",
    "unresolvedReason",
    "criterion",
    "input",
    "expectedOutcome",
    "detail",
    "expected",
    "actual",
    "title",
    "goal",
];

/// The largest integer a JSON number holds exactly.
const SAFE_INTEGER_MAX: f64 = 9_007_199_254_740_991.0;

/// One revision of a record a bundle builds on.
#[derive(Clone, Debug, PartialEq)]
pub struct RecordRef {
    pub kind: EvolutionTargetKind,
    pub id: String,
    pub revision: f64,
}

/// A reference to a record revision: an object of exactly a kind, a non-empty id and a revision that is a positive safe
/// integer, and nothing else.
pub fn parse_ref(value: &Value) -> Option<RecordRef> {
    let object = value.as_object().filter(|object| object.len() == 3)?;
    let kind = object.string("kind")?.to_str()?.parse().ok()?;
    let id = object.string("id").filter(|id| !id.is_empty())?.well_formed().into_owned();
    let revision = object.number("revision")?;
    let is_revision = revision > 0.0 && revision <= SAFE_INTEGER_MAX && revision.fract() == 0.0;
    is_revision.then_some(RecordRef { kind, id, revision })
}

/// Why a finding whose cause is not the execution method stays out of a pattern; a cause without a reason counts.
pub fn exclusion_reason(cause: Cause) -> Option<&'static str> {
    match cause {
        Cause::Incidental => Some("일회성·원인 미확인 지적은 반복 수에 넣지 않습니다."),
        Cause::RequirementUnclear | Cause::KnowledgeGap => {
            Some("업무 의미 원인은 요청 단위 리뷰에서 각 소유자의 확인을 기다립니다.")
        }
        Cause::EvaluationInaccurate => Some("평가 부정확 지적은 관리자의 평가 사례 검토로 보냅니다."),
        Cause::EnvironmentGap | Cause::InstructionIgnored | Cause::WorkflowInefficient => None,
    }
}

/// Why a finding stays out of a new pattern: a pattern review in progress or waiting for its improvement batch grouped
/// it.
pub const HELD_BY_PATTERN: &str = "진행 중이거나 개선 묶음을 기다리는 패턴 리뷰가 이미 묶은 지적입니다.";

/// Why a finding stays out of a new pattern: an improvement batch in progress or activated grouped it.
pub const HELD_BY_BATCH: &str = "진행 중이거나 활성화한 개선 묶음이 이미 묶은 지적입니다.";

/// Why a finding stays out of a new pattern: a pattern review left the proposal for its cause out of the batch for the
/// administrator to confirm, since the rule cannot be checked mechanically.
pub const HELD_FOR_ADMINISTRATOR: &str = "기계적으로 확인할 수 없어 관리자 확인을 기다리는 개선점의 지적입니다.";

/// The digest of what a bundle's request analysis was made from: the SHA-256, in hex, of the JSON of the request's
/// title, body, source and analysis, in that order, each as the stored request states it; a member it lacks is left out.
pub fn request_basis(request: &Object) -> String {
    let basis: Object =
        ["title", "body", "source", "analysis"].map(|key| (key, request.member(key))).into_iter().collect();
    hex::encode(Sha256::digest(basis.to_json()))
}
