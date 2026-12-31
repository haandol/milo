//! The evaluation cases of a project: the scenarios of merged Milo pull requests that executed evidence proved. They are
//! kept to compare execution methods with the same cases and the same scoring, never to gate a product change, and never
//! added to the repository as tests.

use std::sync::Arc;

use base::Result;
use cstore::{
    BenchmarkArmResultStatus, BusinessVerificationScenarioEvidence, EvaluationCase, EvaluationCaseStatus, Pull,
    RemotePullState, Role, Run, RunKind,
};
use ctx::Ctx;
use domain::{Code, ensure};
use factory_loop_domain::KEPT_CASES_MAX;
use jsjson::{JsStr, Object, Value, obj};
use platform::{Context, StateStore, hash};
use records::input::{bounded_text, positive_integer, strict_object};
use records::{Entry, listed, put, required, stored};
use store::{Kind, atomic};

/// The most characters (code points) an archive reason has, once trimmed.
const ARCHIVE_REASON_MAX: usize = 4_000;

/// The kept evaluation cases a batch's comparison replays.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KeptCases {
    pub case_ids: Vec<String>,
    /// The active cases beyond the comparison's limit.
    pub left_out: Vec<String>,
}

/// The evaluation cases a batch's comparison replays: every case an administrator keeps active, the oldest first and then
/// by id in the Unicode root collation, up to [`KEPT_CASES_MAX`]. Archiving a case is how an administrator leaves it out.
pub async fn kept_cases(ctx: &Ctx, store: &dyn StateStore, project_id: &str) -> Result<KeptCases> {
    let cases = listed::<EvaluationCase>(ctx, store, Some(project_id)).await?;
    let mut active: Vec<EvaluationCase> = cases
        .into_iter()
        .map(|case| case.value)
        .filter(|case| case.status == EvaluationCaseStatus::Active)
        .collect();
    active.sort_by(|a, b| a.created_at.total_cmp(&b.created_at).then_with(|| js::locale_compare(&a.id, &b.id)));
    let mut case_ids: Vec<String> = active.into_iter().map(|case| case.id).collect();
    let left_out = case_ids.split_off(case_ids.len().min(KEPT_CASES_MAX));
    Ok(KeptCases { case_ids, left_out })
}

/// Keeps and archives the evaluation cases of projects.
pub struct EvaluationCases {
    context: Arc<Context>,
}

/// A scenario of a delivered run that executed evidence proved, as the run records its parts.
struct ProvedScenario<'a> {
    id: &'a str,
    scenario: &'a Object,
    /// The probe fixed for it.
    probe: &'a Object,
    receipt: &'a Object,
}

impl EvaluationCases {
    pub fn new(context: Arc<Context>) -> EvaluationCases {
        EvaluationCases { context }
    }

    /// Keeps every scenario of a merged Milo pull request that executed evidence proved, once per scenario, with what a
    /// replay needs: the scenario, its fixed probe and receipt, the source version, the merge commit, and the model and
    /// decisions the change was made under. Answers the cases it kept now. Scenarios met by a reading only, and pull
    /// requests Milo did not deliver for a request, add nothing.
    pub async fn preserve(&self, ctx: &Ctx, pull: &Pull) -> Result<Vec<Entry<EvaluationCase>>> {
        if pull.remote.state != RemotePullState::Merged {
            return Ok(Vec::new());
        }
        let Some(run) = stored::<Run>(ctx, &*self.context.store, &pull.run_id).await? else {
            return Ok(Vec::new());
        };
        let request_id = run.value.request_id.as_deref().filter(|id| !id.is_empty());
        let Some(request_id) = request_id.filter(|_| run.value.kind == RunKind::Change) else {
            return Ok(Vec::new());
        };
        let mut kept = Vec::new();
        for scenario in proved_scenarios(&run) {
            kept.extend(self.keep(ctx, pull, &run, request_id, &scenario).await?);
        }
        Ok(kept)
    }

    /// Keeps the scenario as a case; None when it was kept before.
    async fn keep(
        &self,
        ctx: &Ctx,
        pull: &Pull,
        run: &Entry<Run>,
        request_id: &str,
        proved: &ProvedScenario<'_>,
    ) -> Result<Option<Entry<EvaluationCase>>> {
        let context = &*self.context;
        let store = &*context.store;
        let id = &hash(obj! { "evaluationCase" => &pull.id, "scenario" => proved.id, "run" => &run.value.id });
        let kept = atomic(store, ctx, |ctx| async move {
            if store.get(&ctx, Kind::EvaluationCases, id).await?.is_some() {
                return Ok(None);
            }
            let delivered = |member: &str| run.object().member(member);
            let record = context
                .entity(&pull.project_id, id)
                .object()
                .with("status", EvaluationCaseStatus::Active.as_str())
                .with("archived", Value::Null)
                .with("requestId", request_id)
                .with("runId", &run.value.id)
                .with("pullId", &pull.id)
                .with("scenario", proved.scenario)
                .with("probe", proved.probe)
                .with("receipt", proved.receipt)
                .with("sourceSha", delivered("sourceSha"))
                .with("mergedSha", Value::or_null(pull.remote.merge_commit_sha.as_ref()))
                .with("baselineId", delivered("baselineId"))
                .with("ontologyId", delivered("ontologyId"))
                .with("decisionIds", delivered("decisionIds"))
                .with("decisionRevisions", delivered("decisionRevisions"));
            put::<EvaluationCase>(&ctx, store, record, 0.0).await.map(Some)
        });
        kept.await
    }

    /// Archives an active case an administrator found inaccurate, at the revision they saw, with their reason, the
    /// project's secrets removed. Earlier comparisons keep using it. The input is exactly `{revision, reason}`; a case of
    /// another project is `not_found`, and one that changed or is archived already a `conflict`.
    pub async fn archive(
        &self,
        ctx: &Ctx,
        actor_id: &str,
        project_id: &str,
        id: &str,
        input: &Value,
    ) -> Result<Entry<EvaluationCase>> {
        let input = strict_object(input, &["revision", "reason"])?;
        let revision = positive_integer(input, "revision")?;
        let reason = bounded_text(input.string("reason").map(JsStr::trim), 1, ARCHIVE_REASON_MAX)?;
        let context = &*self.context;
        let store = &*context.store;
        let archived = context.write(ctx, actor_id, project_id, "evaluation_case.archived", id, |ctx| async move {
            let ctx = &ctx;
            context.project(ctx, actor_id, project_id, Role::Admin).await?;
            let case = required::<EvaluationCase>(ctx, store, id).await?;
            ensure(case.value.project_id == project_id, Code::NotFound)?;
            let is_current = case.value.revision == revision && case.value.status == EvaluationCaseStatus::Active;
            ensure(is_current, Code::Conflict)?;
            let reason = store.redact(ctx, project_id, &reason.well_formed()).await?;
            let record = case
                .object()
                .clone()
                .with("status", EvaluationCaseStatus::Archived.as_str())
                .with("archived", obj! { "actorId" => actor_id, "reason" => reason, "at" => context.now() })
                .with("updatedAt", context.now());
            put::<EvaluationCase>(ctx, store, record, revision).await
        });
        archived.await
    }
}

/// The scenarios the run's verification proved by an executed probe, with the parts its record holds of each. One without
/// its scenario, its probe or the probe's receipt is left out.
fn proved_scenarios(run: &Entry<Run>) -> Vec<ProvedScenario<'_>> {
    let record = run.object();
    let scope = record.member("analysisSnapshot").member("workScope");
    let scenarios = scope.member("scenarios").as_array().unwrap_or_default();
    let probes = record.array("evaluationProbes").unwrap_or_default();
    let result_records = record.member("businessVerification").member("scenarios").as_array().unwrap_or_default();
    let results = run.value.business_verification.iter().flat_map(|verification| &verification.scenarios);
    results
        .zip(result_records)
        .filter(|(result, _)| {
            result.status == BenchmarkArmResultStatus::Passed
                && result.evidence == Some(BusinessVerificationScenarioEvidence::Executed)
        })
        .filter_map(|(result, record)| {
            Some(ProvedScenario {
                id: &result.id,
                scenario: find(scenarios, "id", &result.id)?,
                probe: find(probes, "scenarioId", &result.id)?,
                receipt: record.member("probe").as_object()?,
            })
        })
        .collect()
}

/// The first object whose member holds the text.
fn find<'a>(items: &'a [Value], member: &str, text: &str) -> Option<&'a Object> {
    items.iter().filter_map(Value::as_object).find(|item| item.string(member).is_some_and(|held| held == text))
}
