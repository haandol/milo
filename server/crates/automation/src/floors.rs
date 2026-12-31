//! The tier a person raised a pull request to, which stays its minimum while it is open.

use base::Result;
use cstore::{Pull, RemotePullState, Role, Run, TierFloor, User, WorkRequest};
use ctx::Ctx;
use domain::{Code, ensure, tier_above};
use jsjson::{Object, Value, obj};
use records::input::strict_object;
use records::{Entry, put, required};
use reviewtier::{Tier, judge_tier};

use crate::automation::Automation;
use crate::examples::choice;
use crate::written::{JudgedFrom, fixed_judgment, judged_tier, or_null};

impl Automation {
    /// Sets a human raise as the minimum tier of an open pull request while it stays open; only a higher tier can be set.
    /// The tier processing it asks for follows, or waits for a later pass while it cannot run.
    ///
    /// The caller's project access and authority are checked before anything about the pull request's state, so a caller
    /// without them gets the same refusal whatever that state is. The pull request is open as Milo records it and as the
    /// provider shows it right before the write, so a merged pull request keeps the tier it merged with as its record.
    pub async fn raise(
        &self,
        ctx: &Ctx,
        actor: &User,
        project_id: &str,
        id: &str,
        input: &Value,
    ) -> Result<Entry<Pull>> {
        let tier = choice(strict_object(input, &["tier"])?, "tier", Tier::parse)?;
        let context = &*self.context;
        context.project(ctx, &actor.id, project_id, Role::Contributor).await?;
        let stored = self.pull(ctx, id).await?.value;
        ensure(stored.project_id == project_id, Code::NotFound)?;
        self.ensure_may_raise(ctx, actor, &stored).await?;
        let pull = self.open_on_provider(ctx, actor, &stored).await?;
        ensure_raises(tier, &pull.value)?;
        let raising = context.write(ctx, &actor.id, project_id, "pull.tier_raised", id, |ctx| async move {
            // A concurrent raise may have set a higher floor meanwhile; a raise never lowers one.
            let latest = self.pull(&ctx, id).await?;
            self.ensure_may_raise(&ctx, actor, &latest.value).await?;
            ensure(latest.value.remote.state == RemotePullState::Open, Code::Conflict)?;
            ensure_raises(tier, &latest.value)?;
            let floor = TierFloor { tier, actor_id: actor.id.clone(), at: context.now() as f64 };
            self.refloor(&ctx, &latest, Some(&floor)).await
        });
        raising.await?;
        self.refloored(ctx, project_id, id).await
    }

    /// Withdraws the raise that is the floor of an open pull request: the person who raised it while they still have
    /// contributor access, or an administrator. The tier processing it asks for follows, or waits for a later pass while it
    /// cannot run.
    ///
    /// The authority and the open state are checked again inside the write, and the write removes only the raise the call was
    /// made about: a raise that took its place meanwhile stays and the call is refused with conflict. A merged or closed
    /// pull request keeps the tier it ended with as its record.
    pub async fn withdraw(&self, ctx: &Ctx, actor: &User, project_id: &str, id: &str) -> Result<Entry<Pull>> {
        let context = &*self.context;
        context.project(ctx, &actor.id, project_id, Role::Contributor).await?;
        let pull = self.pull(ctx, id).await?.value;
        let floor = pull.tier_floor.get().filter(|_| pull.project_id == project_id);
        let floor = floor.ok_or(Code::NotFound)?;
        self.ensure_may_withdraw(ctx, actor, project_id, floor).await?;
        self.open_on_provider(ctx, actor, &pull).await?;
        let withdrawing = context.write(ctx, &actor.id, project_id, "pull.tier_withdrawn", id, |ctx| async move {
            let latest = self.pull(&ctx, id).await?;
            ensure(latest.value.tier_floor.get() == Some(floor), Code::Conflict)?;
            self.ensure_may_withdraw(&ctx, actor, project_id, floor).await?;
            ensure(latest.value.remote.state == RemotePullState::Open, Code::Conflict)?;
            self.refloor(&ctx, &latest, None).await
        });
        withdrawing.await?;
        self.refloored(ctx, project_id, id).await
    }

    /// The pull request a raise, or the withdrawal of one, is about, read from the provider under the caller's authority
    /// once Milo's record shows it open: refused (`not_found`) when either shows it ended, and refused with the read's
    /// error, changing nothing, while the provider cannot be read.
    async fn open_on_provider(&self, ctx: &Ctx, actor: &User, stored: &Pull) -> Result<Entry<Pull>> {
        ensure(stored.remote.state == RemotePullState::Open, Code::NotFound)?;
        let pull = self.delivery.refresh(ctx, actor, &stored.project_id, &stored.id).await?;
        ensure(pull.value.remote.state == RemotePullState::Open, Code::NotFound)?;
        Ok(pull)
    }

    /// The tier processing a recorded raise or withdrawal asks for, under the authority reconciliation uses, not the
    /// caller's. While nobody qualifies, or when the processing fails, the answer is the recorded pull request and the
    /// processing waits for a later pass.
    async fn refloored(&self, ctx: &Ctx, project_id: &str, id: &str) -> Result<Entry<Pull>> {
        let stored = self.pull(ctx, id).await?.value;
        if let Ok(Some(reconciler)) = self.reconciler(ctx, &stored).await
            && let Ok(classified) = self.classify(ctx, &reconciler, project_id, id).await
        {
            return Ok(classified);
        }
        self.pull(ctx, id).await
    }

    /// Refuses who may not withdraw the floor now: anyone but a project administrator and its raiser with contributor
    /// access.
    async fn ensure_may_withdraw(
        &self,
        ctx: &Ctx,
        actor: &User,
        project_id: &str,
        floor: &TierFloor,
    ) -> Result<()> {
        self.context.project(ctx, &actor.id, project_id, Role::Contributor).await?;
        let role = self.context.role(ctx, &actor.id, project_id).await?;
        ensure(role == Role::Admin || floor.actor_id == actor.id, Code::Forbidden)
    }

    /// Refuses who may not raise the pull request's tier: anyone but a project administrator and the assignee of the request
    /// whose change it delivers.
    async fn ensure_may_raise(&self, ctx: &Ctx, actor: &User, pull: &Pull) -> Result<()> {
        let store = &*self.context.store;
        let project = self.context.project(ctx, &actor.id, &pull.project_id, Role::Contributor).await?;
        if self.context.role(ctx, &actor.id, &project.id).await? == Role::Admin {
            return Ok(());
        }
        let run = required::<Run>(ctx, store, &pull.run_id).await?.value;
        let assignee = match run.request_id.as_deref().filter(|id| !id.is_empty()) {
            Some(id) => required::<WorkRequest>(ctx, store, id).await?.value.assignee_id,
            None => None,
        };
        ensure(assignee.as_ref() == Some(&actor.id), Code::Forbidden)
    }

    /// Writes the pull request's floor, none for None, with its judgment synthesized again from its stored basis.
    async fn refloor(&self, ctx: &Ctx, current: &Entry<Pull>, floor: Option<&TierFloor>) -> Result<()> {
        let now = self.context.now();
        let floor_value = Value::or_null(floor.map(floor_object));
        let judgment = match resynthesized(current, floor, &floor_value) {
            Some((synthesis, stored)) => {
                fixed_judgment(&synthesis, &stored.fingerprint, &stored.head_sha, now).into()
            }
            None => or_null(current.object().member("tierJudgment")),
        };
        let next = current.object().clone().with("tierFloor", floor_value).with("tierJudgment", judgment);
        let next = next.with("updatedAt", self.context.now());
        put::<Pull>(ctx, &*self.context.store, next, current.value.revision).await.map(drop)
    }
}

/// Refuses a tier that needs no more review than the pull request's judged tier and floor already do.
fn ensure_raises(tier: Tier, pull: &Pull) -> Result<()> {
    let judged = pull.tier_judgment.get().map(|judgment| judgment.tier);
    let floor = pull.tier_floor.get().map(|floor| floor.tier);
    ensure([judged, floor].into_iter().flatten().all(|standing| tier_above(tier, standing)), Code::InvalidInput)
}

fn floor_object(floor: &TierFloor) -> Object {
    obj! { "tier" => floor.tier.as_str(), "actorId" => &floor.actor_id, "at" => floor.at }
}

/// The synthesis of the pull request's stored basis under the floor, with the judgment it replaces; None without a judgment
/// or basis.
fn resynthesized<'a>(
    pull: &'a Entry<Pull>,
    floor: Option<&TierFloor>,
    floor_value: &Value,
) -> Option<(Object, &'a cstore::PullTierJudgment)> {
    let judgment = pull.value.tier_judgment.get()?;
    let basis = pull.value.tier_basis.get()?;
    let stored = pull.object().member("tierBasis");
    let from = JudgedFrom {
        floor: floor_value,
        review: stored.member("review"),
        assessment: stored.member("assessment"),
        extra_high: stored.member("facts").member("extraHigh"),
        pre_existing: basis.facts.pre_existing_defects.as_deref().unwrap_or_default(),
    };
    Some((judged_tier(&judge_tier(basis, floor), &from), judgment))
}
