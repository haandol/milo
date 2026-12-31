//! The judgment of a pull request's tier: its re-check and review, the synthesis, and what is shown of it.

use base::Result;
use cstore::{
    Profile, Project, Pull, PullMergeState, PullTierBasis, PullTierJudgment, PullTierJudgmentStatus,
    RemotePullState, Role, Run, RunKind, RunStatus, TierFacts, User,
};
use ctx::Ctx;
use domain::{Code, ensure, recorded_checks_passed};
use jsjson::{Object, Value, arr, obj};
use records::{Entry, put, required, stored};
use requests::discover_pre_existing;
use review_domain::{INTEGRATE_FIRST, REVIEW_AGAIN};
use reviewtier::judge_tier;
use store::atomic;

use crate::automation::Automation;
use crate::eligibility::Ineligible;
use crate::facts::{Judged, behaviors_object, executed_behaviors};
use crate::inputs::{ActiveRubric, check_fingerprint};
use crate::tasks::TaskOutcome;
use crate::written::{JudgedFrom, facts_object, fixed_judgment, judged_tier, or_null};

const CHECK_PENDING: &str = "새 head의 개발 검사를 기다립니다.";
const REVIEW_PENDING: &str = "리뷰 작업을 기다립니다.";
pub(crate) const CHECK_FAILED: &str =
    "새 head가 등록 검사를 통과하지 못해 리뷰하지 않습니다. 검사를 통과하는 커밋이 올라오면 다시 진행합니다.";

/// One pass of tier processing over a pull request.
#[derive(Clone, Copy)]
struct Pass<'a> {
    actor: &'a User,
    project: &'a Project,
    pull: &'a Entry<Pull>,
    /// The run that delivered the pull request.
    delivered: &'a Entry<Run>,
}

/// Where the review of a head stands.
enum Reviewed {
    /// Its re-check or review is still to end, with what the pull request waits for.
    Pending(&'static str),
    Done(Box<Entry<Run>>),
    /// It gets no review, with why.
    Stopped(String),
}

impl Automation {
    /// Continues tier processing after a review or re-check ended, under its requester's or an administrator's authority
    /// (see [`Automation::reconciler`]). The end of a landing round is followed by landing.
    pub async fn after_pull_task(&self, ctx: &Ctx, run: &Run) -> Result<()> {
        let Some(task) = &run.pull_task else { return Ok(()) };
        let pull = stored::<Pull>(ctx, &*self.context.store, &task.pull_id).await?;
        let Some(pull) = pull.filter(|pull| pull.value.remote.state == RemotePullState::Open) else {
            return Ok(());
        };
        if run.kind == RunKind::PullCheck {
            self.record_check(ctx, &pull.value.id, run).await?;
        }
        let Some(actor) = self.reconciler(ctx, &pull.value).await? else { return Ok(()) };
        match run.kind {
            RunKind::PullLand => Box::pin(self.landing.resolved(ctx, &actor, run)).await,
            RunKind::PullRepair => Box::pin(self.landing.repaired(ctx, &actor, run)).await,
            _ => self.classify(ctx, &actor, &pull.value.project_id, &pull.value.id).await.map(drop),
        }
    }

    /// Records a completed re-check as the development result of its head. It is read again from the run on every pass, so a
    /// lost completion or a restart cannot leave the head unchecked.
    pub async fn record_check(&self, ctx: &Ctx, pull_id: &str, run: &Run) -> Result<()> {
        let is_done = run.kind == RunKind::PullCheck && run.status == RunStatus::Completed;
        let Some(task) = run.pull_task.as_ref().filter(|_| is_done) else { return Ok(()) };
        let store = &*self.context.store;
        let profile = required::<Profile>(ctx, store, &run.profile.id).await?.value;
        let passed = recorded_checks_passed(&profile.checks, &run.checks);
        let head = &task.head_sha;
        let recording = atomic(store, ctx, |ctx| async move {
            let current = self.pull(&ctx, pull_id).await?;
            let pull = &current.value;
            let is_recorded = pull.tested_head_sha.as_ref() == Some(head) && pull.development_passed == passed;
            if pull.remote.head_sha != *head || is_recorded {
                return Ok(());
            }
            let next = current
                .object()
                .clone()
                .with("testedHeadSha", head)
                .with("developmentPassed", passed)
                .with("updatedAt", self.context.now());
            put::<Pull>(&ctx, store, next, pull.revision).await.map(drop)
        });
        recording.await
    }

    /// Whether the pull request's tier judgment belongs to its exact remote state and inputs.
    pub async fn is_current(&self, ctx: &Ctx, pull: &Entry<Pull>) -> Result<bool> {
        let Some(judgment) = pull.value.tier_judgment.get() else { return Ok(false) };
        let fingerprint = self.fingerprint_of(ctx, pull).await?;
        Ok(judgment.fingerprint == fingerprint)
    }

    pub(crate) async fn fingerprint_of(&self, ctx: &Ctx, pull: &Entry<Pull>) -> Result<String> {
        let remote = pull.object().object("remote").ok_or(Code::InternalError)?;
        self.inputs.fingerprint(ctx, &pull.value.project_id, remote).await
    }

    /// Establishes the tier of one Milo pull request for its current remote state: a re-check of a head Milo did not verify,
    /// the isolated review unless that re-check failed, the control service's facts and the tier synthesis. Then the tier is
    /// displayed and reviewers are requested as the project's processing mode allows.
    ///
    /// A head behind its target that Milo integrates the target into itself gets neither re-check nor review: the integrated
    /// head that replaces it does. Until a head has a judged tier, CodeCommit's approval rule holds it to the high count,
    /// also a head this processing skips or defers or whose review stopped. While no rule can hold the head, its merge
    /// reasons say so.
    pub async fn classify(&self, ctx: &Ctx, actor: &User, project_id: &str, id: &str) -> Result<Entry<Pull>> {
        let pull = Box::pin(self.process(ctx, actor, project_id, id)).await?;
        Box::pin(self.show_enforcement(ctx, actor, &pull.value)).await
    }

    /// One pass of tier processing for a pull request (see [`Automation::classify`]).
    pub async fn process(&self, ctx: &Ctx, actor: &User, project_id: &str, id: &str) -> Result<Entry<Pull>> {
        let context = &*self.context;
        let pull = &self.delivery.refresh(ctx, actor, project_id, id).await?;
        let project = &context.project(ctx, &actor.id, project_id, Role::Contributor).await?;
        // A merged pull request keeps the judgment it merged with as its record: a revert or defect found later is linked to
        // it, and nothing is displayed, requested or merged for it any more.
        if pull.value.remote.state == RemotePullState::Merged {
            return Ok(pull.clone());
        }
        let delivered = &required::<Run>(ctx, &*context.store, &pull.value.run_id).await?;
        let pass = Pass { actor, project, pull, delivered };
        match self.ineligible(ctx, project, &pull.value, &delivered.value).await? {
            Some(Ineligible::Untiered(reason)) => Box::pin(self.skip(ctx, pass, reason)).await?,
            Some(Ineligible::Stopped(reason)) => Box::pin(self.stop(ctx, pass, reason)).await?,
            None => Box::pin(self.judge_and_show(ctx, pass)).await?,
        }
        self.pull(ctx, id).await
    }

    /// Leaves the pull request without a tier. On CodeCommit its head is held all the same.
    async fn skip(&self, ctx: &Ctx, pass: Pass<'_>, reason: &str) -> Result<()> {
        self.invalidate_display(ctx, pass.actor, &pass.pull.value, reason).await?;
        let changes = obj! {
            "tierJudgment" => Value::Null,
            "tierBasis" => Value::Null,
            "mergeState" => PullMergeState::NotRequested.as_str(),
            "mergeReasons" => arr![reason],
        };
        self.record(ctx, &pass.pull.value.id, changes).await?;
        self.hold(ctx, pass, false).await;
        Ok(())
    }

    /// Stops the review of a cancelled change: Milo's screen shows high with the reason and that a person handles it, and Milo
    /// writes nothing tier-related on the provider besides the rule that holds a new head on CodeCommit. Only what Milo
    /// showed for an earlier state is withdrawn, once; what it showed for this exact state stays as it was.
    async fn stop(&self, ctx: &Ctx, pass: Pass<'_>, reason: &str) -> Result<()> {
        let fingerprint = self.fingerprint_of(ctx, pass.pull).await?;
        let judgment = pass.pull.value.tier_judgment.get();
        let judgment = judgment.filter(|judgment| judgment.fingerprint == fingerprint);
        if judgment.is_none() {
            self.invalidate_display(ctx, pass.actor, &pass.pull.value, REVIEW_AGAIN).await?;
        }
        let is_shown = judgment.is_some_and(|judgment| {
            judgment.status == PullTierJudgmentStatus::Stopped
                && judgment.reasons.first().is_some_and(|shown| shown == reason)
        });
        if !is_shown {
            self.judge(ctx, pass, None, Some(reason), &fingerprint).await?;
        }
        self.hold(ctx, pass, false).await;
        Ok(())
    }

    async fn judge_and_show(&self, ctx: &Ctx, pass: Pass<'_>) -> Result<()> {
        let pull = &pass.pull.value;
        let fingerprint = self.fingerprint_of(ctx, pass.pull).await?;
        let is_stale = pull.tier_judgment.get().is_none_or(|judgment| judgment.fingerprint != fingerprint);
        if is_stale {
            self.withdraw_judgment(ctx, pass).await?;
            // In apply mode Milo integrates a target that moved into the pull request itself. A judgment of the head behind
            // it could never merge, since it rests on the target tip: the re-check and the review wait for the head that
            // contains the target, and the head that is replaced is held meanwhile with the rule alone.
            if self.landing.integrates(ctx, pass.project, pull).await? {
                self.hold(ctx, pass, false).await;
                let changes = obj! {
                    "mergeState" => PullMergeState::IntegrationNeeded.as_str(),
                    "mergeReasons" => arr![INTEGRATE_FIRST],
                };
                return self.record(ctx, &pull.id, changes).await;
            }
        }
        // A judgment whose snapshots could not be read is made again on the same state once they can be.
        if is_stale || pull.tier_basis.get().is_some_and(|basis| is_unread(&basis.facts)) {
            let reviewed = Box::pin(self.review_of(ctx, pass, &fingerprint)).await;
            if is_stale {
                // On CodeCommit a head that is not judged yet needs the high tier's approvals meanwhile. The hold names its
                // reviewers only while the head's review goes on; a review that cannot start gets the rule alone.
                let goes_on = matches!(reviewed, Ok(Reviewed::Pending(_) | Reviewed::Done(_)));
                self.hold(ctx, pass, goes_on).await;
            }
            match reviewed? {
                Reviewed::Pending(reason) => return self.wait(ctx, &pull.id, reason).await,
                Reviewed::Done(review) => self.judge(ctx, pass, Some(&review), None, &fingerprint).await?,
                Reviewed::Stopped(reason) => self.judge(ctx, pass, None, Some(&reason), &fingerprint).await?,
            }
        }
        self.show(ctx, pass).await
    }

    /// Withdraws a tier shown or recorded for an earlier state, so no reader takes it for this one while it is reviewed again.
    async fn withdraw_judgment(&self, ctx: &Ctx, pass: Pass<'_>) -> Result<()> {
        self.invalidate_display(ctx, pass.actor, &pass.pull.value, REVIEW_AGAIN).await?;
        let changes = obj! { "tierJudgment" => Value::Null, "tierBasis" => Value::Null };
        self.record(ctx, &pass.pull.value.id, changes).await
    }

    /// The review of the head, once a head Milo did not verify passed its re-check. A head that fails the project's checks is
    /// not worth a review: it cannot merge as it is.
    async fn review_of(&self, ctx: &Ctx, pass: Pass<'_>, fingerprint: &str) -> Result<Reviewed> {
        let Pass { actor, project, pull, .. } = pass;
        let pull = &pull.value;
        let head = &pull.remote.head_sha;
        if pull.tested_head_sha.as_ref() != Some(head) {
            let state = check_fingerprint(project, &pull.remote);
            match self.task(ctx, actor, project, pull, RunKind::PullCheck, &state).await? {
                TaskOutcome::Pending => return Ok(Reviewed::Pending(CHECK_PENDING)),
                TaskOutcome::Stopped(reason) => return Ok(Reviewed::Stopped(reason)),
                TaskOutcome::Done(check) => self.record_check(ctx, &pull.id, &check.value).await?,
            }
        }
        let checked = self.pull(ctx, &pull.id).await?.value;
        if checked.tested_head_sha.as_ref() == Some(head) && !checked.development_passed {
            return Ok(Reviewed::Stopped(CHECK_FAILED.to_owned()));
        }
        Ok(match self.task(ctx, actor, project, pull, RunKind::PullReview, fingerprint).await? {
            TaskOutcome::Pending => Reviewed::Pending(REVIEW_PENDING),
            TaskOutcome::Done(review) => Reviewed::Done(review),
            TaskOutcome::Stopped(reason) => Reviewed::Stopped(reason),
        })
    }

    /// Records why the pull request waits.
    async fn wait(&self, ctx: &Ctx, id: &str, reason: &str) -> Result<()> {
        let changes = obj! {
            "mergeState" => PullMergeState::NotRequested.as_str(),
            "mergeReasons" => arr![reason],
        };
        self.record(ctx, id, changes).await
    }

    /// Displays the recorded judgment and requests its reviewers.
    async fn show(&self, ctx: &Ctx, pass: Pass<'_>) -> Result<()> {
        let id = &pass.pull.value.id;
        let judged = self.pull(ctx, id).await?;
        // A stopped head keeps its hold: one refused on an earlier pass is written now.
        let judgment = judged.value.tier_judgment.get();
        if judgment.is_some_and(|judgment| judgment.status == PullTierJudgmentStatus::Stopped) {
            self.hold(ctx, pass, false).await;
        }
        Box::pin(self.display(ctx, pass.actor, &judged)).await?;
        let latest = self.pull(ctx, id).await?.value;
        Box::pin(self.request(ctx, pass.actor, &latest)).await
    }

    async fn hold(&self, ctx: &Ctx, pass: Pass<'_>, announces: bool) {
        let Pass { actor, project, pull, delivered } = pass;
        Box::pin(self.hold_unjudged(ctx, actor, project, &delivered.value, &pull.value.id, announces)).await;
    }

    /// Records the control service's facts, the synthesis and their basis, while the pull request is still in the state of
    /// the fingerprint; `conflict` otherwise.
    async fn judge(
        &self,
        ctx: &Ctx,
        pass: Pass<'_>,
        review: Option<&Entry<Run>>,
        stopped: Option<&str>,
        fingerprint: &str,
    ) -> Result<()> {
        let Pass { pull, delivered, .. } = pass;
        let store = &*self.context.store;
        let judgement = &self.judgement(ctx, pass, review, stopped).await?;
        // The merge reasons are those of the judgment as the pass began; the floor is the one that stands at the write.
        let first = &judge_tier(&judgement.basis, pull.value.tier_floor.get());
        let head = &pull.value.remote.head_sha;
        let now = self.context.now();
        let recording = atomic(store, ctx, |ctx| async move {
            let current = self.pull(&ctx, &pull.value.id).await?;
            ensure(self.fingerprint_of(&ctx, &current).await? == fingerprint, Code::Conflict)?;
            let synthesis = judge_tier(&judgement.basis, current.value.tier_floor.get());
            let judgment = judgement.synthesis(&synthesis, current.object().member("tierFloor"));
            let state = if first.status == PullTierJudgmentStatus::Stopped {
                PullMergeState::Blocked
            } else if current.value.merge_state == PullMergeState::Merged {
                PullMergeState::Merged
            } else {
                PullMergeState::NotRequested
            };
            let next = current
                .object()
                .clone()
                .with("tierJudgment", fixed_judgment(&judgment, fingerprint, head, now))
                .with("tierBasis", judgement.basis_object())
                .with("mergeState", state.as_str())
                .with("mergeReasons", &first.reasons[..])
                .with("updatedAt", self.context.now());
            put::<Pull>(&ctx, store, next, current.value.revision).await?;
            // The confirmed pre-existing defects become discovered work of the request the pull request delivers.
            if let Some(request_id) = &delivered.value.request_id
                && synthesis.status != PullTierJudgmentStatus::Stopped
            {
                let defects = synthesis.pre_existing_defects.as_deref().unwrap_or_default();
                discover_pre_existing(&ctx, &self.context, request_id, defects).await?;
            }
            Ok(())
        });
        recording.await
    }

    /// What the judgment of the pull request rests on.
    async fn judgement(
        &self,
        ctx: &Ctx,
        pass: Pass<'_>,
        review: Option<&Entry<Run>>,
        stopped: Option<&str>,
    ) -> Result<Judgement> {
        let Pass { project, pull, delivered, .. } = pass;
        let rubric = self.inputs.rubric(ctx, &project.id).await?;
        let answer = review.and_then(|review| review.value.pull_review.as_ref());
        let stored = review.map_or(&Value::Undefined, |review| review.object().member("pullReview"));
        let behaviors = executed_behaviors(&pull.value, delivered);
        let repaired = self.repaired_changes(ctx, &pull.value).await?;
        let active = rubric.as_ref().map(ActiveRubric::value).transpose()?;
        let judged = Judged {
            remote: &pull.value.remote,
            rubric: active.as_ref().map(|active| &active.rubric),
            delivered: Some(&delivered.value),
            assessment: answer.map(|answer| &answer.review),
            behaviors: &behaviors,
            repaired: &repaired,
        };
        #[cfg_attr(not(test), expect(unused_mut))]
        let mut facts = self.facts(ctx, project, &judged).await?;
        #[cfg(test)]
        self.seams.leave_strength_out(&mut facts);
        let assessment = or_null(stored.member("review"));
        Ok(Judgement {
            facts: facts_object(&facts, &behaviors_object(&behaviors), &assessment),
            assessment,
            revision: or_null(stored.member("revision")),
            rubric,
            basis: PullTierBasis {
                rubric: active,
                review: answer.map(|answer| answer.revision.clone()),
                assessment: answer.map(|answer| answer.review.clone()),
                stopped: stopped.map(ToOwned::to_owned),
                facts,
            },
        })
    }
}

/// The basis of a judgment: its contract value, which the synthesis reads, and the values the record keeps of it.
struct Judgement {
    basis: PullTierBasis,
    rubric: Option<ActiveRubric>,
    revision: Value,
    facts: Object,
    assessment: Value,
}

impl Judgement {
    fn synthesis(&self, judgment: &PullTierJudgment, floor: &Value) -> Object {
        let from = JudgedFrom {
            floor,
            review: &self.revision,
            assessment: &self.assessment,
            extra_high: self.facts.member("extraHigh"),
            pre_existing: self.basis.facts.pre_existing_defects.as_deref().unwrap_or_default(),
        };
        judged_tier(judgment, &from)
    }

    fn basis_object(&self) -> Object {
        obj! {
            "rubric" => Value::or_null(self.rubric.as_ref().map(ActiveRubric::object)),
            "review" => &self.revision,
            "facts" => &self.facts,
            "assessment" => &self.assessment,
            "stopped" => Value::or_null(self.basis.stopped.as_ref()),
        }
    }
}

fn is_unread(facts: &TierFacts) -> bool {
    facts.unread.as_ref().is_some_and(|unread| !unread.is_empty())
}
