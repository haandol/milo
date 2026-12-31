//! The change run that works an improvement batch.

use base::Result;
use cstore::{Baseline, ImprovementPoint, Project, Review, Run};
use ctx::Ctx;
use domain::Code;
use factory_loop_domain::{
    IMPROVEMENT_PATHS, enforcement_of, improvement_points, improvement_request, loop_profile, loop_settings,
    needs_check, point_criterion,
};
use jsjson::{Object, Value, arr, obj};
use loop_records::active_definition;
use platform::hash;
use records::{Entry, object, put, required, stored};
use store::Kind;

use crate::Improvements;

/// What a batch run is made of.
pub(crate) struct BatchRequest<'a> {
    pub(crate) id: &'a str,
    /// The improvement as the run records it.
    pub(crate) improvement: Object,
    /// The kept evaluation cases it names.
    pub(crate) case_ids: &'a [String],
    /// The pattern review it answers.
    pub(crate) review_id: &'a str,
    pub(crate) budget_id: String,
    /// What it revises; None for the review's first request.
    pub(crate) revision: Option<Revision<'a>>,
}

/// The revision of an earlier batch.
pub(crate) struct Revision<'a> {
    /// The run of that batch.
    pub(crate) of: &'a str,
    /// The new allowance an administrator gave it, in place of the definition's.
    pub(crate) active_ms: f64,
}

/// The id of the batch run that `identity` names: the same batch is only ever one run.
pub(crate) fn batch_run_id(identity: Object) -> String {
    let mut id = hash(identity);
    id.truncate(36);
    id
}

impl Improvements {
    /// Queues the batch's run, unless there is one already, as the actor's `improvement.queued`, and answers it.
    pub(crate) async fn queue_batch(
        &self,
        ctx: &Ctx,
        actor_id: &str,
        project: &Project,
        request: BatchRequest<'_>,
    ) -> Result<Entry<Run>> {
        let id = request.id;
        let record = &self.batch_run(ctx, actor_id, project, request).await?;
        let context = &*self.context;
        let store = &*context.store;
        let queued = context.write_once(ctx, actor_id, &project.id, "improvement.queued", id, |ctx| async move {
            if let Some(existing) = stored::<Run>(&ctx, store, id).await? {
                return Ok((existing, false));
            }
            Ok((put::<Run>(&ctx, store, record.clone(), 0.0).await?, true))
        });
        Ok(queued.await?.0)
    }

    /// The record of the queued improvement request on the project's current source, baseline and profile, under the active
    /// factory loop definition and its limits, or for a revision under the administrator's allowance.
    ///
    /// Its fixed analysis names each point as a behaviour to change and each kept case as one to preserve. A first request
    /// and a revision without some points are built alike.
    async fn batch_run(
        &self,
        ctx: &Ctx,
        actor_id: &str,
        project: &Project,
        request: BatchRequest<'_>,
    ) -> Result<Object> {
        let context = &*self.context;
        let store = &*context.store;
        let BatchRequest { id, improvement, case_ids, review_id, budget_id, revision } = request;
        let source_sha = context.current_source(ctx, actor_id, &project.id).await?.branch_sha;
        let settings = match active_definition(ctx, store, project).await? {
            Some(definition) => definition.object().clone(),
            None => default_settings()?,
        };
        let product = object(&store.require(ctx, Kind::Profiles, &project.profile_id).await?)?;
        let baseline_id = project.baseline_id.as_deref().filter(|id| !id.is_empty()).ok_or(Code::NotReady)?;
        let baseline = required::<Baseline>(ctx, store, baseline_id).await?.value;
        let mut kept = Vec::new();
        for id in case_ids {
            kept.push(object(&store.require(ctx, Kind::EvaluationCases, id).await?)?);
        }
        let points: Vec<ImprovementPoint> = jsjson::from_value(improvement.member("points").clone())?;
        let asked = improvement_request(&points);
        let ontology_id = Value::or_null(baseline.ontology_id.as_ref().filter(|_| project.ontology_enabled));
        let basis = context.basis(ctx, project, None).await?;
        let mut limits = settings.object("limits").cloned().unwrap_or_default();
        if let Some(revision) = &revision {
            limits.set("activeMs", revision.active_ms);
        }
        let analysis = improvement_analysis(&points, &kept, baseline_id, &source_sha, &ontology_id);
        let source =
            obj! { "provider" => "direct", "objectId" => review_id, "revision" => "1", "url" => Value::Null };
        let snapshot = obj! { "id" => id, "title" => asked.title, "body" => asked.body, "source" => source };
        Ok(context
            .entity(&project.id, id)
            .object()
            .with("kind", "change")
            .with("improvement", improvement)
            .with("requestId", Value::Null)
            .with("logicalKey", format!("improvement:{}", project.id))
            .with("actorId", actor_id)
            .with("originalActorId", actor_id)
            .with("resumedBy", arr![])
            .with("status", "queued")
            .with("stage", "queued")
            .with("reason", Value::Null)
            .with("sourceSha", &source_sha)
            .with("baselineId", baseline_id)
            .with("ontologyId", ontology_id)
            .with("profile", loop_profile(&product, &settings))
            .with("decisionIds", arr![])
            .with("decisionRevisions", arr![])
            .with("basis", basis)
            .with("budget", obj! { "id" => budget_id, "limits" => limits })
            .with("requestSnapshot", snapshot)
            .with("analysisSnapshot", analysis)
            .with("phase", "planning")
            .with("activeMs", 0)
            .with("rounds", 0)
            .with("activeSince", Value::Null)
            .with("cancelRequested", false)
            .with("predecessorId", Value::or_null(revision.map(|revision| revision.of)))
            .with("changes", arr![])
            .with("checks", arr![])
            .with("attempts", arr![])
            .with("model", Value::Null)
            .with("toolVersion", Value::Null)
            .with("usage", Value::Null)
            .with("resultId", Value::Null))
    }
}

/// The factory loop's settings without an active definition, as a definition's record would hold them.
fn default_settings() -> Result<Object> {
    let settings = loop_settings(None);
    let limits = obj! { "rounds" => settings.limits.rounds, "activeMs" => settings.limits.active_ms };
    let settings = jsjson::to_value(&settings)?;
    Ok(settings.as_object().ok_or(Code::InternalError)?.clone().with("limits", limits))
}

/// The points of a finished pattern review as a batch records them: each proposal's change, reason and check as the review
/// states them, the enforcement it plans, and that a check is required for a cause that needs one.
pub(crate) fn point_records(review: &Entry<Review>) -> Value {
    let proposals = review.object().member("assessment").member("proposals").as_array().unwrap_or_default();
    let record = |point: ImprovementPoint| {
        let is_own = |proposal: &&Value| proposal.member("id").as_js().is_some_and(|id| id == point.id);
        let proposal = proposals.iter().find(is_own).unwrap_or(&Value::Undefined);
        let stated = ["before", "after", "reason", "registeredCheck", "noCheckReason"];
        let proposal = stated.iter().fold(Object::new(), |stated, key| stated.with(*key, proposal.member(key)));
        let mut record = obj! {
            "id" => &point.id,
            "cause" => point.cause.as_str(),
            "requestIds" => point.request_ids.as_slice(),
            "proposal" => proposal,
            "enforcement" => enforcement_of(&point).as_str(),
        };
        if needs_check(&point) {
            record.set("checkRequired", true);
        }
        record
    };
    improvement_points(&review.value).into_iter().map(record).collect()
}

/// The fixed analysis an improvement request works from: each point a behaviour to change, each kept evaluation case, as
/// stored, a behaviour to preserve, and one work unit of the files an improvement may change.
pub(crate) fn improvement_analysis(
    points: &[ImprovementPoint],
    kept: &[Object],
    baseline_id: &str,
    source_sha: &str,
    ontology_id: &Value,
) -> Object {
    let verification = obj! {
        "source" => "request",
        "kind" => "not_checkable",
        "detail" => "벤치마크 비교가 고정 사례를 현재 정의와 바뀐 정의로 재실행해 판정합니다.",
        "evidence" => arr![],
    };
    let changed = |point: &ImprovementPoint| {
        obj! {
            "id" => &point.id,
            "source" => "request",
            "criterion" => point_criterion(point),
            "input" => format!("근거 요청 {}의 고정 사례", point.request_ids.join(", ")),
            "expectedOutcome" => "바뀐 정의로 재실행한 근거 요청의 사례가 통과한다",
            "behavior" => "changed",
            "ruleIds" => arr![],
            "handoffIds" => arr![],
            "checkRefs" => arr![],
            "evidence" => arr![],
            "verification" => &verification,
        }
    };
    let preserved = |case: &Object| {
        let scenario = case.object("scenario").cloned().unwrap_or_default();
        scenario
            .with("id", format!("case-{}", case.text("id")))
            .with("behavior", "preserved")
            .with("verification", &verification)
    };
    let scenarios: Value = points.iter().map(changed).chain(kept.iter().map(preserved)).collect();
    let no_coverage = obj! {
        "status" => "not_applicable",
        "reason" => "팩토리 개선은 업무 모델을 바꾸지 않습니다.",
        "evidence" => arr![],
    };
    let work_unit = obj! {
        "id" => "factory",
        "contextId" => "factory",
        "responsibility" => "팩토리 정의·하네스 지침·등록 검사가 실행하는 기계적 검사",
        "ruleIds" => arr![],
        "stepIds" => arr![],
        "handoffIds" => arr![],
        "allowedPaths" => IMPROVEMENT_PATHS,
        "realizations" => arr![],
        "preconditions" => arr![],
        "evidence" => arr![],
        "sourceVerdict" => "stated",
    };
    let work_scope = obj! {
        "basis" => "source",
        "contexts" => arr![],
        "rules" => arr![],
        "steps" => arr![],
        "handoffs" => arr![],
        "coverage" => obj! {
            "contexts" => &no_coverage,
            "rules" => &no_coverage,
            "flows" => &no_coverage,
            "handoffs" => &no_coverage,
        },
        "concepts" => arr![],
        "workUnits" => arr![work_unit],
        "sharedScope" => arr![],
        "scenarios" => scenarios,
        "importanceEvidence" => arr![],
        "uncertainties" => arr![],
    };
    obj! {
        "kind" => "bug",
        "summary" => "반복된 실패 원인을 줄이도록 팩토리 정의·하네스 지침·검사를 고칩니다.",
        "affectedPaths" => IMPROVEMENT_PATHS,
        "checkCandidates" => arr!["벤치마크 비교"],
        "evidence" => arr![],
        "importance" => "unknown",
        "uncertainties" => arr![],
        "contractChanges" => false,
        "baselineId" => baseline_id,
        "sourceSha" => source_sha,
        "ontologyId" => ontology_id,
        "requestRevision" => 1,
        "workScope" => work_scope,
    }
}
