//! What another member does while tier processing is between two of its steps, from the recorded calls in
//! `testdata/boundary-seeds.json.gz`.

use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Arc, LazyLock, Mutex, OnceLock, PoisonError};

use async_trait::async_trait;
use base::Result;
use cstore::{Policy, PolicyStatus, Pull, PullTierJudgment, PullTierLabel, Run, TierFloor, User};
use ctx::Ctx;
use domain::Code;
use flate2::Compression;
use flate2::write::GzEncoder;
use futures::future::BoxFuture;
use jsjson::{Object, Raw, Value, obj};
use platform::{Dependencies, StateStore, membership_id};
use records::{Entry, listed, required};
use replaytest::ports::{Case, Fixture, World};
use replaytest::unzipped;
use review_domain::NO_RECONCILER;
use store::{AuditEntry, Boxed, Kind, PAGE_SIZE, Transactions, atomic};

use super::provider::Provider;
use super::support::{RULES, Services, Shared, after, unanswered};
use crate::Deliveries;
use crate::automation::code_of;

/// The recorded calls, each under its name in the file, where their records are kept with the calls themselves.
static SEEDS: LazyLock<Fixture> = LazyLock::new(|| {
    let json = unzipped(include_bytes!("../../testdata/boundary-seeds.json.gz"));
    let kept = jsjson::parse_bytes(&json).expect("the recorded calls");
    let (mut records, mut states) = (Vec::<Value>::new(), Vec::<Value>::new());
    let mut state = |kept: &Value| {
        let mut indexed = Object::new();
        for (kind, kept) in kept.as_object().expect("the records by kind").iter() {
            let first = records.len();
            records.extend(kept.as_array().expect("records").iter().map(|record| record.to_json().into()));
            indexed.set(kind, (first..records.len()).map(Value::from).collect::<Value>());
        }
        states.push(indexed.into());
        states.len() - 1
    };
    let seeds = kept.member("seeds").as_object().expect("the calls").iter();
    let case = |(name, seed): (&jsjson::JsStr, &Value)| {
        let seed = seed.as_object().expect("a call").clone().with("test", name);
        let [before, after] = ["before", "after"].map(|when| state(seed.member(when)));
        Value::from(seed.with("before", before).with("after", after))
    };
    let cases: Value = seeds.map(case).collect();
    let recording =
        obj! { "records" => records, "states" => states, "secrets" => kept.member("secrets"), "cases" => cases };
    let mut gzip = GzEncoder::new(Vec::new(), Compression::none());
    gzip.write_all(recording.to_json().as_bytes()).expect("written to memory");
    Fixture::read(&gzip.finish().expect("written to memory"), RULES)
});

fn seed(name: &str) -> &'static Case {
    SEEDS.cases.iter().find(|case| case.test == name).expect("a recorded call")
}

type Change = Box<dyn FnOnce() -> BoxFuture<'static, ()> + Send>;

fn take(change: &Mutex<Option<Change>>) -> Option<Change> {
    change.lock().unwrap_or_else(PoisonError::into_inner).take()
}

/// The store, where another caller's change commits right after a transaction of the service.
struct Interleaved {
    store: Arc<dyn StateStore>,
    /// The change is made after the transaction that audits this.
    action: &'static str,
    is_due: AtomicBool,
    change: Mutex<Option<Change>>,
    /// The kind of which the next read of a record fails, for no public reason.
    unread: Mutex<Option<Kind>>,
}

/// Marks the context of a transaction.
#[derive(Clone, Copy)]
struct InTransaction;

impl Interleaved {
    /// Makes the change that is due, unless this call is part of a transaction.
    async fn interleave(&self, ctx: &Ctx) {
        if ctx.value::<InTransaction>().is_none()
            && self.is_due.swap(false, SeqCst)
            && let Some(change) = take(&self.change)
        {
            change().await;
        }
    }

    fn fail_next_read(&self, kind: Kind) {
        *self.unread.lock().unwrap_or_else(PoisonError::into_inner) = Some(kind);
    }
}

#[async_trait]
impl StateStore for Interleaved {
    fn inner(&self) -> &dyn StateStore {
        &*self.store
    }

    async fn get(&self, ctx: &Ctx, kind: Kind, id: &str) -> Result<Option<Raw>> {
        self.interleave(ctx).await;
        if self.unread.lock().unwrap_or_else(PoisonError::into_inner).take_if(|unread| *unread == kind).is_some() {
            Err(std::io::Error::other("the table is away"))?;
        }
        self.store.get(ctx, kind, id).await
    }

    async fn require(&self, ctx: &Ctx, kind: Kind, id: &str) -> Result<Raw> {
        self.interleave(ctx).await;
        self.store.require(ctx, kind, id).await
    }

    async fn list(&self, ctx: &Ctx, kind: Kind, project: Option<&str>) -> Result<Vec<Raw>> {
        self.interleave(ctx).await;
        self.store.list(ctx, kind, project).await
    }

    fn audit(&self, ctx: &Ctx, project: &str, actor: &str, action: &str, target: &str, at: i64) -> Result<()> {
        self.store.audit(ctx, project, actor, action, target, at)?;
        if action == self.action {
            self.is_due.store(true, SeqCst);
        }
        Ok(())
    }
}

impl Transactions for Interleaved {
    fn atomic_dyn<'a>(
        &'a self,
        ctx: &'a Ctx,
        operation: &'a (dyn Fn(Ctx) -> Boxed<'a, Result<()>> + Send + Sync),
    ) -> Boxed<'a, Result<()>> {
        Box::pin(async move {
            self.interleave(ctx).await;
            let marked = |ctx: Ctx| -> Boxed<'_, Result<()>> { operation(ctx.with_value(InTransaction)) };
            self.store.atomic_dyn(ctx, &marked).await
        })
    }
}

/// Delivery, where another caller's change commits right after the first refresh.
struct Refreshing {
    delivery: Arc<dyn Deliveries>,
    change: Arc<Mutex<Option<Change>>>,
}

#[async_trait]
impl Deliveries for Refreshing {
    async fn refresh(&self, ctx: &Ctx, actor: &User, project_id: &str, id: &str) -> Result<Entry<Pull>> {
        let pull = self.delivery.refresh(ctx, actor, project_id, id).await?;
        if let Some(change) = take(&self.change) {
            change().await;
        }
        Ok(pull)
    }

    async fn follow_merge(&self, ctx: &Ctx, pull: &Entry<Pull>, is_first: bool) {
        self.delivery.follow_merge(ctx, pull, is_first).await;
    }
}

/// Tier processing on the records of a recorded call, with a provider that shows its pull request and repository and fails
/// every other call.
struct Boundary {
    world: World,
    services: Services,
    shared: Shared,
    provider: Arc<Provider>,
    interleaved: Arc<Interleaved>,
    after_refresh: Arc<Mutex<Option<Change>>>,
    project_id: String,
    pull_id: String,
}

impl Boundary {
    async fn start(case: &Case) -> Option<Boundary> {
        let mut interleaved = None;
        let unanswered = unanswered(case);
        let world = World::start_with(&SEEDS, &unanswered, |dependencies| {
            let store = Arc::new(Interleaved {
                store: dependencies.store.clone(),
                action: "pull.tier_raised",
                is_due: AtomicBool::default(),
                change: Mutex::default(),
                unread: Mutex::default(),
            });
            interleaved = Some(store.clone());
            Dependencies { store, ..dependencies }
        });
        let world = world.await?;
        let shared = Shared::of(&world);
        let pull = world.records().await.objects(Kind::Pulls).pop().expect("the pull request");
        let (project_id, pull_id) = (pull.text("projectId"), pull.text("id"));
        let provider = Provider::of(&world, case, &pull_id);
        provider.go_away();
        let after_refresh = Arc::new(Mutex::default());
        let change = after_refresh.clone();
        let services = Services::over(&world, |delivery| Arc::new(Refreshing { delivery, change }));
        let interleaved = interleaved.expect("the world's store");
        Some(Boundary { world, services, shared, provider, interleaved, after_refresh, project_id, pull_id })
    }

    async fn actor(&self, case: &Case) -> User {
        self.world.user(&case.args.text("actor")).await
    }

    async fn administrator(&self) -> User {
        let administrator = self.world.context.administrator(&self.world.ctx, &self.project_id);
        administrator.await.unwrap().expect("an administrator")
    }

    async fn raise(&self, actor: &User, tier: &str) -> Result<Entry<Pull>> {
        let input = obj! { "tier" => tier }.into();
        self.services.automation.raise(&self.world.ctx, actor, &self.project_id, &self.pull_id, &input).await
    }

    async fn withdraw(&self, actor: &User) -> Result<Entry<Pull>> {
        self.services.automation.withdraw(&self.world.ctx, actor, &self.project_id, &self.pull_id).await
    }

    /// The raise and the judgment of the pull request as stored.
    async fn floor_and_judgment(&self) -> (TierFloor, PullTierJudgment) {
        let pull =
            required::<Pull>(&self.world.ctx, &*self.world.context.store, &self.pull_id).await.unwrap().value;
        let floor = pull.tier_floor.get().expect("the raise").clone();
        (floor, pull.tier_judgment.get().expect("a judgment").clone())
    }

    async fn audits(&self) -> Vec<AuditEntry> {
        self.world.store.history(&self.world.ctx, &self.project_id, 0, PAGE_SIZE).await.unwrap()
    }
}

fn set_after(slot: &Mutex<Option<Change>>, change: impl FnOnce() -> BoxFuture<'static, ()> + Send + 'static) {
    *slot.lock().unwrap_or_else(PoisonError::into_inner) = Some(Box::new(change));
}

/// The one that commits second raises further or is refused, and the judgment follows.
#[tokio::test]
async fn the_higher_of_two_racing_raises_stays() {
    for round in 0..6 {
        let case = after(seed("raceJudged"));
        let Some(boundary) = Boundary::start(&case).await else { return };
        let pull = required::<Pull>(&boundary.world.ctx, &*boundary.world.store, &boundary.pull_id).await.unwrap();
        let tier = pull.value.tier_judgment.get().map(|judgment| judgment.tier);
        assert_eq!(tier, Some(PullTierLabel::Low));
        let admin = &boundary.administrator().await;
        let [first, second] = if round % 2 == 0 { ["high", "medium"] } else { ["medium", "high"] };
        let raises: [_; 2] = tokio::join!(boundary.raise(admin, first), boundary.raise(admin, second)).into();
        assert!(raises.iter().any(Result::is_ok), "{raises:?}");
        for refused in raises.iter().filter_map(|raise| raise.as_ref().err()) {
            assert!(matches!(code_of(refused), Some(Code::InvalidInput | Code::Conflict)), "{refused:?}");
        }
        let (floor, judgment) = boundary.floor_and_judgment().await;
        assert_eq!((floor.tier, judgment.tier), (PullTierLabel::High, PullTierLabel::High));
    }
}

/// The revision that is active no longer is kept as a revision.
#[tokio::test]
async fn two_activations_leave_one_active_rubric() {
    let case = seed("activation");
    let second = "00000000-0000-4000-8000-0000000000b2";
    for _ in 0..4 {
        let Some(boundary) = Boundary::start(case).await else { return };
        let (ctx, project_id) = (&boundary.world.ctx, &boundary.project_id);
        let first = &case.args.text("id");
        let copy = boundary.shared.object(Kind::Policies, first).await;
        let copy = copy.with("id", second).with("name", "Other").with("revision", 0).to_json();
        let store = &*boundary.world.store;
        let stored = atomic(store, ctx, |ctx| {
            let copy = copy.as_str().into();
            async move { store.put(&ctx, Kind::Policies, copy, 0).await }
        });
        let second_revision = stored.await.unwrap().object().and_then(|policy| policy.number("revision")).unwrap();
        let admin = &boundary.actor(case).await;
        let automation = &boundary.services.automation;
        let revision = case.args.number("revision").unwrap();
        let activations: [_; 2] = tokio::join!(
            automation.activate(ctx, admin, project_id, first, revision),
            automation.activate(ctx, admin, project_id, second, second_revision),
        )
        .into();
        for refused in activations.iter().filter_map(|activation| activation.as_ref().err()) {
            assert_eq!(code_of(refused), Some(Code::Conflict), "{refused:?}");
        }
        let policies = listed::<Policy>(ctx, store, Some(project_id)).await.unwrap();
        let active = policies.iter().filter(|policy| policy.value.status == PolicyStatus::Active).count();
        let kept = policies.iter().filter(|policy| [first, second].contains(&&*policy.value.id)).count();
        assert_eq!((active, kept), (1, 2));
    }
}

/// The higher raise of another member that commits after the withdrawal was admitted and before its write stays the floor
/// and is audited; the refused withdrawal leaves no record.
#[tokio::test]
async fn a_withdrawal_is_refused_when_a_higher_raise_came_meanwhile() {
    let case = seed("withdrawRaisedMeanwhile");
    let Some(boundary) = Boundary::start(case).await.map(Arc::new) else { return };
    let (assignee, admin) = (boundary.actor(case).await, boundary.administrator().await);
    assert_ne!(assignee.id, admin.id);
    let before = boundary.audits().await.len();
    let raised = Arc::new(OnceLock::new());
    set_after(&boundary.after_refresh, {
        let (boundary, admin, raised) = (boundary.clone(), admin.clone(), raised.clone());
        move || {
            Box::pin(async move {
                let outcome = boundary.raise(&admin, "high").await.map(|_| ());
                raised.set(outcome).expect("one raise");
            })
        }
    });
    let refused = boundary.withdraw(&assignee).await.expect_err("the withdrawal is refused");
    assert_eq!(code_of(&refused), Some(Code::Conflict));
    assert!(matches!(raised.get(), Some(Ok(()))), "{raised:?}");
    let (floor, judgment) = boundary.floor_and_judgment().await;
    assert_eq!((floor.tier, &floor.actor_id), (PullTierLabel::High, &admin.id));
    assert_eq!((judgment.tier, judgment.required_approvals), (PullTierLabel::High, 2.0));
    let since = &boundary.audits().await[before..];
    assert!(since.iter().any(|entry| entry.action == "pull.tier_raised"), "{since:?}");
    assert!(since.iter().all(|entry| entry.action != "pull.tier_withdrawn"), "{since:?}");
}

/// The raise, its judgment and the audit log stay as they were.
#[tokio::test]
async fn a_withdrawal_is_refused_when_the_pull_request_closed_meanwhile() {
    let case = seed("withdrawClosedMeanwhile");
    let Some(boundary) = Boundary::start(case).await else { return };
    let assignee = boundary.actor(case).await;
    let before = boundary.audits().await;
    let (shared, pull_id) = (boundary.shared.clone(), boundary.pull_id.clone());
    set_after(&boundary.after_refresh, move || {
        Box::pin(async move {
            let close = |pull: &mut Object| {
                pull.object_mut("remote").expect("the remote").set("state", "closed");
            };
            shared.change(Kind::Pulls, &pull_id, close).await;
        })
    });
    let refused = boundary.withdraw(&assignee).await.expect_err("the withdrawal is refused");
    assert_eq!(code_of(&refused), Some(Code::Conflict));
    let (floor, judgment) = boundary.floor_and_judgment().await;
    assert_eq!((floor.tier, &floor.actor_id), (PullTierLabel::High, &assignee.id));
    assert_eq!((judgment.tier, judgment.required_approvals), (PullTierLabel::High, 2.0));
    assert_eq!(boundary.audits().await, before);
}

/// The answer holds the raise as the floor and it is audited once as the raiser's. While nobody may process the pull
/// request, as when the requester is disabled too, its record says so and nothing is written on the provider under
/// anyone's authority.
#[tokio::test]
async fn a_recorded_raise_is_answered_after_its_raiser_lost_the_role() {
    for (name, is_nobody_left) in [("raiseRequesterProcesses", false), ("raiseNobodyProcesses", true)] {
        let case = seed(name);
        let Some(boundary) = Boundary::start(case).await else { return };
        let raiser = boundary.actor(case).await;
        let (ctx, store) = (&boundary.world.ctx, &*boundary.world.store);
        let pull = required::<Pull>(ctx, store, &boundary.pull_id).await.unwrap().value;
        let requester_id = required::<Run>(ctx, store, &pull.run_id).await.unwrap().value.actor_id;
        let written = Arc::new(OnceLock::new());
        set_after(&boundary.interleaved.change, {
            let (shared, provider) = (boundary.shared.clone(), boundary.provider.clone());
            let membership = membership_id(&boundary.project_id, &raiser.id);
            let written = written.clone();
            move || {
                Box::pin(async move {
                    let demote = |membership: &mut Object| {
                        membership.set("role", "viewer");
                    };
                    shared.change(Kind::Memberships, &membership, demote).await;
                    if is_nobody_left {
                        let disable = |user: &mut Object| {
                            user.set("enabled", false);
                        };
                        shared.change(Kind::Users, &requester_id, disable).await;
                    }
                    written.set(provider.asked()).expect("one change");
                })
            }
        });
        let before = boundary.audits().await.len();
        let raised = boundary.raise(&raiser, "high").await.unwrap().value;
        let floor = raised.tier_floor.get().expect("the raise");
        assert_eq!((floor.tier, &floor.actor_id), (PullTierLabel::High, &raiser.id));
        let audits = boundary.audits().await;
        let raises = audits[before..].iter().filter(|entry| entry.action == "pull.tier_raised");
        let raisers: Vec<_> = raises.map(|entry| &entry.actor_id).collect();
        assert_eq!(raisers, [&raiser.id]);
        let written = written.get().expect("the role changed meanwhile");
        if is_nobody_left {
            let reasons = &raised.merge_reasons;
            assert!(reasons.iter().any(|reason| reason == NO_RECONCILER), "{reasons:?}");
            assert_eq!(&boundary.provider.asked(), written);
        }
    }
}

/// The person the change is answerable to keeps the duty: nobody else gets it, and nothing is recorded, because a read of
/// their authority failed.
#[tokio::test]
async fn an_authority_that_cannot_be_read_hands_the_duty_to_nobody() {
    let case = seed("raiseRequesterProcesses");
    let Some(boundary) = Boundary::start(case).await else { return };
    let (ctx, store) = (&boundary.world.ctx, &*boundary.world.store);
    let pull = &required::<Pull>(ctx, store, &boundary.pull_id).await.unwrap().value;
    let automation = &boundary.services.automation;
    let responsible = automation.reconciler(ctx, pull).await.unwrap().expect("the requester").id;
    assert_ne!(responsible, boundary.administrator().await.id);
    let before = boundary.world.records().await;
    for kind in [Kind::Users, Kind::Memberships] {
        boundary.interleaved.fail_next_read(kind);
        let answered = automation.reconciler(ctx, pull).await;
        assert_eq!(answered.map(|user| user.map(|user| user.id)).map_err(|error| code_of(&error)), Err(None));
    }
    assert_eq!(boundary.world.records().await.objects(Kind::Pulls), before.objects(Kind::Pulls));
    let next = automation.reconciler(ctx, pull).await.unwrap().expect("the requester").id;
    assert_eq!(next, responsible);
}

/// The raise is recorded, so its caller is told so; its processing waits for a later pass.
#[tokio::test]
async fn a_recorded_raise_is_answered_when_who_processes_it_cannot_be_read() {
    let case = seed("raiseRequesterProcesses");
    let Some(boundary) = Boundary::start(case).await else { return };
    let raiser = boundary.actor(case).await;
    let asked = Arc::new(OnceLock::new());
    set_after(&boundary.interleaved.change, {
        let (interleaved, provider) = (boundary.interleaved.clone(), boundary.provider.clone());
        let asked = asked.clone();
        move || {
            Box::pin(async move {
                interleaved.fail_next_read(Kind::Memberships);
                asked.set(provider.asked()).expect("one change");
            })
        }
    });

    let raised = boundary.raise(&raiser, "high").await.unwrap().value;

    let floor = raised.tier_floor.get().expect("the raise");
    assert_eq!((floor.tier, &floor.actor_id), (PullTierLabel::High, &raiser.id));
    assert_eq!(&boundary.provider.asked(), asked.get().expect("a recorded raise"), "somebody else processed it");
}
