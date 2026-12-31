//! What a run's work must match before its first round, and the earlier results it starts from.

use base::Result;
use cruntime::RuntimeSnapshot;
use cstore::{Baseline, Decision, DecisionStatus, Ontology, Project, RequestKind, Role, Run, RunKind, WorkRequest};
use ctx::Ctx;
use domain::{Code, FACTORY_PATH, Stage, ensure};
use jsjson::{Object, Value, obj};
use profile::{ensure_workflow_compatible, unassigned_boundaries};
use records::{Entry, required, stored};
use requests::AnalysisHold;
use rules::improvement::scenarios_preserved;
use work_domain::requests::request_statement;
use workscope::scope::{self, ApprovedScope, bug_discrepancy_problems};

use crate::Runs;
use crate::admission_checks::{profile_workflow, run_profile};
use crate::support::{items, named};

impl Runs {
    /// Checks workflow work before its first round, on the complete snapshot of its admitted source: the workflow fits that
    /// source, and code work and decisions still match their request's analysis, required scenarios, assigned business
    /// boundaries, approved scope and, for a bug, its discrepancy.
    pub(crate) async fn check_work_ready(
        &self,
        ctx: &Ctx,
        run: &Entry<Run>,
        project_id: &str,
        snapshot: &RuntimeSnapshot,
    ) -> Result<()> {
        ensure(snapshot.complete, Code::NotReady)?;
        let context = &*self.context;
        let kind = run.value.kind;
        if kind != RunKind::Review {
            let project = self.actors_project(ctx, &run.value, project_id).await?;
            let workflow = profile_workflow(&run_profile(run))?;
            ensure_workflow_compatible(ctx, context, &*self.approvals, &project, Some(&workflow), Some(snapshot))
                .await?;
        }
        // A benchmark replay and an improvement request work from their fixed analysis and implement no current request.
        if kind == RunKind::Change && (run.value.benchmark.is_some() || run.value.improvement.is_some()) {
            let fixed = run.value.analysis_snapshot.get();
            return ensure(fixed.is_some_and(|fixed| fixed.work_scope.is_some()), Code::NotReady);
        }
        if !matches!(kind, RunKind::Decision | RunKind::Change) {
            return Ok(());
        }
        self.check_request_scope(ctx, run, project_id, snapshot).await
    }

    /// The project as the run's actor may see it now.
    async fn actors_project(&self, ctx: &Ctx, run: &Run, project_id: &str) -> Result<Project> {
        let actor = self.context.user(ctx, &run.actor_id).await?;
        self.context.project(ctx, &actor.id, project_id, Role::Viewer).await
    }

    async fn check_request_scope(
        &self,
        ctx: &Ctx,
        run: &Entry<Run>,
        project_id: &str,
        snapshot: &RuntimeSnapshot,
    ) -> Result<()> {
        let store = &*self.context.store;
        let kind = run.value.kind;
        let request_id = run.value.request_id.as_deref().ok_or(Code::NotFound)?;
        let request = required::<WorkRequest>(ctx, store, request_id).await?.value;
        let project = self.actors_project(ctx, &run.value, project_id).await?;
        let ontology = match named(&run.value.ontology_id) {
            Some(id) => stored::<Ontology>(ctx, store, id).await?.map(|ontology| ontology.value),
            None => None,
        };
        let analysis = request.analysis.as_ref().filter(|analysis| {
            analysis.source_sha == run.value.source_sha
                && Some(&analysis.baseline_id) == run.value.baseline_id.as_ref()
        });
        let analysis = analysis.ok_or(Code::Conflict)?;
        let scope = analysis.work_scope.as_ref();
        let scenarios = scope.map(|scope| &*scope.scenarios).unwrap_or_default();
        let required_scenarios = run.value.required_scenarios.as_deref().unwrap_or_default();
        ensure(scenarios_preserved(required_scenarios, scenarios), Code::NotReady)?;
        // Each business boundary of the fixed scope needs a workflow step reviewed for it.
        let workflow = profile_workflow(&run_profile(run))?;
        let fixed = run.value.analysis_snapshot.get().and_then(|fixed| fixed.work_scope.as_ref());
        let stage = if kind == RunKind::Change { Stage::Change } else { Stage::Decision };
        ensure(unassigned_boundaries(&workflow, stage, fixed.or(scope)).is_empty(), Code::NotReady)?;
        // Code work for a boundary, rule or handoff only the request states needs a decision of this request that was approved
        // when the work was admitted and is still approved in that same revision.
        let approved = match kind {
            RunKind::Change => Some(self.admitted_scope(ctx, &run.value).await?),
            _ => None,
        };
        let statement = request_statement(&request.title, &request.body);
        let problems = scope::problems(
            scope,
            &scope::Context {
                snapshot,
                baseline_id: &analysis.baseline_id,
                ontology_enabled: project.ontology_enabled,
                ontology: ontology.as_ref(),
                affected_paths: &analysis.affected_paths,
                importance: analysis.importance,
                checks: &run.value.profile.checks,
                statement: Some(&statement),
                approved_scope: approved.as_ref(),
            },
        );
        ensure(problems.is_empty(), Code::NotReady)?;
        let is_explained =
            analysis.kind != RequestKind::Bug || bug_discrepancy_problems(analysis, snapshot).is_empty();
        ensure(is_explained, Code::NotReady)
    }

    /// What the request's own decisions fixed when code work was admitted cover, as long as each is still approved in the
    /// fixed revision and has a scope. Decisions approved later or withdrawn since then do not count; prerequisites of other
    /// requests never widen the request's approved scope.
    async fn admitted_scope(&self, ctx: &Ctx, run: &Run) -> Result<ApprovedScope> {
        let mut admitted = ApprovedScope::default();
        for frozen in &run.decision_revisions {
            if !run.decision_ids.contains(&frozen.id) {
                continue;
            }
            let decision = required::<Decision>(ctx, &*self.context.store, &frozen.id).await?.value;
            if decision.status != DecisionStatus::Approved || decision.revision != frozen.revision {
                continue;
            }
            if let Some(scope) = decision.scope {
                admitted.context_ids.extend(scope.context_ids);
                admitted.rule_ids.extend(scope.rule_ids);
                admitted.handoff_ids.extend(scope.handoff_ids);
            }
        }
        Ok(admitted)
    }

    /// Whether a queued analysis waits for the re-evaluation of its baseline's model for its source.
    pub(crate) async fn waits_for_reevaluation(&self, ctx: &Ctx, run: &Run) -> Result<bool> {
        let store = &*self.context.store;
        let project = required::<Project>(ctx, store, &run.project_id).await?.value;
        let Some(baseline_id) = named(&project.baseline_id) else { return Ok(false) };
        let Some(baseline) = stored::<Baseline>(ctx, store, baseline_id).await? else { return Ok(false) };
        let hold = requests::analysis_hold(ctx, store, &project, &baseline.value, &run.source_sha).await?;
        Ok(matches!(hold, Some(AnalysisHold::Pending)))
    }

    /// The earlier baseline candidate a baseline run starts from, as the runner receives it: the predecessor's (or the run's
    /// own) result when it was made for the same source commit, with its coverage, conflicts, summary and changes, without
    /// its artifacts and the definition candidate.
    pub(crate) async fn previous_baseline(&self, ctx: &Ctx, run: &Run) -> Result<Option<Object>> {
        let previous = match named(&run.predecessor_id) {
            Some(id) => self.stored_run(ctx, id).await?.and_then(|previous| previous.value.result_id),
            None => None,
        };
        let result_id = previous.or_else(|| run.result_id.clone());
        let Some(result_id) = named(&result_id) else { return Ok(None) };
        let candidate = stored::<Baseline>(ctx, &*self.context.store, result_id).await?;
        let Some(candidate) = candidate.filter(|candidate| candidate.value.source_sha == run.source_sha) else {
            return Ok(None);
        };
        let candidate = candidate.object();
        // The definition candidate comes from the verification alone; the import never writes it.
        let is_imported = |change: &&Value| change.member("path").as_js().is_none_or(|path| *path != *FACTORY_PATH);
        let changes: Value = items(candidate.member("changes"))
            .iter()
            .filter(is_imported)
            .map(|change| {
                let mut change = change.clone();
                if let Some(change) = change.as_object_mut() {
                    change.delete("artifact");
                }
                change
            })
            .collect();
        Ok(Some(obj! {
            "coverage" => candidate.member("coverage"),
            "conflicts" => candidate.member("conflicts"),
            "summary" => candidate.member("summary"),
            "changes" => changes,
        }))
    }
}
