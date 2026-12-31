//! The factory canary.

use std::collections::HashSet;
use std::sync::Arc;

use base::{Error, Result};
use cstore::{
    Profile, Project, Pull, RemotePullState, Role, Run, WorkRequest, WorkRequestCanary,
    WorkRequestCanaryOutcome as Outcome, WorkRequestState,
};
use ctx::Ctx;
use domain::{Code, run_ended};
use jsjson::{Object, obj};
use observability_domain::{CANARY_BOUND_MS, canary_day, canary_passed, canary_request};
use platform::{Context, StateStore, ensure_active, source_credential};
use records::{Entry, listed, put, required, stored};
use requests::{CanaryInput, Requests, end_work};

/// The factory canary of the installation's canary project.
///
/// Once a UTC day it makes the fixed canary request, which goes the project's normal path under its limits and approvals.
/// It judges whether that request's work reached an open pull request whose registered checks passed within the bound, and
/// then ends the work and closes its pull requests without merging them, their branches deleted where the provider allows.
/// It never merges, writes to a tracker, decides, answers or approves anything.
pub struct Canary {
    context: Arc<Context>,
    requests: Arc<Requests>,
}

impl Canary {
    pub fn new(context: Arc<Context>, requests: Arc<Requests>) -> Canary {
        Canary { context, requests }
    }

    /// The canary's duty at a scheduled dispatcher pass: every canary of the project still running is judged, every judged
    /// one not yet cleaned up is cleaned up, and the day's request is made unless the day has one. A part that fails is
    /// left for the next pass and never stops the others or any other work. An installation without a canary project does
    /// nothing.
    pub async fn due(&self, ctx: &Ctx) -> Result<()> {
        let Some(project_id) = self.context.canary_project.as_deref() else { return Ok(()) };
        let now = self.context.now();
        let today = canary_day(now);
        let requests = self.listed::<WorkRequest>(ctx, project_id).await?;
        let canaries = || requests.iter().filter_map(|request| Some((request, request.canary.as_ref()?)));
        let mut failures = Vec::new();
        for (request, canary) in canaries() {
            failures.extend(self.settle(ctx, request, canary, now).await.err());
        }
        if !canaries().any(|(_, canary)| canary.day == today) {
            failures.extend(self.start(ctx, project_id, &today, now).await.err());
        }
        Error::join(failures).map_or(Ok(()), Err)
    }

    /// Judges the canary while it runs, and cleans up after it once it is judged.
    async fn settle(&self, ctx: &Ctx, request: &WorkRequest, canary: &WorkRequestCanary, now: i64) -> Result<()> {
        if canary.outcome == Outcome::Running {
            self.judge(ctx, request, canary, now).await?;
        }
        self.clean(ctx, &request.id).await
    }

    /// Makes the day's canary request under the project's current administrator; a project that is missing, not active or
    /// without an enabled administrator gets none.
    async fn start(&self, ctx: &Ctx, project_id: &str, day: &str, now: i64) -> Result<()> {
        let administrator = self.context.administrator(ctx, project_id).await?.ok_or(Code::NotReady)?;
        let text = canary_request(day);
        let input = CanaryInput {
            day: day.to_owned(),
            title: text.title,
            body: text.body,
            deadline: (now + CANARY_BOUND_MS) as f64,
        };
        self.requests.create_canary(ctx, &administrator.id, project_id, &input).await?;
        Ok(())
    }

    /// Records a running canary as passed once a pull request of its own runs passes it before its deadline (see
    /// [`canary_passed`]), and as failed once the deadline came without one. The judgment is made once and kept.
    async fn judge(&self, ctx: &Ctx, request: &WorkRequest, canary: &WorkRequestCanary, now: i64) -> Result<()> {
        let (outcome, action) = if now as f64 >= canary.deadline {
            (Outcome::Failed, "canary.failed")
        } else if self.has_passed(ctx, request).await? {
            (Outcome::Passed, "canary.passed")
        } else {
            return Ok(());
        };
        let actor = &self.actor(ctx, request).await?;
        let id = &request.id;
        let judged = self.context.write_once(ctx, actor, &request.project_id, action, id, |ctx| async move {
            let is_running = |canary: &WorkRequestCanary| canary.outcome == Outcome::Running;
            let judgment = obj! { "outcome" => outcome.as_str(), "judgedAt" => now };
            Ok(((), self.record(&ctx, id, is_running, judgment, now).await?))
        });
        judged.await.map(drop)
    }

    async fn has_passed(&self, ctx: &Ctx, request: &WorkRequest) -> Result<bool> {
        let store = self.store();
        let Some(project) = stored::<Project>(ctx, store, &request.project_id).await? else { return Ok(false) };
        let profile = stored::<Profile>(ctx, store, &project.value.profile_id).await?;
        let required_ci = profile.map(|profile| profile.value.required_ci).unwrap_or_default();
        let work = self.work(ctx, request).await?;
        Ok(work.pulls_of(&request.id).any(|pull| canary_passed(pull, &required_ci)))
    }

    /// Ends a judged canary's work and closes its pull requests: the request and those split or discovered from it are
    /// ended (see [`end_work`]), and once all their runs ended, every pull request they published is closed without merging.
    /// A merged one is left as it is. The cleanup is recorded only once every close succeeded; until then each pass reads
    /// the provider again and tries again.
    async fn clean(&self, ctx: &Ctx, id: &str) -> Result<()> {
        let Some(request) = self.current(ctx, id).await? else { return Ok(()) };
        let request = &request.value;
        let is_due = |canary: &WorkRequestCanary| canary.outcome != Outcome::Running && canary.cleaned_at.is_none();
        if !request.canary.as_ref().is_some_and(is_due) {
            return Ok(());
        }
        let context = &*self.context;
        let actor = &self.actor(ctx, request).await?;
        // The work is ended once; a later pass only waits for its runs to end.
        if !has_ended(request.state) {
            let ended = context.write_once(ctx, actor, &request.project_id, "canary.ended", id, |ctx| async move {
                let Some(current) = self.current(&ctx, id).await? else { return Ok(((), false)) };
                end_work(&ctx, context, &current.value).await?;
                Ok(((), !has_ended(current.value.state)))
            });
            ended.await?;
        }
        let work = self.work(ctx, request).await?;
        // A run still stopping may still publish: the pull requests are final once every run ended.
        if !work.runs.iter().all(|run| run_ended(run.status)) {
            return Ok(());
        }
        if !work.pulls.is_empty() {
            self.close_pulls(ctx, &request.project_id, actor, &work.pulls).await?;
        }
        let now = context.now();
        let cleaned = context.write_once(ctx, actor, &request.project_id, "canary.cleaned", id, |ctx| async move {
            let is_left = |canary: &WorkRequestCanary| canary.cleaned_at.is_none();
            Ok(((), self.record(&ctx, id, is_left, obj! { "cleanedAt" => now }, now).await?))
        });
        cleaned.await.map(drop)
    }

    /// Closes each pull request that is not merged through the project's connection. Right before each write the actor must
    /// still administer the project, and the project must still be active: a paused project gets no automatic external
    /// change.
    async fn close_pulls(&self, ctx: &Ctx, project_id: &str, actor_id: &str, pulls: &[Pull]) -> Result<()> {
        let context = &*self.context;
        let source = context.source.as_ref().ok_or(Code::NotReady)?;
        let project = required::<Project>(ctx, self.store(), project_id).await?.value;
        let connection = &project.connection;
        let credential = context.store.secret(ctx, project_id, &connection.credential_id).await?;
        let credential = source_credential(credential);
        let authority = |ctx: Ctx| async move {
            ensure_active(&context.project(&ctx, actor_id, project_id, Role::Admin).await?)
        };
        let mut failures = Vec::new();
        for pull in pulls.iter().filter(|pull| pull.remote.state != RemotePullState::Merged) {
            failures.extend(source.close_pull(ctx, connection, &credential, &pull.remote, &authority).await.err());
        }
        Error::join(failures).map_or(Ok(()), Err)
    }

    /// The runs and pull requests of the canary request and of the requests split or discovered from it.
    async fn work(&self, ctx: &Ctx, request: &WorkRequest) -> Result<CanaryWork> {
        let is_part = |other: &WorkRequest| other.parent_id.as_deref() == Some(request.id.as_str());
        let requests = self.listed::<WorkRequest>(ctx, &request.project_id).await?;
        let mut parts: HashSet<&str> =
            requests.iter().filter(|other| is_part(other)).map(|part| part.id.as_str()).collect();
        parts.insert(&request.id);
        let mut runs = self.listed::<Run>(ctx, &request.project_id).await?;
        runs.retain(|run| run.request_id.as_deref().is_some_and(|id| parts.contains(id)));
        let mut pulls = self.listed::<Pull>(ctx, &request.project_id).await?;
        pulls.retain(|pull| runs.iter().any(|run| run.id == pull.run_id));
        Ok(CanaryWork { runs, pulls })
    }

    /// Whom the canary's writes are recorded as: the project's current administrator, or else the canary's requester,
    /// while still enabled.
    async fn actor(&self, ctx: &Ctx, request: &WorkRequest) -> Result<String> {
        let administrator = self.context.administrator(ctx, &request.project_id).await?;
        Ok(administrator.map_or_else(|| request.initiator_id.clone(), |administrator| administrator.id))
    }

    async fn current(&self, ctx: &Ctx, id: &str) -> Result<Option<Entry<WorkRequest>>> {
        stored(ctx, self.store(), id).await
    }

    /// Stores the request with these members of its canary changed while the canary is still as `is_due` wants it, and
    /// answers whether it was.
    async fn record(
        &self,
        ctx: &Ctx,
        id: &str,
        is_due: impl Fn(&WorkRequestCanary) -> bool,
        members: Object,
        now: i64,
    ) -> Result<bool> {
        let Some(request) = self.current(ctx, id).await? else { return Ok(false) };
        if !request.value.canary.as_ref().is_some_and(is_due) {
            return Ok(false);
        }
        let mut canary = request.object().object("canary").cloned().unwrap_or_default();
        canary.extend(members);
        let record = request.object().clone().with("canary", canary).with("updatedAt", now);
        put::<WorkRequest>(ctx, self.store(), record, request.value.revision).await?;
        Ok(true)
    }

    async fn listed<T: cstore::Document>(&self, ctx: &Ctx, project_id: &str) -> Result<Vec<T>> {
        let entries = listed::<T>(ctx, self.store(), Some(project_id)).await?;
        Ok(entries.into_iter().map(|entry| entry.value).collect())
    }

    fn store(&self) -> &dyn StateStore {
        &*self.context.store
    }
}

struct CanaryWork {
    runs: Vec<Run>,
    pulls: Vec<Pull>,
}

impl CanaryWork {
    /// The pull requests the request's own runs published.
    fn pulls_of(&self, request_id: &str) -> impl Iterator<Item = &Pull> {
        let own = |pull: &&Pull| {
            self.runs.iter().any(|run| run.id == pull.run_id && run.request_id.as_deref() == Some(request_id))
        };
        self.pulls.iter().filter(own)
    }
}

fn has_ended(state: WorkRequestState) -> bool {
    matches!(state, WorkRequestState::Cancelled | WorkRequestState::NoChange | WorkRequestState::Done)
}
