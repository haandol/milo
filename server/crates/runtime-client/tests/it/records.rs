//! The execution records, which another process and another release read.

use cruntime::{Nullable, RuntimeControlOperation as Operation, RuntimeObservationPhase as ReportedPhase};
use cstore::RuntimeExecutionState as State;
use domain::Code;
use jsjson::{Object, obj};
use ports::{Lifecycle, Runner};
use store::Kind;

use crate::fixture::{
    Fixture, ManualClock, OTHER_REVISION, allowing, assert_detached, background, change, over, perform, pinned,
    recorded, saved, step, until_answer, work,
};

const NOW: i64 = 1_700_000_000_000;

/// The one stored record with the identities a run draws replaced, as the recorded ones have them.
async fn normalized(f: &Fixture) -> String {
    let record = f.stored().await;
    let mut text = record.to_json();
    for (member, name) in [("inputDigest", "DIGEST"), ("sessionId", "SESSION"), ("id", "ID")] {
        text = text.replace(&record.text(member), name);
    }
    text
}

fn recorded_record(name: &str) -> String {
    recorded("typescript-runner.json").object("records").unwrap().text(name)
}

/// A runtime whose start already reports the modifying step.
fn reporting(f: &Fixture, completes: bool) {
    f.runtime.hold();
    f.runtime.on(Operation::Start, move |runtime, call| {
        runtime.normal(call)?;
        let id = call.work_id();
        runtime.observe(&id, |observed| observed.phase = Nullable::Value(ReportedPhase::Modifying));
        if completes { runtime.completed(&id, Object::new()) } else { runtime.report(&id) }
    });
}

#[tokio::test]
async fn work_that_completes_is_recorded_from_its_creation_to_its_collected_end() {
    let Some(f) = Fixture::new().await else { return };
    reporting(&f, true);
    let runner = f.runner_at(&ManualClock::at(NOW));
    runner.perform(&background(), change(), &Lifecycle::default()).await.unwrap();
    assert_eq!(normalized(&f).await, recorded_record("completed"));
}

#[tokio::test]
async fn work_left_running_is_recorded_with_its_start_and_reported_step() {
    let Some(f) = Fixture::new().await else { return };
    reporting(&f, false);
    let (detach, end) = step();
    let lifecycle = Lifecycle { detach: Some(detach), ..allowing(60_000.0) };
    let call = perform(&f.runner_at(&ManualClock::at(NOW)), change(), lifecycle);
    until_answer(|| async { f.records().await.iter().any(|record| record.state == State::Running) }).await;
    end.cancel();
    assert_detached(&over(call).await);
    assert_eq!(normalized(&f).await, recorded_record("running"));
}

/// The status reads went unanswered for the stall time: an unknown end with the unanswered span.
#[tokio::test]
async fn work_whose_reads_went_unanswered_is_recorded_with_an_unknown_end() {
    let Some(f) = Fixture::new().await else { return };
    reporting(&f, false);
    let clock = ManualClock::at(1_000_000);
    for operation in [Operation::Status, Operation::Cancel] {
        let clock = clock.clone();
        f.runtime.on(operation, move |_, _| {
            clock.advance(30_000);
            Err(Code::ProviderUnavailable.error())
        });
    }
    let stalling = pinned(work("change", 600_000.0), 120_000.0);
    let answer = f.runner_at(&clock).perform(&background(), stalling, &allowing(600_000.0)).await;
    crate::fixture::assert_code(&answer, Code::OutcomeUnknown);
    assert_eq!(normalized(&f).await, recorded_record("unanswered"));
}

/// Its authority was refused after its record was made.
#[tokio::test]
async fn work_that_was_never_sent_is_recorded_as_closed() {
    let Some(f) = Fixture::new().await else { return };
    let store = f.store.clone();
    f.authority.on_check(move || {
        let store = store.clone();
        async move {
            let records = store.list(&background(), Kind::RuntimeExecutions, None).await?;
            let is_sent = records.iter().any(|raw| raw.object().unwrap().text("state") == "sent");
            domain::ensure(!is_sent, Code::Forbidden)
        }
    });
    let runner = f.runner_at(&ManualClock::at(NOW));
    let answer = runner.perform(&background(), change(), &Lifecycle::default()).await;
    crate::fixture::assert_code(&answer, Code::Forbidden);
    assert_eq!(normalized(&f).await, recorded_record("unsent"));
}

/// An execution of an earlier image whose output recovery collects.
#[tokio::test]
async fn work_that_recovery_collected_is_recorded_with_its_end() {
    let Some(f) = Fixture::new().await else { return };
    let record = saved("old-work", obj! { "imageRevision" => OTHER_REVISION });
    f.put(&record).await;
    f.put_output(&record, obj! {});
    let runner = f.runner_at(&ManualClock::at(NOW));
    runner.recover(&background(), &Default::default(), std::sync::Arc::new(|_, _| {})).await.unwrap();
    assert_eq!(normalized(&f).await, recorded_record("recovered"));
}
