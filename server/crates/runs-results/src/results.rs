use std::sync::Arc;

use base::Result;
use cruntime::RuntimeSnapshot;
use cstore::{Role, Run, RunKind, RunStatus, WorkRequest, WorkRequestState};
use ctx::Ctx;
use domain::{Code, ensure};
use jsjson::{Object, Value};
use platform::Context;
use records::{Entry, put, required};
use requests::Approvals;
use review::accept_review;
use rules::budget::ended_active_time;
use store::{Kind, atomic};

use crate::analysis::accept_analysis;
use crate::baseline::accept_baseline;
use crate::change::accept_change;
use crate::decision::accept_decision;
use crate::ontology::accept_ontology;
use crate::usage::{rate_limits_after, usage_after};
use crate::values::{is_text, object};
use crate::workflow::completes_workflow;

/// Why a run waits whose build or evaluation left the approved scope.
pub const SCOPE_REVIEW: &str = "승인된 계약 범위를 다시 확인해야 합니다.";

const WORKFLOW_INCOMPLETE_REASON: &str = "필수 입력·결과·인계의 실행 근거를 확인해야 합니다.";
const PARTIAL_RESULT_REASON: &str = "부분 결과를 보존했습니다.";

/// Accepts what workers return for runs.
///
/// Each result is accepted in one canonical transaction that also records the run's accounting: its model, tool version,
/// usage, rate-limit windows and workflow observations. The candidate and the result are the JSON the caller parsed: what a
/// record keeps of them it keeps in their order of members.
pub struct CandidateResults {
    pub(crate) context: Arc<Context>,
    approvals: Arc<dyn Approvals>,
}

/// What a worker returned for a run.
#[derive(Clone, Copy)]
pub(crate) struct Answer<'a> {
    pub(crate) run: &'a Entry<Run>,
    pub(crate) candidate: &'a Object,
    pub(crate) result: &'a Object,
    /// The fixed source version the run worked on.
    pub(crate) snapshot: &'a RuntimeSnapshot,
}

impl CandidateResults {
    /// `approvals` are the rules that the decisions of an analysis and of a decision result are checked against.
    pub fn new(context: Arc<Context>, approvals: Arc<dyn Approvals>) -> CandidateResults {
        CandidateResults { context, approvals }
    }

    /// Records a run's candidate and result as the rules of its kind accept it: a baseline, an ontology, an analysis, a
    /// decision, a review or a build of a change. The candidate must be of the run's kind (`invalid_input`), its actor must
    /// still read the project, and nothing generated of an ontology, not even a partial result, is stored once the project's
    /// ontology is off (`not_ready`).
    ///
    /// A result whose workflow did not complete, other than a build's and a partial one, fails the run with the stage
    /// `workflow_incomplete`, and a baseline or ontology candidate is still recorded, as incomplete. A partial result keeps
    /// the run's status, in the stage `partial_result` with its active time running; a complete one completes it in
    /// `candidate_ready` with the result's id and revision, ends its active time and audits `run.result_recorded`.
    pub async fn accept(
        &self,
        ctx: &Ctx,
        id: &str,
        candidate: &Object,
        result: &Object,
        snapshot: &RuntimeSnapshot,
        is_partial: bool,
    ) -> Result<()> {
        atomic(&*self.context.store, ctx, |ctx| async move {
            self.accept_in_transaction(&ctx, id, candidate, result, snapshot, is_partial).await
        })
        .await
    }

    async fn accept_in_transaction(
        &self,
        ctx: &Ctx,
        id: &str,
        candidate: &Object,
        result: &Object,
        snapshot: &RuntimeSnapshot,
        is_partial: bool,
    ) -> Result<()> {
        let (context, store) = (&*self.context, &*self.context.store);
        let run = required::<Run>(ctx, store, id).await?;
        let kind = run.value.kind;
        ensure(is_text(candidate.member("kind"), kind.as_str()), Code::InvalidInput)?;
        let actor = context.user(ctx, &run.value.actor_id).await?;
        let project = context.project(ctx, &actor.id, &run.value.project_id, Role::Viewer).await?;
        ensure(kind != RunKind::Ontology || project.ontology_enabled, Code::NotReady)?;

        let now = context.now();
        let observed = result.member("workflowObservations");
        let recorded = run
            .object()
            .clone()
            .with("model", result.member("model"))
            .with("toolVersion", result.member("toolVersion"))
            .with("usage", usage_after(&run.value, result.member("usage")))
            .with("rateLimits", rate_limits_after(&run, result.member("rateLimits")))
            .with(
                "workflowObservations",
                if observed.is_nullish() { Value::Array(vec![]) } else { observed.clone() },
            )
            .with("updatedAt", now);
        let is_workflow_complete =
            kind == RunKind::Review || completes_workflow(run.object().member("profile"), kind, observed);

        let answer = Answer { run: &run, candidate, result, snapshot };
        if kind != RunKind::Change && !is_partial && !is_workflow_complete {
            return self.fail_incomplete(ctx, answer, recorded, now).await;
        }
        let accepted = match kind {
            RunKind::Baseline => Box::pin(accept_baseline(ctx, context, answer, is_partial)).await?,
            RunKind::Ontology => accept_ontology(ctx, context, answer, is_partial).await?,
            RunKind::Analysis => Box::pin(accept_analysis(ctx, context, &*self.approvals, answer)).await?,
            RunKind::Decision => {
                Box::pin(accept_decision(ctx, context, &*self.approvals, answer, &project)).await?
            }
            RunKind::Review => {
                let assessment = object(candidate.member("assessment"))?;
                accept_review(ctx, context, run.object(), assessment, is_partial).await?
            }
            RunKind::Change => {
                return Box::pin(accept_change(ctx, context, answer, recorded, is_workflow_complete)).await;
            }
            // The contract states no candidate of the tasks of a pull request.
            RunKind::PullCheck | RunKind::PullLand | RunKind::PullRepair | RunKind::PullReview => {
                return Err(Code::InvalidInput.error());
            }
        };

        let mut recorded = recorded;
        if kind == RunKind::Analysis {
            recorded.set("analysisResult", self.recorded_analysis(ctx, &accepted).await?);
        }
        if let Some(kind) = result_kind(kind) {
            let result = records::object(&store.require(ctx, kind, &accepted).await?)?;
            recorded.set("resultRevision", result.member("revision"));
        }
        let recorded = if is_partial {
            recorded
                .with("resultId", &accepted)
                .with("status", run.object().member("status"))
                .with("stage", "partial_result")
                .with("reason", PARTIAL_RESULT_REASON)
        } else {
            ended_active_time(recorded, &run.value, now as f64)
                .with("resultId", &accepted)
                .with("status", RunStatus::Completed.as_str())
                .with("stage", "candidate_ready")
                .with("reason", Value::Null)
        };
        put::<Run>(ctx, store, recorded, run.value.revision).await?;
        store.audit(ctx, &run.value.project_id, &actor.id, "run.result_recorded", id, now)
    }

    /// Fails a run whose workflow did not complete. The baseline or ontology it generated is kept as incomplete.
    async fn fail_incomplete(&self, ctx: &Ctx, answer: Answer<'_>, recorded: Object, now: i64) -> Result<()> {
        let context = &*self.context;
        let run = answer.run;
        let kept = match run.value.kind {
            RunKind::Baseline => Some(Box::pin(accept_baseline(ctx, context, answer, true)).await?),
            RunKind::Ontology => Some(accept_ontology(ctx, context, answer, true).await?),
            _ => None,
        };
        let failed = ended_active_time(recorded, &run.value, now as f64)
            .with("resultId", Value::or_null(kept))
            .with("status", RunStatus::Failed.as_str())
            .with("stage", "workflow_incomplete")
            .with("reason", WORKFLOW_INCOMPLETE_REASON);
        put::<Run>(ctx, &*context.store, failed, run.value.revision).await.map(drop)
    }

    /// The analysis of the request as it was accepted; undefined when the request then has none.
    async fn recorded_analysis(&self, ctx: &Ctx, request_id: &str) -> Result<Value> {
        let request = required::<WorkRequest>(ctx, &*self.context.store, request_id).await?;
        let analysis = request.object().member("analysis");
        Ok(if analysis.is_null() { Value::Undefined } else { analysis.clone() })
    }
}

/// The records whose revision the run of a completed result records.
fn result_kind(kind: RunKind) -> Option<Kind> {
    match kind {
        RunKind::Baseline => Some(Kind::Baselines),
        RunKind::Ontology => Some(Kind::Ontologies),
        RunKind::Decision => Some(Kind::Decisions),
        _ => None,
    }
}

/// Sends the request whose approved scope no longer carries its work back to the confirmation of its decision.
pub(crate) async fn return_to_decision(ctx: &Ctx, context: &Context, request: &Entry<WorkRequest>) -> Result<()> {
    let returned = request
        .object()
        .clone()
        .with("state", WorkRequestState::NeedsDecision.as_str())
        .with("updatedAt", context.now());
    put::<WorkRequest>(ctx, &*context.store, returned, request.value.revision).await.map(drop)
}
