//! The periods of a project's pattern reviews.

use std::sync::{Arc, Mutex, PoisonError};

use base::Result;
use cstore::{
    PatternPeriod, PatternPeriodOutcome, PatternPeriodTrigger, Project, ProjectStatus, Review, Role, Run, RunKind,
    WorkRequest, WorkRequestState,
};
use ctx::Ctx;
use domain::run_ended;
use factory_loop_domain::{active_schedule, loop_settings};
use js::sort_utf16;
use jsjson::{Value, arr, obj};
use loop_evolutions::{Evolutions, PatternFindings, PatternGroup, excluded_finding_object, pattern_review_id};
use loop_records::{active_definition, improvement_progress};
use platform::{Context, ensure_active, hash};
use records::input::strict_object;
use records::{Entry, listed, put, required, stored, unique};
use rules::improvement::review_due;
use store::atomic;

use crate::Improvements;
use crate::recurrences::recurrences;

/// How often at most the schedule is checked; a slot runs at the first check after it.
const CHECK_MS: i64 = 60_000;

/// The pattern review on an administrator's schedule, or started by an administrator at once.
///
/// Each period records the time since the previous one: the requests whose work ended in it, how their findings were
/// evaluated, and what came of it. Every recurring cause goes into one pattern review under the period's allowance and the
/// administrator's authority, so a period yields at most one improvement batch. With no recurring cause, or while an
/// earlier improvement is still in progress, no pattern review starts and the findings carry over.
pub struct PatternPeriods {
    pub(crate) context: Arc<Context>,
    pub(crate) evolutions: Arc<Evolutions>,
    improvements: Arc<Improvements>,
    /// When this process last checked the schedule; never at first, so the first control pass checks it.
    checked_at: Mutex<Option<i64>>,
}

/// A period to open.
struct Opening<'a> {
    project: &'a Project,
    last: Option<&'a PatternPeriod>,
    /// When it ends: a slot of the schedule, or when an administrator started it.
    slot: f64,
    /// The administrator who started it; None for a scheduled one.
    started_by: Option<&'a str>,
}

impl PatternPeriods {
    pub fn new(
        context: Arc<Context>,
        evolutions: Arc<Evolutions>,
        improvements: Arc<Improvements>,
    ) -> PatternPeriods {
        PatternPeriods { context, evolutions, improvements, checked_at: Mutex::default() }
    }

    /// Sets when this process last checked the schedule, for tests.
    #[doc(hidden)]
    pub fn set_checked_at(&self, at: Option<i64>) {
        *self.checked_at.lock().unwrap_or_else(PoisonError::into_inner) = at;
    }

    /// An administrator starts a pattern review now, apart from the schedule; answers its period. The input is an empty
    /// object, or nothing for a request without a body.
    ///
    /// A period that ends now opens and evaluates the requests that ended since the previous period, exactly like a scheduled
    /// one, under the active factory loop definition's allowance. While a period still evaluates, that one is answered
    /// instead of a second one.
    pub async fn start(
        &self,
        ctx: &Ctx,
        actor_id: &str,
        project_id: &str,
        input: &Value,
    ) -> Result<Entry<PatternPeriod>> {
        if !input.is_nullish() {
            strict_object(input, &[])?;
        }
        let context = &*self.context;
        let project = context.project(ctx, actor_id, project_id, Role::Admin).await?;
        ensure_active(&project)?;
        let last = self.latest(ctx, project_id).await?;
        if let Some(last) = last.as_ref().filter(|last| is_evaluating(&last.value)) {
            return Ok(last.clone());
        }
        let last = last.as_ref().map(|last| &last.value);
        // Periods never overlap, whatever the clock did since the previous one.
        let slot = js::max(context.now() as f64, last.map_or(1.0, |last| last.to + 1.0));
        let id = self.open(ctx, Opening { project: &project, last, slot, started_by: Some(actor_id) }).await?;
        required(ctx, &*context.store, &id).await
    }

    /// The recorded periods of a viewer's project, the newest first.
    pub async fn list(&self, ctx: &Ctx, actor_id: &str, project_id: &str) -> Result<Vec<Entry<PatternPeriod>>> {
        self.context.project(ctx, actor_id, project_id, Role::Viewer).await?;
        let mut periods = listed::<PatternPeriod>(ctx, &*self.context.store, Some(project_id)).await?;
        periods.sort_by(|a, b| b.value.to.total_cmp(&a.value.to));
        Ok(periods)
    }

    /// Advances every project's pattern review, on each control pass.
    ///
    /// A finished pattern review's proposals open their batch and a period that still evaluates continues at every pass;
    /// whether a new slot is due is checked at most once a minute, and a new slot opens only after the previous period
    /// ended. In every project, a paused or disconnected one too, a comparison claim that outlived its lifetime is let go
    /// first. A project's failure is left for the next pass: a slot is recorded only once it was handled.
    pub async fn due(&self, ctx: &Ctx) -> Result<()> {
        let now = self.context.now();
        let checks_slots = self.checks_slots(now);
        for project in listed::<Project>(ctx, &*self.context.store, None).await? {
            let project = &project.value;
            let _ = self.improvements.release_outlived_claims(ctx, &project.id).await;
            if project.status != ProjectStatus::Active {
                continue;
            }
            // This is the one place that starts batches.
            let _ = self.improvements.start_pending(ctx, &project.id).await;
            let _ = self.advance(ctx, project, checks_slots.then_some(now)).await;
        }
        Ok(())
    }

    /// Whether this pass checks the schedule, which it then records.
    fn checks_slots(&self, now: i64) -> bool {
        let mut checked_at = self.checked_at.lock().unwrap_or_else(PoisonError::into_inner);
        let is_due = checked_at.is_none_or(|at| now - at >= CHECK_MS);
        if is_due {
            *checked_at = Some(now);
        }
        is_due
    }

    /// Continues the project's evaluating period, or opens the one that is due at `now`; None leaves the schedule alone.
    async fn advance(&self, ctx: &Ctx, project: &Project, now: Option<i64>) -> Result<()> {
        let last = self.latest(ctx, &project.id).await?;
        if let Some(last) = last.as_ref().filter(|last| is_evaluating(&last.value)) {
            return self.finish(ctx, project, last).await;
        }
        let Some(now) = now else { return Ok(()) };
        let definition = active_definition(ctx, &*self.context.store, project).await?;
        let schedule = active_schedule(project, definition.as_ref().map(|definition| &definition.value));
        let Some(schedule) = schedule else { return Ok(()) };
        let last = last.as_ref().map(|last| &last.value);
        if let Some(slot) = review_due(&schedule, last.map(|last| last.to as i64), now)? {
            self.open(ctx, Opening { project, last, slot: slot as f64, started_by: None }).await?;
        }
        Ok(())
    }

    /// The period that ended last, which a new one starts from.
    async fn latest(&self, ctx: &Ctx, project_id: &str) -> Result<Option<Entry<PatternPeriod>>> {
        let periods = listed::<PatternPeriod>(ctx, &*self.context.store, Some(project_id)).await?;
        Ok(periods
            .into_iter()
            .reduce(|latest, period| if period.value.to > latest.value.to { period } else { latest }))
    }

    /// Opens the period and answers its id. Every ended request whose review has not run yet is reviewed now, under the
    /// administrator's authority, so that the period evaluates all of them; with none to run it ends at once.
    async fn open(&self, ctx: &Ctx, opening: Opening<'_>) -> Result<String> {
        let Opening { project, last, slot, started_by } = opening;
        let context = &*self.context;
        let store = &*context.store;
        let project_id = project.id.as_str();
        let from = last.map(|last| last.to);
        let request_ids = &self.ended_requests(ctx, project_id, from, slot).await?;
        let administrator = match started_by {
            Some(id) => Some(id.to_owned()),
            None => context.administrator(ctx, project_id).await?.map(|user| user.id),
        };
        let actor_id = administrator.as_deref().unwrap_or("system");
        let mut identity = obj! { "patternPeriod" => project_id, "slot" => slot };
        let trigger = match started_by {
            Some(_) => PatternPeriodTrigger::Administrator,
            None => PatternPeriodTrigger::Schedule,
        };
        if trigger == PatternPeriodTrigger::Administrator {
            identity.set("trigger", trigger.as_str());
        }
        let mut id = hash(identity);
        id.truncate(36);
        let id = &id;
        let opened = atomic(store, ctx, |ctx| async move {
            let ctx = &ctx;
            if let Some(existing) = stored::<PatternPeriod>(ctx, store, id).await? {
                return Ok(existing);
            }
            let record = context
                .entity(project_id, id)
                .object()
                .with("trigger", trigger.as_str())
                .with("from", Value::or_null(from))
                .with("to", slot)
                .with("requestIds", request_ids.as_slice())
                .with("outcome", PatternPeriodOutcome::Evaluating.as_str())
                .with("evaluated", arr![])
                .with("unevaluated", arr![])
                .with("reviewId", Value::Null);
            let period = put::<PatternPeriod>(ctx, store, record, 0.0).await?;
            store.audit(ctx, project_id, actor_id, "pattern.period_opened", id, context.now())?;
            Ok(period)
        });
        let period = opened.await?;
        self.finish(ctx, project, &period).await?;
        Ok(id.clone())
    }

    /// Ends an evaluating period once none of its reviews is still waiting or running.
    ///
    /// Its ended requests are evaluated even while an earlier improvement is open, so that their findings carry over; only a
    /// new pattern review waits. Recurring causes then start one pattern review under the period's allowance. Otherwise no
    /// model is called and the period records why: nothing to evaluate only when no request ended and no earlier finding
    /// carries over.
    async fn finish(&self, ctx: &Ctx, project: &Project, period: &Entry<PatternPeriod>) -> Result<()> {
        let context = &*self.context;
        let store = &*context.store;
        let project_id = project.id.as_str();
        let id = period.value.id.as_str();
        let administrator = context.administrator(ctx, project_id).await?.map(|user| user.id);
        let mut findings = PatternFindings::default();
        let mut is_improving = false;
        if let Some(administrator) = &administrator {
            if self.evaluate(ctx, administrator, project_id, period).await? {
                return Ok(());
            }
            is_improving = improvement_progress(ctx, store, project_id).await?.open.is_some();
            findings = self.evolutions.pattern_findings(ctx, administrator, project_id).await?;
        }
        let mut outcome = if period.value.request_ids.is_empty() && findings.groups.is_empty() {
            PatternPeriodOutcome::Nothing
        } else {
            PatternPeriodOutcome::Collected
        };
        let mut review_id = None;
        if let Some(administrator) = &administrator {
            if is_improving {
                outcome = PatternPeriodOutcome::Waiting;
            } else if let Some(run) = self.review_causes(ctx, administrator, project, findings.groups).await? {
                outcome = PatternPeriodOutcome::Started;
                review_id = run.value.review_id;
            }
        }
        let recurrences = &recurrences(ctx, context, project_id).await?;
        let evaluation_reviews = &self.evaluation_reviews(ctx, project_id, id).await?;
        // What the pattern left out of the period's own requests, judged before its review started.
        let excluded =
            findings.excluded.iter().filter(|finding| period.value.request_ids.contains(&finding.request_id));
        let excluded = &excluded.map(excluded_finding_object).collect::<Value>();
        let review_id = &Value::or_null(review_id);
        let actor_id = administrator.as_deref().unwrap_or("system");
        let recorded = atomic(store, ctx, |ctx| async move {
            let ctx = &ctx;
            let current = required::<PatternPeriod>(ctx, store, id).await?;
            if !is_evaluating(&current.value) {
                return Ok(());
            }
            let now = context.now();
            let record = current
                .object()
                .clone()
                .with("outcome", outcome.as_str())
                .with("reviewId", review_id)
                .with("recurrences", recurrences)
                .with("evaluationReviews", evaluation_reviews)
                .with("excluded", excluded)
                .with("updatedAt", now);
            put::<PatternPeriod>(ctx, store, record, current.value.revision).await?;
            store.audit(ctx, project_id, actor_id, "pattern.period_recorded", id, now)
        });
        recorded.await
    }

    /// Starts one pattern review of every cause that recurred, so that the period yields one batch; None when none did, or
    /// when the same findings were reviewed already and wait for more evidence.
    ///
    /// It runs under the active factory loop definition's allowance, or the default one without a definition.
    async fn review_causes(
        &self,
        ctx: &Ctx,
        administrator_id: &str,
        project: &Project,
        mut causes: Vec<PatternGroup>,
    ) -> Result<Option<Entry<Run>>> {
        let store = &*self.context.store;
        let definition = active_definition(ctx, store, project).await?;
        let settings = loop_settings(definition.as_ref().map(|definition| &definition.value));
        causes.retain(PatternGroup::is_ready);
        if causes.is_empty() {
            return Ok(None);
        }
        let review_id = pattern_review_id(&project.id, &causes);
        if stored::<Review>(ctx, store, &review_id).await?.is_some() {
            return Ok(None);
        }
        let minutes = js::max(1.0, (settings.limits.active_ms / 60_000.0 + 0.5).floor());
        let allowance = obj! { "activeMinutes" => minutes }.into();
        self.evolutions.start_pattern(ctx, administrator_id, &project.id, &allowance).await.map(Some)
    }

    /// The requests whose work ended within the period, after `from` and up to `to`: their latest change ended, or the
    /// request itself did. In UTF-16 order.
    async fn ended_requests(&self, ctx: &Ctx, project_id: &str, from: Option<f64>, to: f64) -> Result<Vec<String>> {
        let store = &*self.context.store;
        let is_within = |at: f64| from.is_none_or(|from| at > from) && at <= to;
        let runs = listed::<Run>(ctx, store, Some(project_id)).await?;
        let of_changes = runs.iter().map(|run| &run.value).filter_map(|run| {
            let is_ended_change = run.kind == RunKind::Change
                && run.benchmark.is_none()
                && run_ended(run.status)
                && is_within(run.updated_at);
            run.request_id.clone().filter(|id| is_ended_change && !id.is_empty())
        });
        let requests = listed::<WorkRequest>(ctx, store, Some(project_id)).await?;
        let ended = requests.iter().map(|request| &request.value).filter(|request| {
            let is_ended = matches!(
                request.state,
                WorkRequestState::Cancelled | WorkRequestState::NoChange | WorkRequestState::Done
            );
            is_ended && is_within(request.updated_at)
        });
        let mut ids = unique(of_changes.chain(ended.map(|request| request.id.clone())));
        sort_utf16(&mut ids);
        Ok(ids)
    }
}

fn is_evaluating(period: &PatternPeriod) -> bool {
    period.outcome == PatternPeriodOutcome::Evaluating
}
