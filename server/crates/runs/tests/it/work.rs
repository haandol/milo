//! One run of a recorded call on a service whose runner and source provider the test plays, for what no recording holds:
//! two steps at once, late results, stops, restarts and lost writes.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use base::Result;
use cstore::{Run, RunKind, RunStatus, WorkRequest};
use ctx::Ctx;
use domain::{Code, RequestHeld, WriteContention, ensure, fail};
use jsjson::{Object, Value, obj};
use platform::Dependencies;
use ports::{ModelCallRound, Runner, StepOutcome};
use projects::DecisionApprovals;
use records::Entry;
use replaytest::ports::Trackers;
use replaytest::{RecordedSource, Time, World};
use requests::{is_held, relevant_decision_basis, wants_no_change};
use runs::{RunFollower, Runs};
use store::{Store, atomic};
use storetest::Table;
use tokio::time::{Instant, sleep};

use crate::gated_runner::GatedRunner;
use crate::recording::{Call, RECORDING};

/// The records a recorded call started from at its time, and the runs over them.
pub struct Work<R = GatedRunner> {
    pub world: World,
    pub source: Arc<RecordedSource>,
    pub runner: Arc<R>,
    pub publisher: Arc<Publisher>,
    pub runs: Arc<Runs>,
    pub run_id: String,
}

/// The first recorded execution of a baseline that completed with one call of the runner and no follower but its observer.
pub static BASELINE: LazyLock<Call> = LazyLock::new(|| {
    RECORDING.first(|call| {
        let Call { case, args, replay } = call;
        let is_plain = case.call == "execute" && case.failure.is_none() && !case.source.is_empty();
        let [asked] = &*replay.runner else { return false };
        let is_performed = asked.operation == "perform" && asked.failed.failure.is_none();
        let states = [case.before, case.after].map(|state| RECORDING.run(call, state));
        let [Some(before), Some(after)] = states else { return false };
        is_plain
            && is_performed
            && !args.step.resuming
            && replay.hooks.iter().all(|told| told.hook == "onEnded")
            && before.kind == RunKind::Baseline
            && before.status == RunStatus::Running
            && after.status == RunStatus::Completed
    })
});

/// The first recorded execution that planned, built and evaluated a change once and then published it.
pub static CHANGE: LazyLock<Call> = LazyLock::new(|| {
    RECORDING.first(|call| {
        let Call { case, args, replay } = call;
        case.call == "execute"
            && case.failure.is_none()
            && !case.source.is_empty()
            && !args.step.resuming
            && replay.runner.len() == 3
            && replay.hooks.iter().any(|told| told.hook == "onChange")
            && RECORDING.run(call, case.after).is_some_and(|after| after.status == RunStatus::Completed)
    })
});

/// Publishes a change as the delivery does, with a pull request as the run's result, and hears the rounds told for their
/// traces. The run keeps the status its work ended in, and failed work its stage too, for the tests to see.
pub struct Publisher {
    store: Arc<Store>,
    published: AtomicUsize,
    traced: Mutex<Vec<String>>,
    /// Whether its writes are lost to contention.
    is_contended: AtomicBool,
    /// Whether the ticket holds the request as its change is about to be published.
    holds: AtomicBool,
    /// Why it refuses to publish, if it does.
    refusal: Mutex<Option<Code>>,
    /// Whether it fails once the publication is recorded.
    fails_late: AtomicBool,
}

impl Publisher {
    pub fn published(&self) -> usize {
        self.published.load(Ordering::SeqCst)
    }

    /// The executions whose rounds it heard of, in order.
    pub fn traced(&self) -> Vec<String> {
        self.traced.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    pub fn set_contended(&self, is_contended: bool) {
        self.is_contended.store(is_contended, Ordering::SeqCst);
    }

    /// Lets the ticket hold the request as its change is about to be published.
    pub fn hold_next(&self) {
        self.holds.store(true, Ordering::SeqCst);
    }

    /// Lets it refuse, with the code, whatever no hold keeps back.
    pub fn refuse(&self, code: Code) {
        *self.refusal.lock().unwrap_or_else(PoisonError::into_inner) = Some(code);
    }

    /// Lets it fail once the publication is recorded.
    pub fn fail_late(&self) {
        self.fails_late.store(true, Ordering::SeqCst);
    }

    /// Changes the request's hold; null for none.
    pub async fn set_hold(&self, ctx: &Ctx, request_id: &str, hold: Value) {
        let (store, hold) = (&*self.store, &hold);
        let written = atomic(store, ctx, |ctx| async move {
            let request = records::required::<WorkRequest>(&ctx, store, request_id).await?;
            let next = request.object().clone().with("hold", hold.clone());
            records::put::<WorkRequest>(&ctx, store, next, request.value.revision).await.map(drop)
        });
        written.await.expect("the request's hold");
    }
}

#[async_trait]
impl RunFollower for Publisher {
    async fn change_ended(&self, ctx: &Ctx, run: &Run) -> Result<()> {
        if self.is_contended.load(Ordering::SeqCst) {
            Err(WriteContention)?;
        }
        let store = &*self.store;
        let request_id = run.request_id.as_deref().expect("the change's request");
        if self.holds.swap(false, Ordering::SeqCst) {
            self.set_hold(ctx, request_id, obj! { "reason" => "inactive", "since" => 1 }.into()).await;
        }
        let request = records::required::<WorkRequest>(ctx, store, request_id).await?.value;
        if let Some(code) = *self.refusal.lock().unwrap_or_else(PoisonError::into_inner) {
            return fail(code);
        }
        ensure(!wants_no_change(ctx, store, &request).await?, Code::Cancelled)?;
        if is_held(ctx, store, &request).await? {
            Err(RequestHeld)?;
        }
        if run.result_id.is_some() {
            // The same changes are on its pull request already: the delivery only reads that back.
            return Ok(());
        }
        let recording = atomic(store, ctx, |ctx| async move {
            let current = records::required::<Run>(&ctx, store, &run.id).await?;
            let stage = match (run.status, &*run.stage) {
                (RunStatus::Completed, _) => "published",
                (_, "publication_waiting") => "draft_published",
                (_, ended) => ended,
            };
            let published = current.object().clone().with("resultId", "pull-1").with("stage", stage);
            records::put::<Run>(&ctx, store, published, current.value.revision).await.map(drop)
        });
        recording.await?;
        self.published.fetch_add(1, Ordering::SeqCst);
        ensure(!self.fails_late.load(Ordering::SeqCst), Code::NotReady)
    }

    async fn round_recorded(&self, _: &Ctx, _: &Run, round: ModelCallRound) -> Result<()> {
        self.traced.lock().unwrap_or_else(PoisonError::into_inner).push(round.work_id);
        Ok(())
    }
}

impl Work {
    /// A change that `conductor` conducts and whose runner answers at once.
    pub async fn change(edit: impl FnOnce(&mut Object)) -> Option<Work> {
        let table = Arc::new(Table::create().await?);
        Some(Work::change_on(table, edit).await)
    }

    pub async fn change_on(table: Arc<Table>, edit: impl FnOnce(&mut Object)) -> Work {
        let work = Work::on(table, &CHANGE, |run| {
            conducted_by("conductor")(run);
            edit(run);
        })
        .await;
        work.runner.open();
        work
    }

    /// The call's work on a table of the test's own, its run changed by `edit`; None skips the test.
    pub async fn start(call: &Call, edit: impl FnOnce(&mut Object)) -> Option<Work> {
        let table = Arc::new(Table::create().await?);
        Some(Work::on(table, call, edit).await)
    }

    pub async fn on(table: Arc<Table>, call: &Call, edit: impl FnOnce(&mut Object)) -> Work {
        let results = call.replay.runner.iter().map(|asked| asked.answer.clone()).collect();
        Work::executed_by(Arc::new(GatedRunner::answering(results)), table, call, edit).await
    }
}

impl<R: Runner + 'static> Work<R> {
    /// The call's work on the table with a runner of the test's own.
    pub async fn executed_by(
        runner: Arc<R>,
        table: Arc<Table>,
        call: &Call,
        edit: impl FnOnce(&mut Object),
    ) -> Work<R> {
        let Call { case, args, replay } = call;
        let source = Arc::new(RecordedSource::steady(case.source.clone(), Time::new(case.now)));
        // What the trackers are asked beyond the recording is no concern of these tests.
        let trackers = Trackers { capabilities: replay.capabilities.clone(), note: Arc::new(|_| {}) };
        let world = World::on(table, &RECORDING.fixture, case, |all| Dependencies {
            source: Some(source.clone()),
            runner: Some(runner.clone()),
            events: Some(Arc::new(trackers)),
            decision_basis: Some(Arc::new(relevant_decision_basis)),
            ..all
        })
        .await;
        let publisher = Arc::new(Publisher {
            store: world.store.clone(),
            published: AtomicUsize::new(0),
            traced: Mutex::default(),
            is_contended: AtomicBool::new(false),
            holds: AtomicBool::new(false),
            refusal: Mutex::default(),
            fails_late: AtomicBool::new(false),
        });
        let runs = service(&world, &publisher);
        let work = Work { world, source, runner, publisher, runs, run_id: args.run_id.clone() };
        if !work.run_id.is_empty() {
            work.edit(edit).await;
        }
        work
    }

    /// The runs over the same records and ports, as another process holds them.
    pub fn another_service(&self) -> Arc<Runs> {
        service(&self.world, &self.publisher)
    }

    /// Changes the run as it is stored, as another process does.
    pub async fn edit(&self, change: impl FnOnce(&mut Object)) -> Run {
        let mut run = self.stored().await.object().clone();
        let expected = run.number("revision").expect("the run's revision");
        change(&mut run);
        self.put::<Run>(run, expected).await
    }

    /// Writes the record as another process does, 0 for a new one.
    pub async fn put<T: cstore::Document + Send>(&self, record: Object, expected: f64) -> T {
        let (store, record) = (&*self.world.store, &record);
        let written = atomic(store, &self.world.ctx, |ctx| async move {
            records::put::<T>(&ctx, store, record.clone(), expected).await
        });
        written.await.expect("the written record").value
    }

    pub async fn stored(&self) -> Entry<Run> {
        self.record(&self.run_id).await
    }

    pub async fn record<T: cstore::Document>(&self, id: &str) -> Entry<T> {
        records::required(&self.world.ctx, &*self.world.store, id).await.expect("the stored record")
    }

    pub async fn run(&self) -> Run {
        self.stored().await.value
    }

    /// How many times the run's result was recorded.
    pub async fn accepted(&self) -> usize {
        let audit = self.world.table.state().await.audit;
        audit.iter().filter(|entry| entry.action == "run.result_recorded" && entry.target_id == self.run_id).count()
    }

    pub async fn advance(&self, conductor: &str, slice_ms: i64) -> StepOutcome {
        self.runs.advance(&self.world.ctx, &self.run_id, conductor, slice_ms).await.expect("the step")
    }

    /// Makes the conductor's steps until it ends, and answers the run as they left it.
    pub async fn conducted_to_its_end(&self, conductor: &str) -> Run {
        for _ in 0..80 {
            if self.advance(conductor, 20_000).await == StepOutcome::End {
                return self.run().await;
            }
        }
        panic!("the conductor never ends");
    }

    /// Lets the service claim what may start, and waits for the work it starts.
    pub async fn pass(&self) -> Run {
        self.runs.tick(&self.world.ctx).await.expect("the pass");
        self.runs.idle(&self.world.ctx).await.expect("the end of the work");
        self.run().await
    }
}

/// Waits until nothing these runs started is left running, not even an execution whose step no longer waits for it.
pub async fn settled(runs: &Arc<Runs>) {
    let limit = Instant::now() + Duration::from_secs(30);
    while Arc::strong_count(runs) > 1 {
        assert!(Instant::now() < limit, "the service's work never ends");
        sleep(Duration::from_millis(5)).await;
    }
}

fn service(world: &World, publisher: &Arc<Publisher>) -> Arc<Runs> {
    let runs = Runs::new(world.context.clone(), Arc::new(DecisionApprovals::new(world.context.clone())));
    runs.follow(Arc::downgrade(publisher) as _);
    runs
}

/// Gives the run this allowance, in place of these limits of its profile's.
pub fn limited_to(limits: &[(&str, f64)]) -> impl Fn(&mut Object) {
    move |run| {
        let profile = run.object_mut("profile").expect("the run's profile");
        let own = profile.object_mut("limits").expect("the profile's limits");
        for (limit, value) in limits {
            own.set(*limit, *value);
        }
        let own = own.clone();
        run.set("budget", obj! { "id" => run.text("id"), "limits" => own });
    }
}

/// Gives the run this confirmed conductor.
pub fn conducted_by(conductor: &str) -> impl Fn(&mut Object) {
    move |run| {
        let since = run.member("updatedAt").clone();
        run.set(
            "conductor",
            obj! { "id" => conductor, "since" => since, "confirmed" => true, "step" => Value::Null },
        );
    }
}
