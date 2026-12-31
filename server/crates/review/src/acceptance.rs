//! What a review run's answer becomes.

use base::Result;
use cruntime::Limits;
use cstore::{Cause, Review, ReviewStatus};
use ctx::Ctx;
use domain::{Code, DevelopmentCheck, MalformedProfile, Stage, WorkflowProfile, ensure, validate_workflow};
use jsjson::{JsString, Object, Value, obj};
use platform::Context;
use records::{object, put};
use rules::cause::ProposalTarget;
use serde::Deserialize;
use store::Kind;

use crate::evidence::review_evidence_digest;
use crate::known_findings::known_findings;
use crate::proposals::{Causes, Judge, Judgement, cause};
use crate::values::{ValueSet, ids, is_text, items, value_key};

const ONTOLOGY_OFF_PREFIX: &str = "온톨로지 꺼짐";
const ONTOLOGY_OFF_REASON: &str = "온톨로지 꺼짐: ADR·코드·문서와 실행 근거만 검토했습니다.";
const UNCONFIRMED_PREFIX: &str = "필수 실행 근거가 미완료여서 변경 불필요로 확정할 수 없습니다. ";
const INCIDENTAL_REASON: &str = "리뷰가 원인 유형을 정하지 못해 일회성·원인 미확인으로 둡니다.";
const MISSING_CAUSE_REASON: &str = "리뷰가 이 원인 유형의 이유를 남기지 않았습니다.";
const PATTERN_DEFERRED: &str = " 실행 방식의 변경은 여러 요청에서 반복된 원인을 묶은 패턴 리뷰에서 다룹니다.";
const PARTIAL_UNCERTAINTY: &str = "중단된 리뷰의 부분 근거입니다.";
const RULE_UNCERTAINTY: &str = "업무 규칙의 리뷰 근거가 없습니다: ";
const HANDOFF_UNCERTAINTY: &str = "업무 인계의 리뷰 근거가 없습니다: ";
const NO_MEANING_DIFFERENCE: &str = "검토 가능한 의미 차이가 없습니다: ";

/// What the summary says of the proposals that did not become plain candidates, in the order it says it.
const SET_ASIDE: [(Judgement, &str); 4] = [
    (Judgement::Excluded, " 실패 원인 유형과 맞지 않아 변경 후보에서 제외했습니다: "),
    (
        Judgement::Unchecked,
        " 지침 미준수 원인의 프로파일 후보가 등록 검사를 제안하지도, 기계적 검사를 택하지 않은 이유를 남기지도 않아 변경 후보에서 제외했습니다: ",
    ),
    (
        Judgement::UncheckedRequired,
        " 지침 문장으로 고친 뒤 다시 나온 원인의 프로파일 후보가 검사를 제안하지도, 기계적 검사를 택하지 않은 이유를 남기지도 않아 변경 후보에서 제외했습니다: ",
    ),
    (
        Judgement::Awaiting,
        " 지침 문장으로 고친 뒤 다시 나온 원인을 기계적으로 확인할 수 없다는 후보는 개선 묶음에 넣지 않고 관리자 확인 대기로 보냅니다: ",
    ),
];

/// Records the assessment a review run's worker returned for the frozen review the run performs, and answers the review's
/// id. The write belongs to the caller's transaction.
///
/// Only cited observations of this frozen review are accepted: every finding and proposal cites only the evidence,
/// contexts, rules, handoffs and scenarios the evidence holds (`invalid_input`), the review must still be the one the run
/// froze with the same evidence (`conflict`), and an assessment that holds a project credential is refused
/// (`invalid_input`). A worker can propose meaning, never activate it:
///
/// - Violated business verifications and incomplete scenario checks the evidence observed replace the model's own findings
///   of the same id, and a rule or handoff no finding covers is an uncertainty.
/// - A review without the ontology proposes no ontology change (`not_ready`), and an impact it called unnecessary on
///   incomplete evidence, or in a partial review, is unknown.
/// - Every finding gets one failure cause and its reason, incidental when the review named none.
/// - A change candidate is kept only for the target its findings' causes allow. A pattern review changes only the profile,
///   each proposal for one of the causes it groups. One request's review changes the profile only for a workflow step that
///   a kept meaning change of the same findings requires and names. A profile candidate for an ignored instruction
///   proposes a registered check, or says why the rule is left unchecked.
/// - A review with uncertainties beyond the ontology being off, or a partial one, is incomplete.
pub async fn accept_review(
    ctx: &Ctx,
    context: &Context,
    run: &Object,
    answer: &Object,
    is_partial: bool,
) -> Result<String> {
    let store = &*context.store;
    let evidence = run.object("reviewSnapshot").filter(|_| run.truthy("reviewId")).ok_or(Code::NotReady)?;
    let review = object(&store.require(ctx, Kind::Reviews, &run.text("reviewId")).await?)?;
    let is_same = |member: &str, of_run: &str| js::strict_equal(review.member(member), run.member(of_run));
    let is_frozen = is_same("projectId", "projectId")
        && is_same("runId", "id")
        && is_text(review.member("evidenceDigest"), &review_evidence_digest(evidence));
    ensure(is_frozen, Code::Conflict)?;
    let text = answer.to_json();
    ensure(store.redact(ctx, &run.text("projectId"), &text).await? == text, Code::InvalidInput)?;

    let evidenced = Evidenced::of(evidence);
    evidenced.ensure_cited(answer)?;
    let has_ontology = evidence.truthy("ontologyEnabled");
    let changes_ontology = |proposal: &Value| is_text(proposal.member("target"), ProposalTarget::Ontology.as_str());
    let proposes_ontology = items(answer.member("proposals")).iter().any(changes_ontology);
    ensure(has_ontology || !proposes_ontology, Code::NotReady)?;

    let mut assessment = answer.clone();
    let findings = merged_findings(known_findings(evidence), items(answer.member("findings")));
    let mut uncertainties = items(answer.member("uncertainties")).to_vec();
    uncertainties.extend(evidenced.uncovered(&findings));
    assessment.set("findings", with_causes(findings));
    let causes = causes_by_finding(items(assessment.member("findings")));

    let missing = items(evidence.member("missing"));
    let impacts = assessment.object_mut("impacts").ok_or(Code::InternalError)?;
    if !has_ontology {
        impacts.set("ontology", obj! { "status" => "unknown", "reason" => ONTOLOGY_OFF_REASON });
    }
    if is_partial || missing.iter().any(leaves_open) {
        doubt_unnecessary_impacts(impacts);
    }

    let proposals = items(answer.member("proposals"));
    let judge = Judge::new(evidence, &causes, proposals);
    let judged: Vec<(&Value, Judgement)> =
        proposals.iter().map(|proposal| (proposal, judge.judge(proposal))).collect();
    let kept: Vec<&Value> =
        judged.iter().filter(|(_, judgement)| judgement.is_kept()).map(|(proposal, _)| *proposal).collect();
    let is_deferred = |(proposal, judgement): &(&Value, Judgement)| {
        *judgement == Judgement::Excluded && is_text(proposal.member("target"), ProposalTarget::Profile.as_str())
    };
    let defers_profile = !judge.is_of_pattern() && judged.iter().any(is_deferred);
    uncertainties.extend(settle_needed_impacts(impacts, &kept, defers_profile));
    assessment.set("proposals", kept.into_iter().collect::<Value>());
    if let Some(note) = set_aside_note(&judged) {
        let summary = joined(&[&js::string(assessment.member("summary")), &note.into()]);
        assessment.set("summary", summary);
    }

    let mut open: ValueSet = uncertainties.iter().chain(missing).collect();
    if is_partial {
        open.insert(&PARTIAL_UNCERTAINTY.into());
    }
    let status =
        if is_partial || open.iter().any(leaves_open) { ReviewStatus::Incomplete } else { ReviewStatus::Completed };
    let reason = reason_of(&open);
    assessment.set("uncertainties", open.into_list());
    let revision = review.number("revision").unwrap_or_default();
    let accepted = review
        .with("assessment", assessment)
        .with("status", status.as_str())
        .with("reason", reason)
        .with("updatedAt", context.now());
    Ok(put::<Review>(ctx, store, accepted, revision).await?.value.id)
}

/// What the evidence holds that an answer may cite.
struct Evidenced<'a> {
    sessions: &'a [Value],
    contexts: ValueSet,
    rules: ValueSet,
    handoffs: ValueSet,
    scenarios: ValueSet,
    observations: ValueSet,
}

impl<'a> Evidenced<'a> {
    fn of(evidence: &'a Object) -> Evidenced<'a> {
        let sessions = items(evidence.member("sessions"));
        let in_scopes = |list: &str| {
            let of_session =
                |session: &'a Value| items(session.member("analysis").member("workScope").member(list));
            sessions.iter().flat_map(|session| ids(of_session(session))).collect()
        };
        Evidenced {
            sessions,
            contexts: in_scopes("contexts"),
            rules: in_scopes("rules"),
            handoffs: in_scopes("handoffs"),
            scenarios: ids(items(evidence.member("scenarios"))).collect(),
            observations: ids(items(evidence.member("observations"))).collect(),
        }
    }

    /// Refuses an answer that cites anything the evidence does not hold, names two findings or proposals alike, or
    /// proposes a change without a way to verify it.
    fn ensure_cited(&self, answer: &Object) -> Result<()> {
        let findings = items(answer.member("findings"));
        let proposals = items(answer.member("proposals"));
        let finding_ids: ValueSet = ids(findings).collect();
        let proposal_ids: ValueSet = ids(proposals).collect();
        let are_distinct = finding_ids.len() == findings.len() && proposal_ids.len() == proposals.len();
        ensure(are_distinct, Code::InvalidInput)?;
        let is_cited = |finding: &Value| {
            self.observations.has_all(finding.member("evidenceIds"))
                && self.holds_business_elements(finding)
                && self.handoffs.has_all(finding.member("handoffIds"))
        };
        ensure(findings.iter().all(is_cited), Code::InvalidInput)?;
        for proposal in proposals {
            let is_verifiable = !items(proposal.member("scenarioIds")).is_empty()
                || !items(proposal.member("verification")).is_empty();
            let is_cited =
                finding_ids.has_all(proposal.member("findingIds")) && self.holds_business_elements(proposal);
            ensure(is_verifiable && is_cited, Code::InvalidInput)?;
            self.ensure_workflow(proposal)?;
        }
        Ok(())
    }

    fn holds_business_elements(&self, citing: &Value) -> bool {
        self.contexts.has_all(citing.member("contextIds"))
            && self.rules.has_all(citing.member("ruleIds"))
            && self.scenarios.has_all(citing.member("scenarioIds"))
    }

    /// Refuses a proposal's workflow unless it is the profile's and fits the profile of the evidence's last session. Text
    /// that is no JSON fails as such; a workflow the contract or its rules refuse is `invalid_input`.
    fn ensure_workflow(&self, proposal: &Value) -> Result<()> {
        let workflow = proposal.member("workflowJson");
        if workflow.is_null() {
            return Ok(());
        }
        let is_of_profile = is_text(proposal.member("target"), ProposalTarget::Profile.as_str());
        let text = workflow.as_js().filter(|_| is_of_profile).ok_or(Code::InvalidInput)?;
        let workflow = jsjson::parse(text)?;
        let profile = self.sessions.last().map(|session| session.member("profile").clone()).unwrap_or_default();
        let profile = with_workflow(profile, workflow).ok_or(Code::InvalidInput)?;
        match validate_workflow(&profile) {
            Err(error) if error.has::<MalformedProfile>() => Err(Code::InvalidInput.error()),
            judged => judged.map(drop),
        }
    }

    /// The uncertainties about the rules and handoffs of the work that no finding covers.
    fn uncovered(&self, findings: &[Value]) -> Vec<Value> {
        let without = |list: &str, elements: &ValueSet, text: &str| -> Vec<Value> {
            let covered: ValueSet = findings.iter().flat_map(|finding| items(finding.member(list))).collect();
            let open = elements.iter().filter(|element| !covered.has(element));
            open.map(|element| joined(&[&text.into(), &js::string(element)]).into()).collect()
        };
        let mut open = without("ruleIds", &self.rules, RULE_UNCERTAINTY);
        open.extend(without("handoffIds", &self.handoffs, HANDOFF_UNCERTAINTY));
        open
    }
}

/// The profile a session records with the proposed workflow in place of its own; None when it is no profile.
fn with_workflow(profile: Value, workflow: Value) -> Option<WorkflowProfile> {
    #[derive(Deserialize)]
    struct Judged {
        stages: Vec<Stage>,
        checks: Vec<DevelopmentCheck>,
        limits: Limits,
    }
    let Judged { stages, checks, limits } = jsjson::from_value(profile).ok()?;
    Some(WorkflowProfile { stages, checks, limits, workflow: Some(workflow) })
}

/// The known findings, then the answer's own: observed violations and incomplete checks cannot be overwritten by a
/// model's success summary.
fn merged_findings(known: Vec<Value>, answered: &[Value]) -> Vec<Value> {
    let known_ids: ValueSet = ids(&known).collect();
    let own = answered.iter().filter(|finding| !known_ids.has(finding.member("id")));
    let own: Vec<Value> = own.cloned().collect();
    known.into_iter().chain(own).collect()
}

/// The findings, each with one failure cause and its reason. One the review could not name is an unexplained, incidental
/// failure, and a reason the review did not give is recorded as missing, never invented.
fn with_causes(mut findings: Vec<Value>) -> Vec<Value> {
    for finding in findings.iter_mut().filter_map(Value::as_object_mut) {
        let is_named = finding.truthy("cause");
        if !is_named {
            finding.set("cause", Cause::Incidental.as_str());
        }
        if finding.member("causeReason").is_nullish() {
            finding.set("causeReason", if is_named { MISSING_CAUSE_REASON } else { INCIDENTAL_REASON });
        }
    }
    findings
}

fn causes_by_finding(findings: &[Value]) -> Causes {
    findings.iter().map(|finding| (value_key(finding.member("id")), cause(finding.member("cause")))).collect()
}

/// Whether a missing piece of evidence or an uncertainty leaves the review open: any but the ontology being off.
fn leaves_open(reason: &Value) -> bool {
    !reason.as_js().is_some_and(|reason| reason.starts_with(ONTOLOGY_OFF_PREFIX))
}

/// Nothing is unnecessary on incomplete evidence.
fn doubt_unnecessary_impacts(impacts: &mut Object) {
    for impact in impacts.values_mut().filter_map(Value::as_object_mut) {
        if is_text(impact.member("status"), "unnecessary") {
            let reason = joined(&[&UNCONFIRMED_PREFIX.into(), &js::string(impact.member("reason"))]);
            impact.set("status", "unknown");
            impact.set("reason", reason);
        }
    }
}

/// Keeps an impact called needed only with a kept proposal for it, and answers an uncertainty for each other one. A
/// profile change that waits for a pattern review stays needed.
fn settle_needed_impacts(impacts: &mut Object, kept: &[&Value], defers_profile: bool) -> Vec<Value> {
    let mut uncertainties = Vec::new();
    for (target, name) in [(ProposalTarget::Ontology, "ontology"), (ProposalTarget::Profile, "workflow")] {
        let Some(impact) = impacts.object_mut(name).filter(|impact| is_text(impact.member("status"), "needed"))
        else {
            continue;
        };
        if target == ProposalTarget::Profile && defers_profile {
            let reason = joined(&[&js::string(impact.member("reason")), &PATTERN_DEFERRED.into()]);
            impact.set("reason", reason);
        } else if !kept.iter().any(|proposal| is_text(proposal.member("target"), target.as_str())) {
            impact.set("status", "unknown");
            uncertainties.push(format!("{NO_MEANING_DIFFERENCE}{target}").into());
        }
    }
    uncertainties
}

/// What the summary adds about the proposals that did not become plain candidates; None when all did.
fn set_aside_note(judged: &[(&Value, Judgement)]) -> Option<String> {
    let mut note = String::new();
    for (judgement, text) in SET_ASIDE {
        let set_aside = judged.iter().filter(|(_, found)| *found == judgement);
        let named: Vec<String> =
            set_aside.map(|(proposal, _)| js::string(proposal.member("id")).into_lossy()).collect();
        if !named.is_empty() {
            note.push_str(&format!("{text}{}.", named.join(", ")));
        }
    }
    Some(note).filter(|note| !note.is_empty())
}

/// What is open, as the review's reason; null when nothing is.
fn reason_of(open: &ValueSet) -> Value {
    let mut reason = JsString::new();
    for (index, item) in open.iter().enumerate() {
        reason.push_str(if index > 0 { " " } else { "" });
        reason.push_str(js::string(item));
    }
    if reason.is_empty() { Value::Null } else { reason.into() }
}

/// The texts one after the other. A model's text may hold half a surrogate pair, which stays as it is.
fn joined(parts: &[&JsString]) -> JsString {
    let mut text = JsString::new();
    parts.iter().for_each(|part| text.push_str(part));
    text
}
