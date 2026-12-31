use std::future::{pending, ready};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use base::{Result, err};
use tokio::process::Command;
use tokio::time::{Instant, sleep};
use worker::{Controller, Failure};

/// A controller that takes `closes_in` to close, and what became of it.
#[derive(Clone, Default)]
struct Double {
    closes_in: Duration,
    is_stopped: Arc<AtomicBool>,
    is_closed: Arc<AtomicBool>,
}

#[async_trait]
impl Controller for Double {
    fn is_stopped(&self) -> bool {
        self.is_stopped.load(Ordering::SeqCst)
    }

    async fn close(&self) {
        sleep(self.closes_in).await;
        self.is_closed.store(true, Ordering::SeqCst);
    }
}

#[tokio::test(start_paused = true)]
async fn a_worker_that_is_told_to_stop_closes_within_its_limit() {
    for (closes_in, ended) in [(29, Ok(())), (31, Err(Failure::NotClosed))] {
        let double = Double { closes_in: Duration::from_secs(closes_in), ..Double::default() };
        let started = Instant::now();
        let stop = sleep(Duration::from_secs(100));
        assert_eq!(worker::run(ready(Ok(double.clone())), stop).await, ended);
        assert_eq!(double.is_closed.load(Ordering::SeqCst), ended.is_ok());
        assert_eq!(started.elapsed().as_secs(), 100 + closes_in.min(30));
    }
}

#[tokio::test(start_paused = true)]
async fn a_worker_whose_controller_stops_closes_and_fails() {
    let double = Double { closes_in: Duration::from_secs(60), ..Double::default() };
    let loses_its_lease = async {
        sleep(Duration::from_millis(1500)).await;
        double.is_stopped.store(true, Ordering::SeqCst);
        pending().await
    };
    assert_eq!(worker::run(ready(Ok(double.clone())), loses_its_lease).await, Err(Failure::Stopped));
    assert!(double.is_closed.load(Ordering::SeqCst));
}

#[tokio::test]
async fn a_worker_that_does_not_start_says_no_cause() {
    let start = ready(Err::<Double, _>(err!("a detail")));
    let failure = worker::run(start, pending()).await.unwrap_err();
    assert_eq!(failure.to_string(), "Worker startup failed.");
}

/// On AWS nothing resident runs.
#[tokio::test]
async fn the_program_does_not_start_in_lambda_or_without_its_settings() -> Result<()> {
    for lambda in [&[("AWS_LAMBDA_RUNTIME_API", "127.0.0.1:1")][..], &[]] {
        let mut program = Command::new(env!("CARGO_BIN_EXE_worker"));
        program.env_clear().env("MILO_DATA_DIR", "/nowhere").envs(lambda.iter().copied());
        let ended = program.output().await?;
        assert_eq!(ended.status.code(), Some(1));
        assert_eq!(String::from_utf8(ended.stderr)?, "Worker startup failed.\n");
    }
    Ok(())
}
