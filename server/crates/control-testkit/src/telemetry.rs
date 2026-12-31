use std::sync::{Mutex, MutexGuard, PoisonError};

use async_trait::async_trait;
use ctx::Ctx;
use telemetry::{Batch, Point, Port, Span, Value};

use crate::Hook;

/// An exporting telemetry port that keeps what it was given.
#[derive(Default)]
pub struct RecordingTelemetry {
    batches: Mutex<Vec<Batch>>,
    flushes: Mutex<usize>,
    /// Runs in each flush.
    pub flushed: Hook<(), ()>,
}

impl RecordingTelemetry {
    pub fn new() -> RecordingTelemetry {
        RecordingTelemetry::default()
    }

    fn kept(&self) -> MutexGuard<'_, Vec<Batch>> {
        self.batches.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn batches(&self) -> Vec<Batch> {
        self.kept().clone()
    }

    /// The points of the metric, in the order they were given.
    pub fn points(&self, name: &str) -> Vec<Point> {
        let batches = self.kept();
        batches.iter().flat_map(|batch| &batch.points).filter(|point| point.name == name).cloned().collect()
    }

    /// The spans of runs with the name, in the order they were given.
    pub fn spans(&self, name: &str) -> Vec<Span> {
        let batches = self.kept();
        batches.iter().flat_map(|batch| &batch.spans).filter(|span| span.name == name).cloned().collect()
    }

    /// Forgets what it was given so far.
    pub fn clear(&self) {
        self.kept().clear();
    }

    pub fn flushes(&self) -> usize {
        *self.flushes.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[async_trait]
impl Port for RecordingTelemetry {
    fn enabled(&self) -> bool {
        true
    }

    fn region(&self) -> Option<&str> {
        Some("ap-northeast-1")
    }

    fn emit(&self, batch: Batch) {
        self.kept().push(batch);
    }

    async fn flush(&self) {
        *self.flushes.lock().unwrap_or_else(PoisonError::into_inner) += 1;
        if let Some(flush) = self.flushed.asked(|| ()) {
            flush.await.expect("the test's flush");
        }
    }

    async fn query(&self, _: &Ctx, _: &str) -> Value {
        Value::Unknown("recording".to_owned())
    }
}
