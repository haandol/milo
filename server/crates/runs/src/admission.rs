//! The admission of new work: who may start what, and what a run fixes of what it works from.

use std::collections::HashSet;
use std::sync::{Mutex, PoisonError};

use async_trait::async_trait;
use base::Result;
use connectors::source::ProbeResult;
use cstore::{
    Baseline, BaselineStatus, Decision, DecisionStatus, Evolution, FactoryDraft, FrozenDecision, Limits, Profile,
    Project, RequestKind, Review, ReviewKind, Role, Run, RunKind, RunStatus, TaskKind, TicketReview,
    TicketTicketReviewStatus, WorkRequest, WorkRequestState,
};
use ctx::Ctx;
use domain::{Code, ensure, fail};
use factory_loop_domain::{loop_profile, loop_settings};
use jsjson::{Object, Value, obj};
use platform::ensure_active;
use profile::factory_draft_id;
use records::{Entry, required, stored};
use requests::{AnalysisHold, Approvals};
use review::{ensure_review_admission, iteration_id};
use rules::budget::{run_budget, token_limit, tokens, tokens_left};
use runs_results::used_allowance;
use store::{Kind, atomic};
use tickets::{needs_ticket_review, passed_ticket_review, settle_ticket_review, waits_for_ticket};
use work_domain::runs::ReviewWork;
use workscope::ticket::request_with_review;

use crate::admission_checks::profile_workflow;
use crate::support::{named, or_null, refuse_by_decomposition};
use crate::{Runs, is_active, values};

/// Why project preparation waiting for a user on an older source version was replaced.
const SUPERSEDED_SOURCE: &str = "현재 코드 버전의 준비로 대체했습니다.";
/// Why a request's work waiting for a user on an earlier input revision was replaced.
pub(crate) const SUPERSEDED_INPUT: &str = "요청의 새 입력 개정으로 대체했습니다.";

/// The runs one attempt of an admission ended, waiting work of an older source version or input revision it replaces: they
/// count once each when its transaction holds.
#[derive(Default)]
pub(crate) struct Ended(Mutex<Vec<Entry<Run>>>);

impl Ended {
    pub(crate) fn add(&self, run: Entry<Run>) {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).push(run);
    }

    pub(crate) fn into_runs(self) -> Vec<Entry<Run>> {
        self.0.into_inner().unwrap_or_else(PoisonError::into_inner)
    }
}

/// What an actor asks to be admitted.
#[derive(Clone, Copy)]
struct Asked<'a> {
    actor_id: &'a str,
    project_id: &'a str,
    kind: TaskKind,
    request_id: Option<&'a str>,
    /// The review the work is, or follows, as it was read before the admission.
    review: Option<&'a Entry<Review>>,
    /// The revision of the review the actor saw; 0 names none.
    review_revision: f64,
    /// The project's branch as its provider showed it now.
    source: &'a ProbeResult,
}

/// The request the work is for, as the admission read it.
struct AskedRequest {
    request: Entry<WorkRequest>,
    /// The passed ticket review of a ticket request's content: the business meaning its frozen input carries. Its analysis,
    /// which is that review, receives it as a fixed review instead.
    passed: Option<TicketReview>,
}

/// What the admission found new work to rest on, which its run fixes.
struct Grounds<'a> {
    project: Project,
    profile: Entry<Profile>,
    of: Option<AskedRequest>,
    baseline: Option<Entry<Baseline>>,
    /// The project's evolution, when it is of the request's work.
    evolution: Option<Entry<Evolution>>,
    /// The request's returned decision, which decision work redrafts.
    redraft: Option<Entry<Decision>>,
    decision_revisions: Vec<FrozenDecision>,
    lineage: Lineage<'a>,
}

/// The allowance a new run continues: as a record keeps it, and as the rules read it.
#[derive(Clone)]
struct Continued {
    record: Object,
    limits: Limits,
}

/// The work a new run follows.
struct Lineage<'a> {
    /// A pattern review's own allowance.
    pattern: Option<Continued>,
    /// The latest run of the same logical work, whatever its input revision.
    previous: Option<&'a Entry<Run>>,
    /// The newest run of the work whose allowance the new one continues.
    latest: Option<&'a Entry<Run>>,
    /// The run whose review a review is, unless it is a pattern review.
    review_origin: Option<Entry<Run>>,
}

#[async_trait]
impl loop_records::Runs for Runs {
    async fn enqueue(
        &self,
        ctx: &Ctx,
        actor_id: &str,
        project_id: &str,
        kind: TaskKind,
        request_id: Option<&str>,
        review: ReviewWork,
    ) -> Result<Entry<Run>> {
        Runs::enqueue(self, ctx, actor_id, project_id, kind, request_id, review).await
    }

    async fn cancel(
        &self,
        ctx: &Ctx,
        actor_id: &str,
        project_id: &str,
        run_id: &str,
        revision: f64,
    ) -> Result<Entry<Run>> {
        Runs::cancel(self, ctx, actor_id, project_id, run_id, revision).await
    }
}

impl Runs {
    /// Queues work under the actor's current authority, or answers the active run of the same logical work.
    ///
    /// Work on a request (analysis, decision drafting, code work) needs current contributor access and must be started by the
    /// request's requester, its assignee or a project administrator, whether the request came from a ticket event or was
    /// entered directly. Project preparation needs an administrator, and model generation an administrator or designated
    /// domain expert who, for generation tied to a request, also owns that request. A cancelled request answers `cancelled`; a
    /// request revision that a newer ticket revision or answer replaced starts no work except reviews of what it already
    /// produced (`conflict`); the project must be active with a validated profile whose workflow includes the stage
    /// (`not_ready`).
    ///
    /// The run fixes what it works from: the request text and, for decision and code work, its analysis; the current source
    /// version, baseline and adopted model; the profile with its checks, workflow and limits; the request's approved decision
    /// revisions; and the basis. Later changes to any of them are noticed by the admission checks before each start and round,
    /// never silently taken over by admitted work. Work of the same logical request continues the allowance of its latest run.
    ///
    /// Analysis waits with `not_ready` while its baseline's model re-evaluation is pending; a re-evaluation that is needed but
    /// not queued yet is queued first, in the same write, under a current administrator's authority. Whoever asks, a split
    /// request starts no work of its own and a subtask's code work waits until the subtasks it depends on merged or ended
    /// without a change (`not_ready`); an unstarted subtask of a cancelled parent starts nothing (`cancelled`), nor does a
    /// subtask of a replaced parent revision (`conflict`). The answer is the run as stored.
    pub async fn enqueue(
        &self,
        ctx: &Ctx,
        actor_id: &str,
        project_id: &str,
        kind: TaskKind,
        request_id: Option<&str>,
        review: ReviewWork,
    ) -> Result<Entry<Run>> {
        ensure(!self.is_stopping(), Code::NotReady)?;
        let (context, store) = (&*self.context, &*self.context.store);
        ensure_active(&self.admission_project(ctx, actor_id, project_id, kind).await?)?;
        let request = match request_id.filter(|id| !id.is_empty()) {
            None => None,
            Some(id) => {
                let request = required::<WorkRequest>(ctx, store, id).await?;
                ensure(request.value.project_id == project_id, Code::NotFound)?;
                context.own_request(ctx, actor_id, &request.value).await?;
                Some(request)
            }
        };
        let is_preparation = matches!(kind, TaskKind::Baseline | TaskKind::Ontology | TaskKind::Review);
        ensure(is_preparation || request.is_some(), Code::InvalidInput)?;
        let ReviewWork { review_id, review_revision } = review;
        let review = if review_id.is_empty() {
            None
        } else {
            let review = required::<Review>(ctx, store, &review_id).await?;
            let is_of_work =
                review.value.project_id == project_id && review.value.request_id.as_deref() == request_id;
            ensure(is_of_work, Code::NotFound)?;
            ensure_review_admission(ctx, context, actor_id, &review.value).await?;
            Some(review)
        };
        if kind == TaskKind::Review {
            let review = review.as_ref().filter(|_| review_revision != 0.0).ok_or(Code::InvalidInput)?;
            if let Some(run_id) = named(&review.value.run_id)
                && review.value.requested_from_revision == Some(review_revision)
            {
                return self.required_run(ctx, run_id).await;
            }
            ensure(review.value.revision == review_revision, Code::Conflict)?;
        }
        let source = context.current_source(ctx, actor_id, project_id).await?;
        let asked = Asked {
            actor_id,
            project_id,
            kind,
            request_id: request.as_ref().map(|request| &*request.value.id),
            review: review.as_ref(),
            review_revision,
            source: &source,
        };
        let target = request_id.unwrap_or(project_id);
        let admitted = self.queueing(ctx, actor_id, project_id, "run.queued", target, |ctx| async move {
            let ended = Ended::default();
            let run = self.admit(&ctx, asked, &ended).await?;
            Ok((run, ended.into_runs()))
        });
        admitted.await
    }

    /// The project the actor may start work of the kind in: business-model generation needs an administrator or designated
    /// domain expert, project preparation an administrator, other work a contributor.
    async fn admission_project(
        &self,
        ctx: &Ctx,
        actor_id: &str,
        project_id: &str,
        kind: TaskKind,
    ) -> Result<Project> {
        match kind {
            TaskKind::Ontology => self.context.business_model_owner(ctx, actor_id, project_id).await,
            TaskKind::Baseline => self.context.project(ctx, actor_id, project_id, Role::Admin).await,
            _ => self.context.project(ctx, actor_id, project_id, Role::Contributor).await,
        }
    }

    /// The actor's audited write that queues or resumes work. The operation answers the run and the runs it ended, such as
    /// waiting work the new work replaces; these count once each when the transaction holds, and a rejected operation writes
    /// nothing and counts nothing.
    ///
    /// It answers no run when analysis must first wait for its baseline's model re-evaluation: the transaction then keeps a
    /// re-evaluation it queued, records nothing for the actor, and the caller is answered `not_ready`.
    pub(crate) async fn queueing<F, Fut>(
        &self,
        ctx: &Ctx,
        actor_id: &str,
        project_id: &str,
        action: &str,
        target_id: &str,
        operation: F,
    ) -> Result<Entry<Run>>
    where
        F: Fn(Ctx) -> Fut + Send + Sync,
        Fut: Future<Output = Result<(Option<Entry<Run>>, Vec<Entry<Run>>)>> + Send,
    {
        let context = &*self.context;
        let operation = &operation;
        let transaction = atomic(&*context.store, ctx, |ctx| async move {
            context.check_control(&ctx).await?;
            context.user(&ctx, actor_id).await?;
            let (run, ended) = operation(ctx.clone()).await?;
            if run.is_some() {
                context.store.audit(&ctx, project_id, actor_id, action, target_id, context.now())?;
            }
            Ok((run, ended))
        });
        let (run, ended) = transaction.await?;
        self.observe_ends(&ended);
        Ok(run.ok_or(Code::NotReady)?)
    }

    /// Admits new work inside the caller's transaction under the actor's current authority, or answers the active run of the
    /// same logical work. None when analysis must first wait for its baseline's model re-evaluation, which may have been
    /// queued for it, or when its ticket's review already failed.
    ///
    /// Otherwise nothing is written before every admission check passed, so a rejection leaves the caller's transaction
    /// unchanged.
    fn admit<'a>(
        &'a self,
        ctx: &'a Ctx,
        asked: Asked<'a>,
        ended: &'a Ended,
    ) -> futures::future::BoxFuture<'a, Result<Option<Entry<Run>>>> {
        // An analysis may admit its baseline's re-evaluation first, through this same admission.
        Box::pin(self.admit_one(ctx, asked, ended))
    }

    async fn admit_one(&self, ctx: &Ctx, asked: Asked<'_>, ended: &Ended) -> Result<Option<Entry<Run>>> {
        let store = &*self.context.store;
        let Asked { actor_id, project_id, kind, review, source, .. } = asked;
        let project = self.admission_project(ctx, actor_id, project_id, kind).await?;
        ensure_active(&project)?;
        let profile = required::<Profile>(ctx, store, &project.profile_id).await?;
        let is_served = kind == TaskKind::Review || profile.value.stages.contains(&kind);
        ensure(profile.value.validated && is_served, Code::NotReady)?;
        profile_workflow(profile.object())?;
        if let Some(review) = review
            && asked.review_revision != 0.0
        {
            let latest = required::<Review>(ctx, store, &review.value.id).await?;
            ensure(latest.value.revision == asked.review_revision, Code::Conflict)?;
        }
        let of = self.asked_request(ctx, asked).await?;
        let request = of.as_ref().map(|of| &of.request);

        let logical_key = match request {
            Some(request) => request.value.logical_key.clone(),
            None => format!("{project_id}:{kind}"),
        };
        let project_runs = self.listed_runs(ctx, Some(project_id)).await?;
        let is_same_work =
            |run: &&Entry<Run>| run.value.kind == run_kind(kind) && run.value.logical_key == logical_key;
        let mut existing: Vec<&Entry<Run>> = project_runs.iter().filter(is_same_work).collect();
        existing.sort_by(newest_first);
        if let Some(active) = active_work(&existing, asked, &project)? {
            self.supersede(ctx, &existing, asked, ended).await?;
            return Ok(Some(active.clone()));
        }

        let lineage = self.lineage(ctx, asked, request, &existing, &project_runs).await?;
        // Decision work on a request with a returned decision redrafts that decision from its opinion.
        let redraft = match request {
            Some(request) if kind == TaskKind::Decision => {
                let runs: Vec<&Run> = values(&project_runs).collect();
                requests::redraft_target(ctx, store, &request.value, &runs).await?
            }
            _ => None,
        };
        let allowance =
            self.continued_allowance(ctx, asked, &lineage, &project_runs, &profile, redraft.is_some()).await?;

        let baseline = match named(&project.baseline_id) {
            Some(id) => stored::<Baseline>(ctx, store, id).await?,
            None => None,
        };
        if !matches!(kind, TaskKind::Baseline | TaskKind::Review) {
            let is_current = baseline.as_ref().is_some_and(|baseline| {
                baseline.value.status == BaselineStatus::Adopted
                    && baseline.value.adopted_sha.as_deref() == Some(&*source.branch_sha)
            });
            ensure(is_current, Code::NotReady)?;
        }
        ensure(kind != TaskKind::Ontology || project.ontology_enabled, Code::NotReady)?;
        let evolution = self.evolution_of(ctx, &project, request).await?;
        if kind == TaskKind::Analysis {
            if evolution.is_none() {
                self.ensure_unanalysed(ctx, asked, &project, baseline.as_ref(), of.as_ref()).await?;
            }
            let waits = match &baseline {
                Some(baseline) => self.awaits_reevaluation(ctx, &project, &baseline.value, source, ended).await?,
                None => false,
            };
            if waits || !self.may_review_ticket(ctx, &project, baseline.as_ref(), of.as_ref(), source).await? {
                return Ok(None);
            }
        }
        if kind == TaskKind::Decision {
            let analysis = request.and_then(|request| request.value.analysis.as_ref());
            let decides = |analysis: &cstore::Analysis| {
                matches!(analysis.kind, RequestKind::Feature | RequestKind::ContractChange)
            };
            ensure(analysis.is_some_and(decides), Code::NotReady)?;
        }
        let decision_revisions = if kind == TaskKind::Change {
            let of = of.as_ref().ok_or(Code::NotReady)?;
            self.ensure_change_ready(ctx, asked, &project, baseline.as_ref(), of).await?;
            self.approvals.approved_decisions(ctx, project_id, &of.request.value.decision_ids, true).await?
        } else {
            Vec::new()
        };

        let grounds = Grounds { project, profile, of, baseline, evolution, redraft, decision_revisions, lineage };
        let entity = self.context.new_entity(project_id)?;
        let run = self.fixed_run(ctx, asked, entity.object(), logical_key, &grounds).await?;
        if let Some(review) = review.filter(|_| kind == TaskKind::Review) {
            self.queue_review(ctx, asked, review, &entity.id, run.member("reviewGeneration")).await?;
        }
        self.supersede(ctx, &existing, asked, ended).await?;
        let iteration = iteration_id(&run);
        let own = || obj! { "id" => &entity.id, "limits" => grounds.profile.object().member("limits") };
        let budget = allowance.map_or_else(own, |allowance| allowance.record);
        self.put_run(ctx, run.with("iterationId", iteration).with("budget", budget), 0.0).await.map(Some)
    }

    /// The queued run with everything it works from, in the order a run keeps it, but for its iteration and budget.
    async fn fixed_run(
        &self,
        ctx: &Ctx,
        asked: Asked<'_>,
        entity: Object,
        logical_key: String,
        grounds: &Grounds<'_>,
    ) -> Result<Object> {
        let Asked { actor_id, kind, .. } = asked;
        let Grounds { project, profile, baseline, lineage, .. } = grounds;
        let request = grounds.of.as_ref().map(|of| &of.request);
        let mut run = entity.with("kind", kind.as_str());
        if let Some(evolution_id) = named(&project.evolution_id) {
            run.set("evolutionId", evolution_id);
        }
        if let Some(evolution) = &grounds.evolution {
            run.set("requiredScenarios", evolution.object().member("scenarios"));
        }
        if let Some(review) = asked.review {
            fix_review(&mut run, kind, review);
        }
        fix_request(&mut run, kind, grounds.of.as_ref());
        if kind == TaskKind::Baseline {
            run.set("factoryDraft", Value::or_null(self.admitted_draft(ctx, &project.id).await?));
        }
        // A review works from what the run it reviews worked from.
        let origin = lineage.review_origin.as_ref().map(Entry::object);
        let baseline = baseline.as_ref().map(|baseline| &baseline.value);
        let (source_sha, baseline_id) = match origin {
            Some(origin) => (origin.member("sourceSha").clone(), or_null(origin.member("baselineId"))),
            None => ((&asked.source.branch_sha).into(), Value::or_null(baseline.map(|baseline| &baseline.id))),
        };
        let ontology_id = match origin {
            _ if !project.ontology_enabled => Value::Null,
            Some(origin) => or_null(origin.member("ontologyId")),
            None => Value::or_null(baseline.and_then(|baseline| baseline.ontology_id.as_ref())),
        };
        // A pattern review is the factory loop's: it works under the active factory loop definition.
        let run_profile = match &lineage.pattern {
            Some(_) => self.loop_profile_of(ctx, project, profile.object()).await?,
            None => profile.object().clone(),
        };
        let decision_ids = request.map(|request| &*request.value.decision_ids).unwrap_or_default();
        run.set("requestId", Value::or_null(asked.request_id))
            .set("logicalKey", logical_key)
            .set("actorId", actor_id)
            .set("originalActorId", actor_id)
            .set("resumedBy", Vec::<Value>::new())
            .set("status", RunStatus::Queued.as_str())
            .set("stage", "queued")
            .set("reason", Value::Null)
            .set("sourceSha", source_sha)
            .set("baselineId", baseline_id)
            .set("ontologyId", ontology_id)
            .set("profile", run_profile)
            .set("decisionIds", decision_ids)
            .set("decisionRevisions", frozen_records(&grounds.decision_revisions));
        if let Some(redraft) = &grounds.redraft {
            run.set("redraft", obj! { "decisionId" => &redraft.value.id, "revision" => redraft.value.revision });
        }
        run.set("basis", self.context.basis(ctx, project, request.map(Entry::object)).await?);
        let predecessor = lineage.latest.or(lineage.previous).map(|run| &*run.value.id);
        Ok(without_results(run, predecessor))
    }

    /// The request the work is for, once it may start work of the kind.
    async fn asked_request(&self, ctx: &Ctx, asked: Asked<'_>) -> Result<Option<AskedRequest>> {
        let Some(request_id) = asked.request_id else { return Ok(None) };
        let (context, store) = (&*self.context, &*self.context.store);
        let request = required::<WorkRequest>(ctx, store, request_id).await?;
        context.own_request(ctx, asked.actor_id, &request.value).await?;
        ensure(request.value.state != WorkRequestState::Cancelled, Code::Cancelled)?;
        // A replaced input revision starts no further work; only reviews of its finished work continue.
        if asked.kind != TaskKind::Review {
            let successor = requests::successor_revision(ctx, store, &request.value).await?;
            ensure(successor.is_none(), Code::Conflict)?;
            // A request held by its ticket's state, or whose recorded ticket is outside the selection, starts no new work
            // until the ticket is back.
            ensure(!waits_for_ticket(ctx, store, &request.value).await?, Code::NotReady)?;
        }
        let passed = passed_ticket_review(ctx, context, &request.value).await?;
        // A split request, a subtask waiting for its dependencies and the subtasks of a cancelled or replaced parent start
        // nothing, whichever entry asks.
        refuse_by_decomposition(ctx, context, &request.value, run_kind(asked.kind), false).await?;
        Ok(Some(AskedRequest { request, passed }))
    }

    /// Ends the runs of the same work that can never resume (see [`is_superseded`]), once the admission succeeds. Refuses the
    /// admission (`outcome_unknown`) while the publication of one may have been made.
    async fn supersede(&self, ctx: &Ctx, existing: &[&Entry<Run>], asked: Asked<'_>, ended: &Ended) -> Result<()> {
        let reason = if asked.request_id.is_some() { SUPERSEDED_INPUT } else { SUPERSEDED_SOURCE };
        for run in existing.iter().filter(|run| is_superseded(&run.value, asked)) {
            self.check_settled_publications(ctx, &run.value).await?;
            ended.add(self.put_superseded(ctx, run, reason).await?);
        }
        Ok(())
    }

    /// Records the waiting run as cancelled, replaced by newer work.
    pub(crate) async fn put_superseded(&self, ctx: &Ctx, run: &Entry<Run>, reason: &str) -> Result<Entry<Run>> {
        let cancelled = run
            .object()
            .clone()
            .with("status", RunStatus::Cancelled.as_str())
            .with("stage", "superseded")
            .with("reason", reason)
            .with("cancelRequested", true)
            .with("updatedAt", self.now());
        self.put_run(ctx, cancelled, run.value.revision).await
    }

    /// The runs the new one follows. Work of the same allowance that is queued, executing or of unknown state refuses it.
    async fn lineage<'r>(
        &self,
        ctx: &Ctx,
        asked: Asked<'_>,
        request: Option<&Entry<WorkRequest>>,
        existing: &[&'r Entry<Run>],
        project_runs: &'r [Entry<Run>],
    ) -> Result<Lineage<'r>> {
        let pattern = pattern_allowance(asked)?;
        let review_origin = match asked.review {
            Some(review) if asked.kind == TaskKind::Review && pattern.is_none() => {
                let last = review.value.evidence.sessions.last().ok_or(Code::NotFound)?;
                Some(self.required_run(ctx, &last.run_id).await?)
            }
            _ => None,
        };
        let allowance_id = pattern
            .as_ref()
            .map(|pattern| pattern.record.text("id"))
            .or_else(|| review_origin.as_ref().map(|origin| run_budget(&origin.value).id));
        let is_related = |run: &&Entry<Run>| match (request, &allowance_id) {
            (Some(request), _) => {
                run.value.request_id.is_some() && run.value.logical_key == request.value.logical_key
            }
            (None, Some(id)) => run_budget(&run.value).id == *id,
            (None, None) => {
                run.value.request_id.is_none()
                    && run.value.kind == run_kind(asked.kind)
                    && run.value.source_sha == asked.source.branch_sha
            }
        };
        let related: Vec<&Entry<Run>> = project_runs.iter().filter(is_related).collect();
        let is_open = |run: &&Entry<Run>| {
            matches!(run.value.status, RunStatus::Queued | RunStatus::Running | RunStatus::Unknown)
        };
        ensure(!related.iter().any(is_open), Code::NotReady)?;
        let followed: HashSet<&str> =
            related.iter().filter_map(|run| run.value.predecessor_id.as_deref()).collect();
        let mut heads: Vec<&Entry<Run>> =
            related.iter().copied().filter(|run| !followed.contains(&*run.value.id)).collect();
        heads.sort_by(newest_first);
        Ok(Lineage { pattern, previous: existing.first().copied(), latest: heads.first().copied(), review_origin })
    }

    /// The allowance the new run continues; None when it starts one of its own. One that is used up refuses the work, unless an
    /// administrator adopted another profile since: their work then starts anew.
    async fn continued_allowance(
        &self,
        ctx: &Ctx,
        asked: Asked<'_>,
        lineage: &Lineage<'_>,
        project_runs: &[Entry<Run>],
        profile: &Entry<Profile>,
        is_redraft: bool,
    ) -> Result<Option<Continued>> {
        let shared = || lineage.review_origin.as_ref().or(lineage.latest).map(allowance_of);
        let continued = lineage.pattern.clone().or_else(shared);
        if let Some(origin) = &lineage.review_origin {
            let used = used_allowance(ctx, &self.context, &origin.value).await?;
            ensure(used.active_ms < run_budget(&origin.value).limits.active_ms, Code::BudgetExhausted)?;
            let runs = self.listed_runs(ctx, Some(&origin.value.project_id)).await?;
            ensure(tokens_left(values(&runs), &origin.value), Code::BudgetExhausted)?;
        }
        let (Some(latest), Some(allowance)) = (lineage.latest, &continued) else { return Ok(continued) };
        let used = used_allowance(ctx, &self.context, &latest.value).await?;
        // The limits are the allowance's: for a pattern review or a review's origin they are not the latest run's own. Nothing
        // was written since the project's runs were listed.
        let tokens = tokens(values(project_runs), &latest.value);
        let counts_rounds = asked.kind == TaskKind::Change || asked.request_id.is_some();
        let is_used_up = used.active_ms >= allowance.limits.active_ms
            || (counts_rounds && used.rounds >= allowance.limits.rounds)
            || tokens.is_none_or(|tokens| tokens >= token_limit(&allowance.limits));
        if !is_used_up {
            return Ok(continued);
        }
        let origin = self.stored_run(ctx, &allowance.record.text("id")).await?;
        let origin = origin.as_ref().unwrap_or(latest);
        // A redraft never starts a new allowance, whoever starts it.
        let may_renew = asked.kind != TaskKind::Review && profile.value.evolution_id.is_none() && !is_redraft;
        let renews = may_renew
            && self.context.role(ctx, asked.actor_id, asked.project_id).await? == Role::Admin
            && profile.value.id != origin.value.profile.id;
        ensure(renews, Code::BudgetExhausted)?;
        Ok(None)
    }

    /// The project's evolution, when it is of the request's work.
    async fn evolution_of(
        &self,
        ctx: &Ctx,
        project: &Project,
        request: Option<&Entry<WorkRequest>>,
    ) -> Result<Option<Entry<Evolution>>> {
        let store = &*self.context.store;
        let Some(evolution_id) = named(&project.evolution_id) else { return Ok(None) };
        let Some(evolution) = stored::<Evolution>(ctx, store, evolution_id).await? else { return Ok(None) };
        let (Some(evolved_id), Some(request)) = (named(&evolution.value.request_id), request) else {
            return Ok(None);
        };
        let evolved = required::<WorkRequest>(ctx, store, evolved_id).await?;
        Ok((evolved.value.logical_key == request.value.logical_key).then_some(evolution))
    }

    /// Checks that the content of a request's ticket is not analysed already. One that passed its review was analysed by that
    /// review: whichever entry asks, it is analysed again, with the review fixed, only once its source, baseline, business
    /// model or a decision's basis changed, or within the evolution its iteration started.
    async fn ensure_unanalysed(
        &self,
        ctx: &Ctx,
        asked: Asked<'_>,
        project: &Project,
        baseline: Option<&Entry<Baseline>>,
        of: Option<&AskedRequest>,
    ) -> Result<()> {
        let Some(AskedRequest { request, passed: Some(_) }) = of else { return Ok(()) };
        let Some(analysis) = &request.value.analysis else { return Ok(()) };
        let adopted = baseline.filter(|_| project.ontology_enabled);
        if analysis.ontology_id.as_ref() != adopted.and_then(|baseline| baseline.value.ontology_id.as_ref()) {
            return Ok(());
        }
        let branch_sha = &asked.source.branch_sha;
        let changed = requests::changed_premises(ctx, &self.context, project, request, branch_sha).await?;
        ensure(!changed.is_empty(), Code::NotReady)
    }

    /// Whether the analysis of a ticket request, which is its ticket's review, may start; false when the content already
    /// failed it.
    ///
    /// The requester cannot adopt a business model: with the ontology on and no model adopted for the baseline and source, it
    /// waits instead of asking, whichever entry asks, and starts once an owner adopts one or an administrator turns the
    /// ontology off. A content gets its review once: a content Milo lost the record of is recovered from the ticket's own
    /// section first, and a failed one waits for the requester's edit without another analysis.
    async fn may_review_ticket(
        &self,
        ctx: &Ctx,
        project: &Project,
        baseline: Option<&Entry<Baseline>>,
        of: Option<&AskedRequest>,
        source: &ProbeResult,
    ) -> Result<bool> {
        let context = &*self.context;
        let Some(of) = of.filter(|of| needs_ticket_review(context, &of.request.value)) else { return Ok(true) };
        if let Some(baseline) = baseline {
            let store = &*context.store;
            let is_ready =
                requests::model_ready(ctx, store, project, Some(&baseline.value), &source.branch_sha).await?;
            ensure(is_ready, Code::NotReady)?;
        }
        if of.passed.is_some() {
            return Ok(true);
        }
        let settled = settle_ticket_review(ctx, context, &of.request.value).await?;
        Ok(settled.is_none_or(|review| review.status != TicketTicketReviewStatus::Failed))
    }

    /// Whether analysis on the baseline must wait for the model re-evaluation the baseline needs. A queued or executing
    /// re-evaluation holds it. A needed one that nobody queued yet is queued now, inside the caller's transaction and under a
    /// current administrator's authority, and holds it too. Analysis proceeds, showing the missing model as needing
    /// confirmation, once the latest re-evaluation finished or when no administrator, profile stage or allowance can queue
    /// one.
    pub(crate) async fn awaits_reevaluation(
        &self,
        ctx: &Ctx,
        project: &Project,
        baseline: &Baseline,
        source: &ProbeResult,
        ended: &Ended,
    ) -> Result<bool> {
        let context = &*self.context;
        match requests::analysis_hold(ctx, &*context.store, project, baseline, &source.branch_sha).await? {
            None => return Ok(false),
            Some(AnalysisHold::Pending) => return Ok(true),
            Some(AnalysisHold::Needed) => {}
        }
        let Some(admin) = context.administrator(ctx, &project.id).await? else { return Ok(false) };
        let asked = Asked {
            actor_id: &admin.id,
            project_id: &project.id,
            kind: TaskKind::Ontology,
            request_id: None,
            review: None,
            review_revision: 0.0,
            source,
        };
        let queued = context.write(ctx, &admin.id, &project.id, "run.queued", &project.id, |ctx| async move {
            self.admit(&ctx, asked, ended).await.map(drop)
        });
        // A refusal is not the analysis's own: nobody can queue the re-evaluation now, so it does not hold it.
        Ok(queued.await.is_ok())
    }

    /// Checks that the request is ready for code work: its analysis is of the current source, baseline and model, leaves
    /// nothing uncertain, and every contract it changes has an approved decision on the current basis.
    async fn ensure_change_ready(
        &self,
        ctx: &Ctx,
        asked: Asked<'_>,
        project: &Project,
        baseline: Option<&Entry<Baseline>>,
        of: &AskedRequest,
    ) -> Result<()> {
        let request = &of.request.value;
        let analysis = request.analysis.as_ref().filter(|_| request.state == WorkRequestState::Ready);
        let analysis = analysis.ok_or(Code::NotReady)?;
        let is_current = analysis.source_sha == asked.source.branch_sha
            && baseline.is_some_and(|baseline| baseline.value.id == analysis.baseline_id)
            && analysis.ontology_id.is_some() == project.ontology_enabled;
        ensure(is_current, Code::Conflict)?;
        // A passed ticket's content analysed under another adopted business model is analysed again first.
        if of.passed.is_some() && project.ontology_enabled {
            let adopted = baseline.and_then(|baseline| baseline.value.ontology_id.as_ref());
            ensure(analysis.ontology_id.as_ref() == adopted, Code::Conflict)?;
        }
        ensure(analysis.uncertainties.is_empty(), Code::NotReady)?;
        if analysis.kind == RequestKind::Bug && !analysis.contract_changes {
            return Ok(());
        }
        ensure(!request.decision_ids.is_empty(), Code::NotReady)?;
        for id in &request.decision_ids {
            let decision = required::<Decision>(ctx, &*self.context.store, id).await?.value;
            let is_approved = decision.status == DecisionStatus::Approved
                && decision.basis == self.context.basis(ctx, project, Some(of.request.object())).await?;
            ensure(is_approved, Code::NotReady)?;
        }
        Ok(())
    }

    /// Records the review as queued with the run, at the revision the actor saw.
    async fn queue_review(
        &self,
        ctx: &Ctx,
        asked: Asked<'_>,
        review: &Entry<Review>,
        run_id: &str,
        generation: &Value,
    ) -> Result<()> {
        let store = &*self.context.store;
        let latest = required::<Review>(ctx, store, &review.value.id).await?;
        ensure(latest.value.revision == asked.review_revision, Code::Conflict)?;
        ensure_review_admission(ctx, &self.context, asked.actor_id, &latest.value).await?;
        let queued = latest
            .object()
            .clone()
            .with("generation", generation)
            .with("status", "queued")
            .with("runId", run_id)
            .with("requestedFromRevision", asked.review_revision)
            .with("previousRevision", latest.value.revision)
            .with("assessment", Value::Null)
            .with("reason", Value::Null)
            .with("updatedAt", self.now());
        records::put::<Review>(ctx, store, queued, latest.value.revision).await.map(drop)
    }

    /// The profile a run of the factory loop works under, as a record keeps it: the product's active profile as stored under
    /// the active factory loop definition, or under the default settings without one (see [`loop_profile`]).
    async fn loop_profile_of(&self, ctx: &Ctx, project: &Project, product: &Object) -> Result<Object> {
        let settings = match project.factory_loop_definition_id.get().filter(|id| !id.is_empty()) {
            Some(id) => records::object(&self.context.store.require(ctx, Kind::FactoryLoopDefinitions, id).await?)?,
            None => json_object(&loop_settings(None)),
        };
        Ok(loop_profile(product, &settings))
    }

    /// The draft revision a baseline admitted now verifies when its commit has no definition, as the run keeps it.
    async fn admitted_draft(&self, ctx: &Ctx, project_id: &str) -> Result<Option<Object>> {
        let draft = stored::<FactoryDraft>(ctx, &*self.context.store, &factory_draft_id(project_id)).await?;
        Ok(draft.map(|draft| obj! { "revision" => draft.value.revision, "digest" => &draft.value.digest }))
    }
}

/// The run kind of a task.
pub(crate) fn run_kind(kind: TaskKind) -> RunKind {
    match kind {
        TaskKind::Analysis => RunKind::Analysis,
        TaskKind::Baseline => RunKind::Baseline,
        TaskKind::Change => RunKind::Change,
        TaskKind::Decision => RunKind::Decision,
        TaskKind::Ontology => RunKind::Ontology,
        TaskKind::Review => RunKind::Review,
    }
}

/// Orders runs by creation, the newest first.
fn newest_first(a: &&Entry<Run>, b: &&Entry<Run>) -> std::cmp::Ordering {
    b.value.created_at.total_cmp(&a.value.created_at)
}

/// Whether the run of the same work only waits for something that is gone. Project preparation without a request belongs to
/// one source version, and a request's work to one input revision, so a run that waits for a user on an older one can never
/// resume there, and a change that waits for its publication can never be published once its request's end asked it to stop;
/// one whose execution or termination is unconfirmed keeps blocking. One whose publication is unconfirmed is found by its
/// receipt (see [`supersede`](Runs::supersede)).
fn is_superseded(run: &Run, asked: Asked<'_>) -> bool {
    let is_unpublishable = run.status == RunStatus::AwaitingExternal && run.cancel_requested;
    if asked.review.is_some() || !(run.status == RunStatus::AwaitingUser || is_unpublishable) {
        return false;
    }
    match asked.request_id {
        Some(_) => asked.kind != TaskKind::Review && run.request_id.as_deref() != asked.request_id,
        None => run.source_sha != asked.source.branch_sha,
    }
}

/// The active run of the same work, which the caller is answered instead of a new one; other active work refuses it. A run
/// that waits for a scope review before the project's current evolution is not the same work any more.
fn active_work<'r>(
    existing: &[&'r Entry<Run>],
    asked: Asked<'_>,
    project: &Project,
) -> Result<Option<&'r Entry<Run>>> {
    let is_blocking = |run: &&&Entry<Run>| is_active(run.value.status) && !is_superseded(&run.value, asked);
    let Some(active) = existing.iter().find(is_blocking) else { return Ok(None) };
    let run = &active.value;
    ensure(run.request_id.as_deref() == asked.request_id, Code::NotReady)?;
    let review = asked.review.map(|review| &review.value);
    if asked.kind == TaskKind::Review {
        ensure(run.review_id.as_ref() == review.map(|review| &review.id), Code::NotReady)?;
    } else if let Some(review) = review {
        let follows = run.review_id.as_ref() == Some(&review.id) && run.review_revision == Some(review.revision);
        ensure(follows, Code::NotReady)?;
    }
    let is_before_evolution = run.status == RunStatus::AwaitingUser
        && run.stage == "scope_review"
        && named(&project.evolution_id).is_some()
        && run.evolution_id != project.evolution_id;
    Ok((!is_before_evolution).then_some(*active))
}

/// The allowance of a pattern review: it spans requests, so it runs on what the administrator gave it, not on a request's.
fn pattern_allowance(asked: Asked<'_>) -> Result<Option<Continued>> {
    let Some(review) = asked.review.filter(|review| review.value.kind == ReviewKind::Pattern) else {
        return Ok(None);
    };
    if asked.kind != TaskKind::Review {
        return Ok(None);
    }
    match (review.object().object("budget"), &review.value.budget) {
        (Some(record), Some(budget)) => {
            Ok(Some(Continued { record: record.clone(), limits: budget.limits.clone() }))
        }
        _ => fail(Code::InvalidInput),
    }
}

fn allowance_of(run: &Entry<Run>) -> Continued {
    Continued { record: allowance_record(run), limits: run_budget(&run.value).limits }
}

/// The run's allowance as a record keeps it: its own budget as stored, or the allowance it shares by its request or else by
/// its project, kind and source version, with its profile's limits as stored (see [`run_budget`]).
pub(crate) fn allowance_record(run: &Entry<Run>) -> Object {
    let own = run.object().object("budget").cloned();
    own.unwrap_or_else(|| {
        let limits = run.object().object("profile").map_or(&Value::Undefined, |profile| profile.member("limits"));
        obj! { "id" => run_budget(&run.value).id, "limits" => limits }
    })
}

/// The request's text for later work with its passed ticket review's items appended: the requester's or the review's
/// business meaning, never authority.
pub(crate) fn request_body(request: &WorkRequest, passed: Option<&TicketReview>) -> Value {
    match passed {
        Some(review) => request_with_review(&request.body, Some(&review.items)).into(),
        None => (&request.body).into(),
    }
}

/// The request's revision as a run fixes it.
pub(crate) fn request_revision(request: &Entry<WorkRequest>, body: Value) -> Object {
    obj! {
        "id" => &request.value.id,
        "title" => &request.value.title,
        "body" => body,
        "source" => request.object().member("source"),
    }
}

/// Fixes the review the work is, or the assessment that guides it.
fn fix_review(run: &mut Object, kind: TaskKind, review: &Entry<Review>) {
    let Review { id, revision, generation, assessment, .. } = &review.value;
    run.set("reviewId", id).set("reviewRevision", *revision).set("reviewGeneration", *generation);
    let record = review.object();
    if kind == TaskKind::Review {
        let next = if assessment.is_some() { generation + 1.0 } else { *generation };
        run.set("reviewSnapshot", record.member("evidence")).set("reviewGeneration", next);
    } else if record.truthy("assessment") {
        run.set("reviewGuidanceSnapshot", record.member("assessment"));
    }
}

/// Fixes the request's text and, for decision and code work, its analysis. A ticket review's items travel with the text of
/// later work: business meaning, never authority.
fn fix_request(run: &mut Object, kind: TaskKind, of: Option<&AskedRequest>) {
    let snapshot = of.map(|AskedRequest { request, passed }| {
        let passed = passed.as_ref().filter(|_| kind != TaskKind::Analysis);
        request_revision(request, request_body(&request.value, passed))
    });
    run.set("requestSnapshot", Value::or_null(snapshot));
    if matches!(kind, TaskKind::Change | TaskKind::Decision) {
        let analysis = of.map(|of| or_null(of.request.object().member("analysis")));
        run.set("analysisSnapshot", Value::or_null(analysis));
    }
}

/// The run with the accounting and results a new one starts without, in the order every new run keeps them.
pub(crate) fn without_results(run: Object, predecessor_id: Option<&str>) -> Object {
    let empty = Vec::<Value>::new;
    run.with("activeMs", 0)
        .with("rounds", 0)
        .with("activeSince", Value::Null)
        .with("cancelRequested", false)
        .with("predecessorId", Value::or_null(predecessor_id))
        .with("changes", empty())
        .with("checks", empty())
        .with("attempts", empty())
        .with("model", Value::Null)
        .with("toolVersion", Value::Null)
        .with("usage", Value::Null)
        .with("resultId", Value::Null)
}

/// Frozen decision revisions as a run keeps them.
fn frozen_records(frozen: &[FrozenDecision]) -> Value {
    frozen
        .iter()
        .map(|frozen| obj! { "id" => &frozen.id, "revision" => frozen.revision, "digest" => &frozen.digest })
        .collect()
}

/// A contract value as its JSON object.
pub(crate) fn json_object(value: &impl serde::Serialize) -> Object {
    match jsjson::to_value(value) {
        Ok(Value::Object(object)) => object,
        _ => Object::new(),
    }
}
