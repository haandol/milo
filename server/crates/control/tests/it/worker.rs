//! The resident worker of a local installation, over parts that count what they are asked for.

use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex, PoisonError};

use async_trait::async_trait;
use base::Result;
use control::{Worker, WorkerParts, WorkerWork};
use control_loop::ControllerWork;
use control_testkit::Gate;
use ctx::{Ctx, Settled};
use domain::{Code, code_of, fail};
use persistence::Environment;

/// Notes what the worker asks for. A pass of the control loop waits at the gate, and then fails as it is told.
struct Parts {
    asked: Mutex<Vec<&'static str>>,
    passes: AtomicUsize,
    gate: Gate,
    failure: Option<Code>,
}

impl Parts {
    fn new(failure: Option<Code>) -> Arc<Parts> {
        Arc::new(Parts { asked: Mutex::default(), passes: AtomicUsize::new(0), gate: Gate::closed(), failure })
    }

    async fn ask(&self, what: &'static str) {
        self.asked.lock().unwrap_or_else(PoisonError::into_inner).push(what);
    }

    /// What was asked for since the last time.
    fn asked(&self) -> Vec<&'static str> {
        std::mem::take(&mut *self.asked.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

#[async_trait]
impl WorkerParts for Parts {
    async fn recover_runs(&self, _: &Ctx) -> Result<()> {
        self.ask("recover runs").await;
        Ok(())
    }

    async fn recover_jobs(&self, _: &Ctx) -> Result<()> {
        self.ask("recover jobs").await;
        Ok(())
    }

    async fn tick_runs(&self, _: &Ctx) -> Result<()> {
        self.ask("tick runs").await;
        Ok(())
    }

    async fn tick_jobs(&self, _: &Ctx) -> Result<()> {
        self.ask("tick jobs").await;
        Ok(())
    }

    async fn reconcile(&self, _: &Ctx) -> Result<()> {
        self.passes.fetch_add(1, SeqCst);
        self.gate.passed().await;
        self.failure.map_or(Ok(()), fail)
    }

    async fn close_runs(&self, _: &Ctx) -> Result<()> {
        self.ask("close runs").await;
        Ok(())
    }

    async fn close_jobs(&self, _: &Ctx) -> Result<()> {
        self.ask("close jobs").await;
        Ok(())
    }

    async fn close_runner(&self) {
        self.ask("close runner").await;
    }
}

/// Lets every other task go on until it waits.
async fn others_wait() {
    tokio::time::sleep(std::time::Duration::from_millis(1)).await;
}

#[tokio::test(start_paused = true)]
async fn it_goes_on_admitting_work_while_a_pass_of_the_control_loop_waits() {
    let (ctx, parts) = (Ctx::background(), Parts::new(None));
    let work = Arc::new(WorkerWork::new(parts.clone()));
    for _ in 0..2 {
        work.tick(&ctx).await.unwrap();
        others_wait().await;
        assert_eq!(parts.asked(), ["tick runs", "tick jobs"]);
        assert_eq!(parts.passes.load(SeqCst), 1);
    }
    // The end waits for the pass under way.
    let closed = Arc::new(AtomicUsize::new(0));
    let closing = Settled::spawn({
        let (work, closed, ctx) = (work.clone(), closed.clone(), ctx.clone());
        async move {
            work.close(&ctx).await.unwrap();
            closed.store(1, SeqCst);
        }
    });
    others_wait().await;
    assert_eq!((parts.asked(), closed.load(SeqCst)), (vec!["close runs", "close jobs"], 0));
    parts.gate.open();
    closing.join().await;
    // Nothing is admitted from then on.
    work.tick(&ctx).await.unwrap();
    others_wait().await;
    assert!(parts.asked().is_empty());
    assert_eq!(parts.passes.load(SeqCst), 1);
}

#[tokio::test(start_paused = true)]
async fn a_failed_pass_of_the_control_loop_fails_the_next_tick() {
    let (ctx, parts) = (Ctx::background(), Parts::new(Some(Code::ProviderUnavailable)));
    parts.gate.open();
    let work = WorkerWork::new(parts.clone());
    work.recover(&ctx).await.unwrap();
    assert_eq!(parts.asked(), ["recover runs", "recover jobs"]);
    work.tick(&ctx).await.unwrap();
    others_wait().await;
    assert_eq!(parts.asked(), ["tick runs", "tick jobs"]);
    assert_eq!(code_of(&work.tick(&ctx).await.unwrap_err()), Code::ProviderUnavailable);
    assert!(parts.asked().is_empty());
    work.stop(&ctx).await.unwrap();
    assert_eq!(parts.asked(), ["close runner"]);
}

async fn start_failure(environment: &[(&str, &str)]) -> base::Error {
    let environment = environment.iter().copied().collect::<Environment>();
    let started = Worker::start(&Ctx::background(), &environment).await;
    started.err().expect("no worker")
}

#[tokio::test]
async fn it_does_not_start_in_production() {
    // Nothing else of the environment is right, which would fail otherwise.
    let failure = start_failure(&[("MILO_ENVIRONMENT", "production"), ("MILO_TABLE", "")]).await;
    assert_eq!(code_of(&failure), Code::NotReady);
}

#[tokio::test]
async fn a_worker_that_cannot_be_assembled_says_no_cause() {
    let failure = start_failure(&[
        ("MILO_ENVIRONMENT", "development"),
        ("MILO_DYNAMODB_ENDPOINT", "http://private-user:private-secret@127.0.0.1:1"),
        ("MILO_ENCRYPTION_KEY", &"1".repeat(65)),
    ])
    .await;
    // Nor do its details, which hold the causes of an error.
    assert_eq!(format!("{failure:?}"), "\"worker initialization failed\"");
}
