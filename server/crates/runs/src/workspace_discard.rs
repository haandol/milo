//! The removal of the cached workspaces of requests that ended.

use std::collections::HashMap;

use base::Result;
use cstore::{
    Project, Pull, RemotePullState, Run, RunKind, RunStatus, WorkRequest, WorkRequestState,
    WorkRequestWorkspaceDiscard, WorkspaceCacheUseState,
};
use ctx::Ctx;
use domain::{Code, FACTORY_HOOK_TIMEOUT_MS, code_of};
use jsjson::{Object, Value, obj};
use platform::Context;
use ports::{Runner, Unsupported, WorkspaceOwner};
use pull_tasks::StoredHook;
use records::{Entry, listed, put, required};
use rules::budget::allowance_used_up;
use store::atomic;
use tokio::sync::OnceCell;

use crate::support::named;
use crate::{is_active, values};

/// How many removals that could not be confirmed are tried in all.
const DISCARD_ATTEMPTS: f64 = 3.0;

/// Removes the cached workspace of every request that ended — merged, closed, cancelled or finally failed — and whose rounds
/// used one, once no work of the request may still use it. The removal runs the latest code work's adopted `before_remove` hook
/// first, with the language tools the workspace was made with.
///
/// A removal that cannot be confirmed is tried again in a later pass, at most three times in all; one the runner refuses as not
/// ready (no free runtime session, the runtime not ready, or the removal still running) waits for a later pass without
/// counting. Each attempt is recorded on the request with the hook's result, redacted and truncated. A pass waits only once
/// for a runtime that does not answer: it leaves the other removals to a later one.
///
/// A reopened ticket becomes a new request and session, so the cache is never reused either way; a reopened pull request
/// continues the same request, so work that used a cache after the recorded removal starts its removal over. Without a runner
/// that removes workspaces nothing happens.
pub async fn discard_ended_workspaces(ctx: &Ctx, context: &Context) -> Result<()> {
    let Some(runner) = context.runner.as_deref() else { return Ok(()) };
    let store = &*context.store;
    for project in listed::<Project>(ctx, store, None).await? {
        let project = ProjectWorkspaces {
            context,
            runner,
            project_id: &project.value.id,
            runs: listed(ctx, store, Some(&project.value.id)).await?,
            pulls: OnceCell::new(),
        };
        if !project.discard_ended(ctx).await? {
            return Ok(());
        }
    }
    Ok(())
}

/// The cached workspaces of one project's requests.
struct ProjectWorkspaces<'a> {
    context: &'a Context,
    runner: &'a dyn Runner,
    project_id: &'a str,
    runs: Vec<Entry<Run>>,
    /// Read only for a request whose own state does not already say it ended.
    pulls: OnceCell<Vec<Entry<Pull>>>,
}

impl ProjectWorkspaces<'_> {
    /// Answers false when the pass tries no other removal.
    async fn discard_ended(&self, ctx: &Ctx) -> Result<bool> {
        let mut by_request: HashMap<&str, Vec<&Entry<Run>>> = HashMap::new();
        for run in &self.runs {
            if let Some(request_id) = named(&run.value.request_id) {
                by_request.entry(request_id).or_default().push(run);
            }
        }
        for request in listed::<WorkRequest>(ctx, &*self.context.store, Some(self.project_id)).await? {
            let own = by_request.get(&*request.value.id).map(Vec::as_slice).unwrap_or_default();
            if self.is_removal_due(ctx, &request.value, own).await?
                && !self.discard(ctx, &request.value, own).await?
            {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Whether a removal of the request's workspace is due now.
    async fn is_removal_due(&self, ctx: &Ctx, request: &WorkRequest, own: &[&Entry<Run>]) -> Result<bool> {
        let recorded = standing_removal(request, own);
        if recorded.is_some_and(|removal| removal.discarded.is_some() || removal.attempts >= DISCARD_ATTEMPTS) {
            return Ok(false);
        }
        let is_cached = own.iter().any(|run| uses_cache(&run.value));
        let is_in_use = own.iter().any(|run| is_active(run.value.status));
        Ok(is_cached && !is_in_use && self.has_ended(ctx, request, own).await?)
    }

    /// Whether the request ended: cancelled or done, its pull request merged or closed, or its latest code work failed with an
    /// allowance — rounds or active time — that leaves nothing to resume it with.
    async fn has_ended(&self, ctx: &Ctx, request: &WorkRequest, own: &[&Entry<Run>]) -> Result<bool> {
        use WorkRequestState::{Cancelled, Done, NoChange};
        if matches!(request.state, Cancelled | NoChange | Done) {
            return Ok(true);
        }
        if let Some(latest) = latest_change(own).filter(|latest| latest.value.status == RunStatus::Failed) {
            // Usage that is not on record ends nothing.
            let now = self.context.now() as f64;
            let has_nothing_left = || allowance_used_up(values(&self.runs), &latest.value, now).unwrap_or(false);
            if latest.value.stage == "budget_exhausted" || has_nothing_left() {
                return Ok(true);
            }
        }
        let read = || listed::<Pull>(ctx, &*self.context.store, Some(self.project_id));
        let pulls = self.pulls.get_or_try_init(read).await?;
        let is_own = |pull: &&Entry<Pull>| own.iter().any(|run| run.value.id == pull.value.run_id);
        let states: Vec<_> = pulls.iter().filter(is_own).map(|pull| pull.value.remote.state).collect();
        let is_merged = states.contains(&RemotePullState::Merged);
        let is_closed = !states.is_empty() && states.iter().all(|state| *state == RemotePullState::Closed);
        Ok(is_merged || is_closed)
    }

    /// Removes the request's workspace once and records the attempt. Answers false when the pass tries no other removal: the
    /// runner cannot remove workspaces at all, or the runtime did not answer.
    async fn discard(&self, ctx: &Ctx, request: &WorkRequest, own: &[&Entry<Run>]) -> Result<bool> {
        let owner = WorkspaceOwner { project_id: self.project_id.to_owned(), request_id: request.id.clone() };
        let store = &*self.context.store;
        let removal = latest_change(own).and_then(removal_hook);
        let mut goes_on = true;
        let (discarded, hook) = match self.runner.discard_workspace(ctx, &owner, removal).await {
            // The hook's output is repository output, kept only redacted and truncated.
            Ok(removed) => {
                let hook = match &removed.hook {
                    Some(hook) => StoredHook::of(ctx, store, self.project_id, hook).await?,
                    None => None,
                };
                (Some(removed.discarded), hook)
            }
            Err(error) if error.has::<Unsupported>() => return Ok(false),
            Err(error) if code_of(&error) == Code::NotReady => return Ok(true),
            // Any other failure is not confirmed; a later pass tries again within the attempts.
            Err(error) => {
                goes_on = code_of(&error) != Code::ProviderUnavailable;
                (None, None)
            }
        };
        let hook = &hook.map(|hook| hook.record());
        let recording = atomic(store, ctx, |ctx| async move {
            let current = required::<WorkRequest>(&ctx, store, &request.id).await?;
            // An overlapping pass may have recorded its own removal meanwhile: that one counts too, and what it confirmed stays
            // confirmed. The runtime tells one of them what it removed, and the other that nothing is left.
            let earlier = standing_removal(&current.value, own);
            let is_confirmed = earlier.is_some_and(|removal| removal.discarded.is_some());
            let removal = match current.object().object("workspaceDiscard") {
                Some(confirmed) if is_confirmed && discarded != Some(true) => confirmed.clone(),
                _ => obj! {
                    "attempts" => 0,
                    "at" => self.context.now(),
                    "discarded" => Value::or_null(discarded),
                    "hook" => Value::or_null(hook.clone()),
                },
            };
            let removal = removal.with("attempts", earlier.map_or(0.0, |removal| removal.attempts) + 1.0);
            let recorded = current.object().clone().with("workspaceDiscard", removal);
            put::<WorkRequest>(&ctx, store, recorded, current.value.revision).await.map(drop)
        });
        recording.await?;
        Ok(goes_on)
    }
}

/// The removal recorded on the request, unless work used a cached workspace after it, which starts the removal over.
fn standing_removal<'a>(request: &'a WorkRequest, own: &[&Entry<Run>]) -> Option<&'a WorkRequestWorkspaceDiscard> {
    let went_on = |at: f64| own.iter().any(|run| run.value.updated_at > at && uses_cache(&run.value));
    request.workspace_discard.get().filter(|removal| !went_on(removal.at))
}

/// The `before_remove` hook the run's adopted profile names, with its timeout and the language tools the workspace was made
/// with; None when it names none.
fn removal_hook(latest: &Entry<Run>) -> Option<Object> {
    let hooks = latest.value.profile.factory.as_ref()?.hooks.as_ref()?;
    let script = named(&hooks.before_remove)?;
    let timeout_ms = hooks.timeout_ms.unwrap_or(FACTORY_HOOK_TIMEOUT_MS.default as f64);
    let mut hook = obj! { "script" => script, "timeoutMs" => timeout_ms };
    let factory = latest.object().object("profile").and_then(|profile| profile.object("factory"));
    if let Some(tools) = factory.and_then(|factory| factory.object("tools")) {
        hook.set("tools", tools);
    }
    Some(hook)
}

/// The request's newest code work, the first of those created last.
fn latest_change<'a>(own: &[&'a Entry<Run>]) -> Option<&'a Entry<Run>> {
    let changes = own.iter().copied().filter(|run| run.value.kind == RunKind::Change);
    changes.reduce(|latest, run| if run.value.created_at > latest.value.created_at { run } else { latest })
}

/// Whether any round of the run worked in a cached workspace.
fn uses_cache(run: &Run) -> bool {
    let mut uses = run.attempts.iter().filter_map(|attempt| attempt.workspace.as_ref());
    uses.any(|used| used.state != WorkspaceCacheUseState::Off)
}
