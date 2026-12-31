use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};

use async_trait::async_trait;
use base::Result;
use cstore::Pull;
use ctx::{Canceled, Ctx};
use domain::Code;
use jsjson::{Raw, Value};
use platform::{Dependencies, StateStore};
use records::Entry;
use replaytest::failure;
use replaytest::ports::{Answer, Bystander, Case, Question, World};
use store::{Boxed, Kind, Transactions};
use tokio::sync::Semaphore;

use crate::support::{FIXTURE, Services};

/// A recorded call that made a run's first publication: the provider took it at once, and no record changed while it
/// answered.
pub fn first_publication() -> &'static Case {
    let is_one = |case: &&Case| {
        let mut sent = case.source.iter().filter(|call| call.operation == "publish");
        let is_taken =
            sent.next().is_some_and(|call| call.authorized.as_deref() == Some("ok") && call.failure.is_none());
        let before = FIXTURE.records(case.before);
        let is_first = before.of(Kind::Operations).chain(before.of(Kind::Pulls)).next().is_none();
        case.call == "publishRun" && case.failure.is_none() && !case.met_changes() && is_taken && is_first
    };
    FIXTURE.cases.iter().find(is_one).expect("a recorded first publication")
}

/// Holds every publication before it is sent until the test releases it.
struct Held {
    sent: AtomicUsize,
    entered: Semaphore,
    released: Semaphore,
    /// Whether the branch shows no pull request, as a provider's does before the write lands.
    is_hidden: AtomicBool,
}

impl Held {
    fn before(world: &World) -> Arc<Held> {
        let held = Arc::new(Held {
            sent: AtomicUsize::new(0),
            entered: Semaphore::new(0),
            released: Semaphore::new(0),
            is_hidden: AtomicBool::new(false),
        });
        world.recording.watch(held.clone());
        held
    }

    async fn entered(&self) {
        self.entered.acquire().await.expect("an open semaphore").forget();
    }

    fn release(&self) {
        self.released.add_permits(1);
    }
}

#[async_trait]
impl Bystander for Held {
    async fn asked(&self, question: Question<'_>) -> Option<Result<Value>> {
        match question.operation {
            "publish" => {
                self.sent.fetch_add(1, SeqCst);
                self.entered.add_permits(1);
                self.released.acquire().await.expect("an open semaphore").forget();
                None
            }
            "findPull" if self.is_hidden.load(SeqCst) => Some(Ok(Value::Null)),
            _ => None,
        }
    }
}

/// Tells when a run was read. A call that has read its run joins the run's publication before it waits for anything else.
struct Watched {
    store: Arc<dyn StateStore>,
    runs_read: Arc<Semaphore>,
}

impl Watched {
    /// The world of the call, and a permit for each time a run was read in it.
    async fn start(case: &Case) -> Option<(World, Arc<Semaphore>)> {
        let runs_read = Arc::new(Semaphore::new(0));
        let watched = |dependencies: Dependencies| {
            let store = Arc::new(Watched { store: dependencies.store, runs_read: runs_read.clone() });
            Dependencies { store, ..dependencies }
        };
        let world = World::start_with(&FIXTURE, case, watched).await?;
        Some((world, runs_read))
    }
}

#[async_trait]
impl StateStore for Watched {
    fn inner(&self) -> &dyn StateStore {
        &*self.store
    }

    async fn require(&self, ctx: &Ctx, kind: Kind, id: &str) -> Result<Raw> {
        let read = self.store.require(ctx, kind, id).await;
        if kind == Kind::Runs {
            self.runs_read.add_permits(1);
        }
        read
    }
}

impl Transactions for Watched {
    fn atomic_dyn<'a>(
        &'a self,
        ctx: &'a Ctx,
        operation: &'a (dyn Fn(Ctx) -> Boxed<'a, Result<()>> + Send + Sync),
    ) -> Boxed<'a, Result<()>> {
        self.store.atomic_dyn(ctx, operation)
    }
}

fn answer(pull: Entry<Pull>) -> Result<Answer> {
    Ok(Answer::Record(Kind::Pulls, pull.object().clone()))
}

/// Two calls of one run's publication at the same time send it once, and a read-back asked for meanwhile joins it instead
/// of reading. All answer the pull request it made, which is recorded as a single call records it.
#[tokio::test]
async fn concurrent_calls_for_a_run_share_one_publication() {
    let case = first_publication();
    let Some((world, runs_read)) = Watched::start(case).await else { return };
    let (services, provider) = (Services::of(&world, case), Held::before(&world));
    let (ctx, delivery) = (&world.ctx, &services.delivery);
    let (project, run) = (&case.args.text("projectId"), &case.args.text("runId"));
    let actor = &world.user(&case.args.text("actor")).await;

    let later = async {
        provider.entered().await;
        assert!(delivery.is_publishing(run));
        runs_read.forget_permits(usize::MAX);
        let release = async {
            runs_read.acquire_many(2).await.expect("an open semaphore").forget();
            provider.release();
        };
        let publish = delivery.publish_run(ctx, actor, project, run);
        tokio::join!(publish, delivery.settle_run(ctx, actor, project, run), release)
    };
    let (first, (second, read_back, ())) = tokio::join!(delivery.publish_run(ctx, actor, project, run), later);
    let [first, second, read_back] = [first, second, read_back].map(|pull| pull.expect("the pull request"));
    assert_eq!((&second.value.id, &read_back.value.id), (&first.value.id, &first.value.id));
    assert_eq!(provider.sent.load(SeqCst), 1);
    assert!(!delivery.is_publishing(run));
    assert_eq!(world.differences(case, &answer(first)).await, Vec::<String>::new());
}

/// The first caller of a publication gives up and its context ends while the provider still has the write: the publication
/// goes on to its end by itself, and everything is recorded as if the caller had waited.
#[tokio::test]
async fn a_publication_goes_on_when_its_caller_goes_away() {
    let case = first_publication();
    let Some(world) = World::start(&FIXTURE, case).await else { return };
    let (services, provider) = (Services::of(&world, case), Held::before(&world));
    let (project, run) = (&case.args.text("projectId"), &case.args.text("runId"));
    let actor = &world.user(&case.args.text("actor")).await;

    let (ctx, caller) = world.ctx.with_cancel();
    tokio::select! {
        _ = services.delivery.publish_run(&ctx, actor, project, run) => panic!("nothing was held"),
        () = provider.entered() => {}
    }
    caller.cancel();
    assert!(services.delivery.is_publishing(run));

    provider.release();
    while services.delivery.is_publishing(run) {
        tokio::task::yield_now().await;
    }
    assert_eq!(provider.sent.load(SeqCst), 1);
    let pulls: Vec<Entry<Pull>> =
        records::listed(&world.ctx, &*world.context.store, None).await.expect("the pull requests");
    let [pull] = pulls.try_into().expect("one pull request");
    assert_eq!(world.differences(case, &answer(pull)).await, Vec::<String>::new());
}

/// The caller that started a publication stops waiting when its context ends, and the other one still gets the pull
/// request.
#[tokio::test]
async fn a_cancelled_caller_leaves_the_publication_to_the_others() {
    let case = first_publication();
    let Some((world, runs_read)) = Watched::start(case).await else { return };
    let (services, provider) = (Services::of(&world, case), Held::before(&world));
    let (project, run) = (&case.args.text("projectId"), &case.args.text("runId"));
    let actor = &world.user(&case.args.text("actor")).await;

    let (ctx, caller) = world.ctx.with_cancel();
    let first = async {
        let first = services.delivery.publish_run(&ctx, actor, project, run).await;
        assert!(first.is_err_and(|error| error.is(&Canceled)));
        provider.release();
    };
    let other = async {
        provider.entered().await;
        runs_read.forget_permits(usize::MAX);
        let cancel = async {
            runs_read.acquire().await.expect("an open semaphore").forget();
            caller.cancel();
        };
        tokio::join!(services.delivery.publish_run(&world.ctx, actor, project, run), cancel).0
    };
    let ((), other) = tokio::join!(first, other);
    assert_eq!(provider.sent.load(SeqCst), 1);
    assert_eq!(world.differences(case, &answer(other.expect("the pull request"))).await, Vec::<String>::new());
}

/// Two processes that publish the same run at the same time send it once. The one that finds the other's admitted write
/// only reads it back, and while the provider shows nothing of it yet, it answers `outcome_unknown` and sends nothing.
#[tokio::test]
async fn two_processes_send_one_publication() {
    let case = first_publication();
    let Some(world) = World::start(&FIXTURE, case).await else { return };
    let (services, other) = (Services::of(&world, case), Services::of(&world, case));
    let provider = Held::before(&world);
    let (project, run) = (&case.args.text("projectId"), &case.args.text("runId"));
    let actor = &world.user(&case.args.text("actor")).await;

    let second = async {
        provider.entered().await;
        provider.is_hidden.store(true, SeqCst);
        let answered = other.delivery.publish_run(&world.ctx, actor, project, run).await;
        let error = answered.expect_err("the other process's write is not to be seen yet");
        assert_eq!(failure(&error), Code::OutcomeUnknown.as_str());
        provider.is_hidden.store(false, SeqCst);
        provider.release();
    };
    let (first, ()) = tokio::join!(services.delivery.publish_run(&world.ctx, actor, project, run), second);
    first.expect("the pull request");
    assert_eq!(provider.sent.load(SeqCst), 1);
    assert!(!services.delivery.is_publishing(run));
}
