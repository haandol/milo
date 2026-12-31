use std::fmt;
use std::time::Duration;

use ctx::{Canceled, Ctx, DeadlineExceeded, Settled};
use tokio::time::Instant;

#[derive(Clone, Debug, PartialEq)]
struct Code(&'static str);

impl fmt::Display for Code {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for Code {}

#[tokio::test(start_paused = true)]
async fn a_derived_context_ends_with_the_one_it_came_from() {
    let (outer, cancel) = Ctx::background().with_cancel();
    let inner = outer.with_timeout(Duration::from_secs(60));
    assert!(inner.check().is_ok());
    cancel.cancel_because(Code("stopped"));
    cancel.cancel();
    assert!(inner.done().await.is(&Canceled));
    assert!(inner.cause().unwrap().is(&Code("stopped")));
    assert!(outer.ended().unwrap().is(&Canceled));
    assert!(outer.with_cancel().0.is_ended());
    assert!(!outer.without_cancel().is_ended());
}

#[tokio::test(start_paused = true)]
async fn a_deadline_ends_the_context_and_what_waits_in_it() {
    let started = Instant::now();
    let ctx = Ctx::background().with_timeout(Duration::from_secs(5));
    let shorter = ctx.with_timeout(Duration::from_secs(1));
    assert_eq!(ctx.with_timeout(Duration::from_secs(9)).deadline(), ctx.deadline());
    assert!(shorter.sleep(Duration::from_secs(3)).await.unwrap_err().is(&DeadlineExceeded));
    assert_eq!(started.elapsed(), Duration::from_secs(1));
    assert!(ctx.check().is_ok());
    assert_eq!(ctx.run(async { 7 }).await.unwrap(), 7);
    assert!(ctx.run(std::future::pending::<()>()).await.unwrap_err().is(&DeadlineExceeded));
    assert_eq!(started.elapsed(), Duration::from_secs(5));
    assert!(ctx.run(async { 7 }).await.is_err(), "a context that ended starts nothing");
}

#[tokio::test]
async fn dropping_the_guard_cancels_and_disarming_it_does_not() {
    let (ctx, guard) = Ctx::background().with_cancel();
    drop(guard);
    assert!(ctx.ended().unwrap().is(&Canceled));
    let (ctx, guard) = Ctx::background().with_cancel();
    guard.disarm();
    assert!(!ctx.is_ended());
}

#[test]
fn values_are_carried_by_type() {
    struct Transaction(u32);
    let ctx = Ctx::background().with_value(Transaction(1)).with_value("fence");
    let inner = ctx.with_value(Transaction(2));
    assert_eq!((inner.value::<Transaction>().unwrap().0, ctx.value::<Transaction>().unwrap().0), (2, 1));
    assert_eq!(inner.without_cancel().value::<&str>(), Some(&"fence"));
    assert!(ctx.value::<String>().is_none());
    assert_eq!(inner.values::<Transaction>().map(|value| value.0).collect::<Vec<_>>(), [2, 1]);
}

#[tokio::test(start_paused = true)]
async fn a_linked_context_ends_with_either() {
    for first in [true, false] {
        let (one, end_one) = Ctx::background().with_value(1_u8).with_cancel();
        let (other, end_other) = Ctx::background().with_cancel();
        let linked = one.linked(&other).with_timeout(Duration::from_secs(60));
        assert_eq!(linked.value::<u8>(), Some(&1));
        let waiting = tokio::spawn({
            let linked = linked.clone();
            async move { linked.done().await }
        });
        tokio::task::yield_now().await;
        if first { &end_one } else { &end_other }.cancel_because(Code("stopped"));
        assert!(waiting.await.unwrap().is(&Canceled));
        assert!(linked.cause().unwrap().is(&Code("stopped")));
        assert_eq!((one.is_ended(), other.is_ended()), (first, !first));
    }
    let short = Ctx::background().with_timeout(Duration::from_secs(1));
    let linked = Ctx::background().linked(&short);
    assert!(linked.done().await.is(&DeadlineExceeded));
}

#[tokio::test(start_paused = true)]
async fn work_goes_on_when_its_caller_stops_waiting() {
    let (sent, received) = tokio::sync::oneshot::channel();
    let ctx = Ctx::background().with_timeout(Duration::from_secs(1));
    let work = async move {
        tokio::time::sleep(Duration::from_secs(5)).await;
        let _ = sent.send(5);
    };
    assert!(ctx.settle(work).await.unwrap_err().is(&DeadlineExceeded));
    assert_eq!(received.await.unwrap(), 5);
    assert_eq!(Ctx::background().settle(async { 6 }).await.unwrap(), 6);
    assert!(ctx.settle(async { 6 }).await.is_err(), "a context that ended starts nothing");
}

#[tokio::test]
async fn settled_work_ends_although_nobody_waits_for_it() {
    let (sent, received) = tokio::sync::oneshot::channel();
    let work = Settled::spawn(async move {
        tokio::task::yield_now().await;
        let _ = sent.send(5);
        5
    });
    drop(work);
    assert_eq!(received.await.unwrap(), 5);
    assert_eq!(Settled::spawn(async { 6 }).join().await, 6);
}
