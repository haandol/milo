//! Observation never changes the work: what fails while Milo observes loses only the data.

use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use base::Result;
use cruntime::ModelCall;
use cstore::{Pull, Run, RunKind, RunStatus};
use ctx::Ctx;
use domain::Code;
use observability::{FactoryTelemetry, RunStop, TELEMETRY_WAIT};
use platform::{Context, Dependencies, RunEndObserver, StateStore};
use ports::ModelCallRound;
use rules::telemetry::AlarmMetrics;
use store::{Boxed, Kind, Redactor, Transactions};
use storetest::Document;
use telemetry::{Batch, Port, Value};

use crate::support::{Kept, NoRecords, World};

/// A port whose every operation panics, and how often it was called.
#[derive(Default)]
struct Broken(AtomicUsize);

impl Broken {
    fn fail(&self) -> ! {
        self.0.fetch_add(1, SeqCst);
        panic!("telemetry is broken")
    }
}

#[async_trait]
impl Port for Broken {
    fn enabled(&self) -> bool {
        true
    }

    fn region(&self) -> Option<&str> {
        None
    }

    fn emit(&self, _: Batch) {
        self.fail()
    }

    async fn flush(&self) {
        self.fail()
    }

    async fn query(&self, _: &Ctx, _: &str) -> Value {
        self.fail()
    }
}

fn round() -> ModelCallRound {
    let call = ModelCall { model: "model-1".to_owned(), started_at: 1, duration_ms: 1, ..ModelCall::default() };
    ModelCallRound { work_id: "work-1".to_owned(), model: None, calls: vec![call], interrupted: false }
}

#[tokio::test]
async fn work_goes_on_when_everything_that_observes_it_panics() {
    let Some(world) = World::start().await else { return };
    let ctx = &world.ctx;
    world.edit(Kind::Runs, &world.run_id, |run| run.with("status", "running")).await;
    let port = Arc::new(Broken::default());
    let written = Arc::new(Mutex::new(Vec::new()));
    let lines = written.clone();
    let dependencies = Dependencies {
        telemetry: port.clone(),
        alarm_metrics: AlarmMetrics::to("milo", |_| panic!("the alarm metrics are broken")),
        operations_log: Some(Arc::new(move |entry| {
            lines.lock().unwrap().push(entry.event);
            panic!("the log is broken")
        })),
        ..world.dependencies()
    };
    let context = Arc::new(Context::new(dependencies).expect("a context"));
    let telemetry = Arc::new(FactoryTelemetry::new(context.clone()));
    let observer: Arc<dyn RunEndObserver> = telemetry.clone();
    context.observe_run_ends(Arc::downgrade(&observer));

    // A feature's write ends the run: it is recorded, although its cost line is lost.
    let run = world.record(Kind::Runs, &world.run_id).await;
    let revision = run.number("revision").expect("a revision") as i64;
    world.put(&*context.store, Kind::Runs, run.with("status", "completed"), revision).await;
    let run = world.record(Kind::Runs, &world.run_id).await;
    assert_eq!((run.text("status"), run.number("revision")), ("completed".to_owned(), Some((revision + 1) as f64)));
    assert_eq!(*written.lock().unwrap(), ["run.cost"]);

    // Every other observation returns to the work it follows, and writes nothing.
    let before = world.table.everything().await;
    let run: Run = cstore::decode(run.to_json().as_bytes()).expect("a run");
    let pull = world.record(Kind::Pulls, &world.pull_id).await;
    let pull: Pull = cstore::decode(pull.to_json().as_bytes()).expect("a pull request");
    telemetry.run_stopped(&run, RunStop { started: Some(1.0), earlier_rounds: 0, ended: true, first_end: true });
    telemetry.merged(&pull);
    telemetry.flaky_ci(&pull, 1);
    telemetry.round_recorded(ctx, &run, &round()).await;
    telemetry.validation_round(ctx, &world.project_id, "policy-1", 1.0, &[], &round()).await;
    telemetry.snapshot(ctx).await.expect("the gauges");
    telemetry.alarm_snapshot(ctx).await.expect("the alarm gauges");
    telemetry.send(TELEMETRY_WAIT).await;
    assert_eq!(port.0.load(SeqCst), 8, "the end's two batches, and one of each other call but the alarm gauges");
    assert_eq!(world.table.everything().await, before);
}

/// A store whose secrets cannot be read.
struct NoSecrets(fn() -> Result<Redactor>);

impl Transactions for NoSecrets {
    fn atomic_dyn<'a>(
        &'a self,
        ctx: &'a Ctx,
        operation: &'a (dyn Fn(Ctx) -> Boxed<'a, Result<()>> + Send + Sync),
    ) -> Boxed<'a, Result<()>> {
        NoRecords.atomic_dyn(ctx, operation)
    }
}

#[async_trait]
impl StateStore for NoSecrets {
    fn inner(&self) -> &dyn StateStore {
        &NoRecords
    }

    async fn redactor(&self, _: &Ctx, _: &str) -> Result<Redactor> {
        (self.0)()
    }
}

#[tokio::test]
async fn a_round_that_cannot_be_redacted_is_not_sent() {
    let ctx = &Ctx::background();
    let run = Run::new(RunKind::Change, RunStatus::Running);
    for redactor in [|| Err(Code::InternalError.into()), || panic!("the secrets are broken")] {
        let port = Arc::new(Kept::default());
        let store = Arc::new(NoSecrets(redactor));
        let dependencies = Dependencies { telemetry: port.clone(), ..Dependencies::new(store) };
        let telemetry = FactoryTelemetry::new(Arc::new(Context::new(dependencies).expect("a context")));
        telemetry.round_recorded(ctx, &run, &round()).await;
        telemetry.validation_round(ctx, "project-1", "policy-1", 1.0, &[], &round()).await;
        assert_eq!(port.batches(), []);
    }
}

#[tokio::test]
async fn an_installation_that_observes_nothing_reads_nothing() {
    // Any read of this store fails the test.
    let ctx = &Ctx::background();
    let context = Arc::new(Context::new(Dependencies::new(Arc::new(NoRecords))).expect("a context"));
    let telemetry = FactoryTelemetry::new(context);
    let run = Run { request_id: Some("request-1".to_owned()), ..Run::new(RunKind::Change, RunStatus::Completed) };
    telemetry.snapshot(ctx).await.expect("no gauges");
    telemetry.alarm_snapshot(ctx).await.expect("no alarm gauges");
    telemetry.round_recorded(ctx, &run, &round()).await;
    telemetry.validation_round(ctx, "project-1", "policy-1", 1.0, &[], &round()).await;
    telemetry.run_ended(ctx, &run).await;
}

#[tokio::test]
async fn records_that_cannot_be_read_send_no_gauges() {
    let Some(world) = World::start().await else { return };
    let broken = Document::new(Kind::Runs.as_str(), "run-2", &world.project_id, 1, r#"{"id":7}"#);
    world.table.write(&[broken]).await;
    let port = Arc::new(Kept::default());
    let lines: Arc<Mutex<Vec<String>>> = Arc::default();
    let sink = lines.clone();
    let dependencies = Dependencies {
        telemetry: port.clone(),
        alarm_metrics: AlarmMetrics::to("milo", move |line| sink.lock().unwrap().push(line.to_owned())),
        ..world.dependencies()
    };
    let telemetry = FactoryTelemetry::new(Arc::new(Context::new(dependencies).expect("a context")));
    let before = world.table.everything().await;
    // The dispatcher pass is told, for its log; guessed gauges would silence the installation's alarms.
    assert!(telemetry.snapshot(&world.ctx).await.is_err());
    assert!(telemetry.alarm_snapshot(&world.ctx).await.is_err());
    assert_eq!((port.batches(), lines.lock().unwrap().len()), (Vec::new(), 0));
    assert_eq!(world.table.everything().await, before);

    // The next pass, however soon, queues the gauges that the failed one did not.
    world.table.remove(Kind::Runs.as_str(), "run-2").await;
    telemetry.snapshot(&world.ctx).await.expect("the gauges");
    assert_eq!(port.batches().len(), 1);
}
