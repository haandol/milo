//! What a pass records on a pull request.

use base::Result;
use cstore::{Profile, Project, Pull, PullState, Run, User};
use ctx::Ctx;
use delivery::{FLAKY_LEFT, is_left_flaky, pull_work_reason, pull_work_stops};
use jsjson::{Object, Value, obj};
use records::{Entry, put, required};
use store::atomic;

use crate::checks::{failing_required, is_behind};
use crate::landing::Landing;

/// How many heads a pull request keeps in each of its lists of heads, the latest ones.
const HEADS_KEPT: usize = 20;

/// What landing leaves undone for a head.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Undone {
    /// The integration of the moved target.
    Integration,
    /// The repair of failing required CI.
    CiRepair,
}

/// Why something is left undone for a head, as its pull request records it.
struct Mark<'a> {
    head: &'a str,
    state: PullState,
    reason: &'a str,
}

impl Undone {
    /// The member of a pull request's record that says why.
    fn member(self) -> &'static str {
        match self {
            Undone::Integration => "landing",
            Undone::CiRepair => "ciRepair",
        }
    }

    fn mark(self, pull: &Pull) -> Option<Mark<'_>> {
        match self {
            Undone::Integration => {
                let mark = pull.landing.get()?;
                Some(Mark { head: &mark.head_sha, state: mark.state, reason: &mark.reason })
            }
            Undone::CiRepair => {
                let mark = pull.ci_repair.get()?;
                Some(Mark { head: &mark.head_sha, state: mark.state, reason: &mark.reason })
            }
        }
    }

    /// The state recorded for the pull request's current head.
    pub(crate) fn state_on_head(self, pull: &Pull) -> Option<PullState> {
        self.mark(pull).filter(|mark| mark.head == pull.remote.head_sha).map(|mark| mark.state)
    }

    fn is_paused(self, pull: &Pull) -> bool {
        self.mark(pull).is_some_and(|mark| mark.state == PullState::Paused)
    }
}

impl Landing {
    /// Stores the changed record of the pull request.
    async fn update(&self, ctx: &Ctx, current: &Entry<Pull>, record: Object) -> Result<Entry<Pull>> {
        let record = record.with("updatedAt", self.context.now());
        put(ctx, &*self.context.store, record, current.value.revision).await
    }

    /// Records why the head `pull` was judged on keeps something undone, while that head is still the recorded one. A head
    /// that moved meanwhile, such as by a person's push that a refused publication read back, is not the one judged:
    /// nothing is recorded for it, and the next pass judges it by its own state.
    pub(crate) async fn mark(
        &self,
        ctx: &Ctx,
        pull: &Entry<Pull>,
        undone: Undone,
        state: PullState,
        reason: &str,
    ) -> Result<()> {
        let head = &pull.value.remote.head_sha;
        // The first reason of a state stands, but why work is paused and that the failing CI is flaky follow what holds now.
        let is_followed =
            |mark: &Mark<'_>| state == PullState::Paused || [mark.reason, reason].contains(&FLAKY_LEFT);
        let is_recorded = undone.mark(&pull.value).is_some_and(|mark| {
            mark.head == head && mark.state == state && (mark.reason == reason || !is_followed(&mark))
        });
        if is_recorded {
            return Ok(());
        }
        let store = &*self.context.store;
        let transaction = atomic(store, ctx, |ctx| async move {
            let current = required::<Pull>(&ctx, store, &pull.value.id).await?;
            if current.value.remote.head_sha == *head {
                let mark = obj! { "headSha" => head, "state" => state.as_str(), "reason" => reason };
                self.update(&ctx, &current, current.object().clone().with(undone.member(), mark)).await?;
            }
            Ok(())
        });
        transaction.await
    }

    /// Whether the pull request's request does not stand behind its change now; the reason is then recorded as paused on
    /// what landing leaves undone for the head.
    pub(crate) async fn pause_while_stopped(&self, ctx: &Ctx, pull: &Entry<Pull>) -> Result<bool> {
        let store = &*self.context.store;
        let delivered = required::<Run>(ctx, store, &pull.value.run_id).await?.value;
        let stops = pull_work_stops(ctx, store, &*self.tickets, &delivered, false).await?;
        if stops.is_empty() {
            return Ok(false);
        }
        let project = required::<Project>(ctx, store, &pull.value.project_id).await?.value;
        let profile = required::<Profile>(ctx, store, &project.profile_id).await?.value;
        self.pause(ctx, pull, &profile, pull_work_reason(&stops)).await?;
        Ok(true)
    }

    /// Records the reason as paused for the head's failing required CI, or clears it once that CI no longer fails, and for
    /// its integration of a moved target. A Milo commit
    /// whose outcome is still unclear keeps showing that: it is read back whether landing is paused or not.
    pub(crate) async fn pause(&self, ctx: &Ctx, pull: &Entry<Pull>, profile: &Profile, reason: &str) -> Result<()> {
        let value = &pull.value;
        let has_failing_ci = !failing_required(profile, &value.remote).is_empty();
        let pending = [(Undone::CiRepair, has_failing_ci), (Undone::Integration, is_behind(&value.remote))];
        for (undone, is_pending) in pending {
            if is_pending && undone.state_on_head(value) != Some(PullState::OutcomeUnknown) {
                self.mark(ctx, pull, undone, PullState::Paused, reason).await?;
            }
        }
        // Failing CI that passed meanwhile is nothing that waits for the request.
        if has_failing_ci { Ok(()) } else { self.unmark(ctx, pull, |pull| Undone::CiRepair.is_paused(pull)).await }
    }

    /// Clears what an earlier pass paused, now that the request stands behind the change again. Answers the pull request as
    /// it is then; None when nothing was paused.
    pub(crate) async fn unpause(&self, ctx: &Ctx, pull: &Entry<Pull>) -> Result<Option<Entry<Pull>>> {
        let all = [Undone::CiRepair, Undone::Integration];
        if !all.iter().any(|undone| undone.is_paused(&pull.value)) {
            return Ok(None);
        }
        let store = &*self.context.store;
        let transaction = atomic(store, ctx, |ctx| async move {
            let current = required::<Pull>(&ctx, store, &pull.value.id).await?;
            let mut record = current.object().clone();
            for undone in all {
                let kept = match record.member(undone.member()) {
                    mark if mark.is_undefined() || undone.is_paused(&current.value) => Value::Null,
                    mark => mark.clone(),
                };
                record.set(undone.member(), kept);
            }
            self.update(&ctx, &current, record).await
        });
        transaction.await.map(Some)
    }

    /// Clears that every failing required CI of the head was flaky, once that no longer holds; any other reason stays.
    pub(crate) async fn unmark_flaky(&self, ctx: &Ctx, pull: &Entry<Pull>) -> Result<()> {
        self.unmark(ctx, pull, is_left_flaky).await
    }

    /// Clears why failing required CI is left undone while that is the reason `is_over` names.
    async fn unmark(&self, ctx: &Ctx, pull: &Entry<Pull>, is_over: fn(&Pull) -> bool) -> Result<()> {
        if !is_over(&pull.value) {
            return Ok(());
        }
        let store = &*self.context.store;
        let transaction = atomic(store, ctx, |ctx| async move {
            let current = required::<Pull>(&ctx, store, &pull.value.id).await?;
            if is_over(&current.value) {
                let record = current.object().clone().with(Undone::CiRepair.member(), Value::Null);
                self.update(&ctx, &current, record).await?;
            }
            Ok(())
        });
        transaction.await
    }

    /// Records the head's single CI re-run, and the head once among the re-run heads. With `outcome_by`, the outcome of a
    /// sent re-run is audited in the same transaction when the provider re-ran anything.
    pub(crate) async fn record_rerun(
        &self,
        ctx: &Ctx,
        pull_id: &str,
        head: &str,
        rerun: &Object,
        outcome_by: Option<&User>,
    ) -> Result<()> {
        let context = &*self.context;
        let store = &*context.store;
        let audited = outcome_by.filter(|_| rerun.array("rerun").is_some_and(|names| !names.is_empty()));
        let transaction = atomic(store, ctx, |ctx| async move {
            let current = required::<Pull>(&ctx, store, pull_id).await?;
            let heads = with_head(current.value.ci_reruns.as_deref(), head);
            let record = current.object().clone().with("ciReruns", heads).with("ciRerun", rerun);
            self.update(&ctx, &current, record).await?;
            if let Some(actor) = audited {
                let project_id = &current.value.project_id;
                store.audit(&ctx, project_id, &actor.id, "pull.ci_rerun", pull_id, context.now())?;
            }
            Ok(())
        });
        transaction.await
    }

    /// Records the head once among the heads Milo opened a CI repair round for.
    pub(crate) async fn record_repair_head(&self, ctx: &Ctx, pull_id: &str, head: &str) -> Result<()> {
        let store = &*self.context.store;
        let transaction = atomic(store, ctx, |ctx| async move {
            let current = required::<Pull>(&ctx, store, pull_id).await?;
            let heads = current.value.ci_repairs.as_deref();
            if !heads.unwrap_or_default().iter().any(|recorded| recorded == head) {
                let record = current.object().clone().with("ciRepairs", with_head(heads, head));
                self.update(&ctx, &current, record).await?;
            }
            Ok(())
        });
        transaction.await
    }
}

/// The recorded heads with this one once, the latest [`HEADS_KEPT`] of them.
fn with_head(recorded: Option<&[String]>, head: &str) -> Vec<Value> {
    let mut heads: Vec<&str> = recorded.unwrap_or_default().iter().map(String::as_str).collect();
    if !heads.contains(&head) {
        heads.push(head);
    }
    heads.split_off(heads.len().saturating_sub(HEADS_KEPT)).into_iter().map(Value::from).collect()
}
