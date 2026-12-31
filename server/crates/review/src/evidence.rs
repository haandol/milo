//! The evidence a review is judged on: what the target's runs froze, did and left open, and what people said about it.

use base::Result;
use cruntime::Limits;
use cstore::{Project, ReviewKind, Run, RunKind};
use ctx::Ctx;
use domain::{Code, DevelopmentCheck, Stage, WorkflowProfile, validate_workflow_execution};
use jsjson::{Object, Value, obj, parse};
use platform::{Context, hash, hash_text};
use records::{Entry, object, required};
use reviewtier::is_workflow_run;
use rules::budget::run_budget;
use serde::Deserialize;
use store::Kind;

use crate::signals::{ReviewSignals, TargetSignals};
use crate::values::{ids, items, or};

const ONTOLOGY_OFF: &str = "온톨로지 꺼짐: 온톨로지에 의존하는 판단은 미확인입니다.";

/// The digest of review evidence without each session's run revision: a repeated receipt may advance what storage says of a
/// run without making new evidence.
pub fn review_evidence_digest(evidence: &Object) -> String {
    let mut digested = evidence.clone();
    let sessions = digested.get_mut("sessions").and_then(Value::as_array_mut);
    for session in sessions.into_iter().flatten().filter_map(Value::as_object_mut) {
        session.delete("revision");
    }
    hash(digested)
}

/// The processing iteration of a run as stored: the request revision and the selected business and workflow combination
/// its phases share.
pub fn iteration_id(run: &Object) -> String {
    let profile = run.member("profile");
    hash(obj! {
        "request" => run.member("logicalKey"),
        "revision" => run.member("requestSnapshot").member("source").member("revision"),
        "source" => run.member("sourceSha"),
        "baseline" => run.member("baselineId"),
        "ontology" => run.member("ontologyId"),
        "profile" => [profile.member("id"), profile.member("revision")],
        "evolution" => run.member("evolutionId"),
        "review" => run.member("reviewId"),
        "generation" => run.member("reviewGeneration"),
    })
}

/// The iteration the run recorded, or the one its record states when it recorded none.
pub(crate) fn iteration(run: &Entry<Run>) -> String {
    run.value.iteration_id.clone().unwrap_or_else(|| iteration_id(run.object()))
}

/// The record's first revision from the given one on, None when there is none.
pub(crate) async fn revision_from(
    ctx: &Ctx,
    context: &Context,
    kind: Kind,
    id: &str,
    project_id: &str,
    revision: f64,
) -> Result<Option<Object>> {
    let after = revision - 1.0;
    if !(after >= 0.0 && after.fract() == 0.0) {
        return Ok(None);
    }
    let found = context.store.revisions(ctx, kind, id, project_id, after as i64, 1).await?;
    found.first().map(object).transpose()
}

/// The evidence of a review of the runs, oldest first. For each run it holds the session as it was frozen and
/// observations of its outcome, artifact, scope, changes, checks, rounds, workflow steps and decisions; for all of them
/// the business scenarios their scope fixed, what a reviewer still has to establish, and what people said about the work.
/// The project's secrets are taken out of its text.
pub(crate) async fn evidence_for(
    ctx: &Ctx,
    context: &Context,
    review_id: &str,
    kind: ReviewKind,
    runs: &[&Entry<Run>],
    signals: &ReviewSignals,
) -> Result<Object> {
    let store = &*context.store;
    let last = runs.last().ok_or(Code::InternalError)?;
    let project = required::<Project>(ctx, store, &last.value.project_id).await?.value;
    let mut draft = Draft::default();
    for run in runs {
        let session = session_of(run);
        draft.observe_outcome(run.object());
        if run.value.kind != RunKind::Ontology || project.ontology_enabled {
            draft.observe_artifact(ctx, context, run).await?;
        }
        draft.observe_scope(run, session.member("analysis").member("workScope"));
        if run.object().truthy("requestId") && !session.truthy("request") {
            draft.miss("원래 요청 개정을 확인해야 합니다: ", run);
        }
        draft.observe_work(run.object());
        if run.object().member("profile").member("workflow").truthy() && !is_workflow_complete(run) {
            draft.miss("필수 인계·검사 또는 작업 결과가 미완료입니다: ", run);
        }
        draft.observe_decisions(ctx, context, run).await?;
        draft.sessions.push(session);
    }
    let signals = signals.of_target(kind, runs);
    draft.observe_signals(&signals, last.object().member("id"));
    if !project.ontology_enabled {
        draft.missing.push(ONTOLOGY_OFF.to_owned());
    }
    let mut evidence = obj! {
        "reviewId" => review_id,
        "kind" => kind.as_str(),
        "iterationId" => iteration(last),
        "requestId" => last.object().member("requestId"),
        "ontologyEnabled" => project.ontology_enabled,
        "sessions" => draft.sessions,
        "observations" => draft.observations,
        "scenarios" => draft.scenarios,
        "missing" => draft.missing,
    };
    if let Some(digest) = signals.digest {
        evidence.set("signalDigest", digest);
    }
    let redacted = store.redact(ctx, &project.id, &Value::from(evidence).to_json()).await?;
    match parse(redacted) {
        Ok(Value::Object(evidence)) => Ok(evidence),
        _ => Err(Code::InternalError.error()),
    }
}

/// A run as a review reads it.
fn session_of(run: &Entry<Run>) -> Object {
    let record = run.object();
    let analysis = or(record.member("analysisSnapshot"), record.member("analysisResult"));
    let none = Value::Array(Vec::new());
    let mut session = obj! {
        "runId" => record.member("id"),
        "revision" => record.member("revision"),
        "kind" => record.member("kind"),
        "sourceSha" => record.member("sourceSha"),
        "baselineId" => record.member("baselineId"),
        "ontologyId" => record.member("ontologyId"),
        "profile" => record.member("profile"),
        "decisions" => record.member("decisionRevisions"),
        "analysis" => or(analysis, &Value::Null),
        "request" => or(record.member("requestSnapshot"), &Value::Null),
        "status" => record.member("status"),
        "stage" => record.member("stage"),
        "reason" => record.member("reason"),
        "cancelRequested" => record.member("cancelRequested"),
        "changes" => record.member("changes"),
        "checks" => record.member("checks"),
        "attempts" => record.member("attempts"),
        "workflowObservations" => or(record.member("workflowObservations"), &none),
        "businessVerification" => record.member("businessVerification"),
    };
    if !items(record.member("plans")).is_empty() {
        session.set("plans", record.member("plans"));
    }
    if record.truthy("evaluation") {
        session.set("evaluation", record.member("evaluation"));
    }
    session.set("resultId", record.member("resultId"));
    session.set("rounds", record.member("rounds"));
    session.set("activeMs", record.member("activeMs"));
    session.set("budgetId", run_budget(&run.value).id);
    session
}

/// Whether a run of a profile with an explicit workflow reached a terminal step of its stage's workflow with its actual
/// checks.
fn is_workflow_complete(run: &Entry<Run>) -> bool {
    #[derive(Deserialize)]
    struct Judged {
        stages: Vec<Stage>,
        checks: Vec<DevelopmentCheck>,
        limits: Limits,
    }
    let profile = run.object().member("profile");
    let Some(stage) = Stage::parse(run.value.kind.as_str()).filter(|_| is_workflow_run(run.value.kind)) else {
        return false;
    };
    let Ok(Judged { stages, checks, limits }) = jsjson::from_value(profile.clone()) else { return false };
    let Ok(observations) = jsjson::from_value::<Vec<_>>(run.object().member("workflowObservations").clone()) else {
        return false;
    };
    let workflow = Some(profile.member("workflow").clone());
    validate_workflow_execution(&WorkflowProfile { stages, checks, limits, workflow }, stage, &observations).is_ok()
}

/// The parts of the evidence as they are gathered, run by run.
#[derive(Default)]
struct Draft {
    sessions: Vec<Object>,
    observations: Vec<Object>,
    scenarios: Vec<Value>,
    missing: Vec<String>,
}

impl Draft {
    /// Adds what was seen of a run. The key tells it apart from the run's other observations of the kind.
    fn observe(&mut self, run_id: &Value, kind: &str, key: impl Into<Value>, value: impl Into<Value>) {
        let text = value.into().to_json();
        let digest = hash_text(&text);
        self.observations.push(obj! {
            "id" => hash([run_id.clone(), kind.into(), key.into()]),
            "runId" => run_id,
            "kind" => kind,
            "value" => text,
            "digest" => digest,
        });
    }

    fn miss(&mut self, what: &str, run: &Entry<Run>) {
        self.missing.push(format!("{what}{}", run.value.id));
    }

    fn observe_outcome(&mut self, run: &Object) {
        let outcome = obj! {
            "status" => run.member("status"),
            "stage" => run.member("stage"),
            "reason" => run.member("reason"),
            "resultId" => run.member("resultId"),
            "rounds" => run.member("rounds"),
            "activeMs" => run.member("activeMs"),
        };
        self.observe(run.member("id"), "outcome", "result", outcome);
    }

    /// The baseline, business model or decision the run made, at the revision it made it.
    async fn observe_artifact(&mut self, ctx: &Ctx, context: &Context, run: &Entry<Run>) -> Result<()> {
        let value = &run.value;
        let kind = match value.kind {
            RunKind::Baseline => Kind::Baselines,
            RunKind::Ontology => Kind::Ontologies,
            RunKind::Decision => Kind::Decisions,
            _ => return Ok(()),
        };
        let result = value.result_id.as_deref().filter(|id| !id.is_empty());
        let Some((id, revision)) = result.zip(value.result_revision.filter(|revision| *revision != 0.0)) else {
            return Ok(());
        };
        let artifact = revision_from(ctx, context, kind, id, &value.project_id, revision).await?;
        match artifact.filter(|artifact| artifact.number("revision") == Some(revision)) {
            Some(artifact) => self.observe(run.object().member("id"), "outcome", "artifact", artifact),
            None => self.miss("원래 결과 개정을 확인해야 합니다: ", run),
        }
        Ok(())
    }

    /// The business scope the run worked in, and the scenarios it fixed. Two runs that fixed one scenario differently leave
    /// open which of them holds.
    fn observe_scope(&mut self, run: &Entry<Run>, scope: &Value) {
        if !scope.truthy() {
            if matches!(run.value.kind, RunKind::Analysis | RunKind::Decision | RunKind::Change) {
                self.miss("고정 업무 범위를 확인해야 합니다: ", run);
            }
            return;
        }
        let ids_of = |list: &str| ids(items(scope.member(list))).collect::<Value>();
        let observed = obj! {
            "contextIds" => ids_of("contexts"),
            "ruleIds" => ids_of("rules"),
            "handoffIds" => ids_of("handoffs"),
            "digest" => hash(scope),
        };
        self.observe(run.object().member("id"), "scope", "scope", observed);
        for scenario in items(scope.member("scenarios")) {
            let id = scenario.member("id");
            match self.scenarios.iter().find(|fixed| js::strict_equal(fixed.member("id"), id)) {
                None => self.scenarios.push(scenario.clone()),
                Some(fixed) if hash(fixed) == hash(scenario) => {}
                Some(_) => {
                    self.missing.push(format!("같은 시나리오의 기준이 달라졌습니다: {}", js::string(id)));
                }
            }
        }
    }

    /// What the run changed and checked, round by round and in all, and the workflow steps it took.
    fn observe_work(&mut self, run: &Object) {
        let run_id = run.member("id");
        for change in items(run.member("changes")) {
            let path = change.member("path");
            self.observe(run_id, "change", path, obj! { "path" => path, "digest" => hash(change) });
        }
        for (index, check) in items(run.member("checks")).iter().enumerate() {
            self.observe(run_id, "check", index.to_string(), check);
        }
        for attempt in items(run.member("attempts")) {
            let round = attempt.member("round");
            let key = format!("round-{}", js::string(round));
            self.observe(run_id, "outcome", key.as_str(), attempt);
            for (index, check) in items(attempt.member("checks")).iter().enumerate() {
                let mut numbered = obj! { "round" => round };
                numbered.extend(check.as_object().cloned().unwrap_or_default());
                self.observe(run_id, "check", format!("{key}-{index}"), numbered);
            }
        }
        for observation in items(run.member("workflowObservations")) {
            self.observe(run_id, "workflow", observation.member("stepId"), observation);
        }
    }

    /// The decisions the run was bound to, at the revisions it was bound to.
    async fn observe_decisions(&mut self, ctx: &Ctx, context: &Context, run: &Entry<Run>) -> Result<()> {
        for bound in &run.value.decision_revisions {
            let project_id = &run.value.project_id;
            let decision =
                revision_from(ctx, context, Kind::Decisions, &bound.id, project_id, bound.revision).await?;
            let Some(decision) = decision.filter(|decision| decision.number("revision") == Some(bound.revision))
            else {
                self.missing.push(format!("결정의 고정 개정이 없습니다: {}", bound.id));
                continue;
            };
            let observed = obj! {
                "title" => decision.member("title"),
                "body" => decision.member("body"),
                "verification" => decision.member("verification"),
                "scope" => decision.member("scope"),
                "requiredScenarios" => decision.member("requiredScenarios"),
                "revision" => decision.member("revision"),
            };
            self.observe(run.object().member("id"), "decision", bound.id.as_str(), observed);
        }
        Ok(())
    }

    /// What people and providers said about the work. Feedback on the request belongs to its last run.
    fn observe_signals(&mut self, signals: &TargetSignals<'_>, last_run_id: &Value) {
        for outcome in &signals.outcomes {
            let key = format!("pull-{}", js::string(outcome.member("pullId")));
            self.observe(outcome.member("runId"), "outcome", key, outcome);
        }
        for item in &signals.feedback {
            let target_id = item.member("targetId");
            let run_id = match item.text("targetType").as_str() {
                "run" => target_id,
                "pull" => {
                    let is_target = |pull: &&&Object| js::strict_equal(pull.member("id"), target_id);
                    signals.pulls.iter().find(is_target).map_or(last_run_id, |pull| pull.member("runId"))
                }
                _ => last_run_id,
            };
            let observed = obj! {
                "targetType" => item.member("targetType"),
                "targetId" => target_id,
                "authorId" => item.member("authorId"),
                "at" => item.member("createdAt"),
                "body" => item.member("body"),
            };
            self.observe(run_id, "feedback", item.member("id"), observed);
        }
        for comment in &signals.comments {
            let pull_id = comment.member("pullId");
            let key = format!("pull-{}-{}", js::string(pull_id), js::string(comment.member("id")));
            let observed = obj! {
                "targetType" => "pull_comment",
                "targetId" => pull_id,
                "authorId" => comment.member("author"),
                "kind" => comment.member("kind"),
                "state" => comment.member("state"),
                "at" => comment.member("at"),
                "body" => comment.member("body"),
            };
            self.observe(comment.member("runId"), "feedback", key, observed);
        }
    }
}
