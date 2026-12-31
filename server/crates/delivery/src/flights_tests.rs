//! Which calls for a run share its work.

use std::future::{Ready, pending};

use base::Result;
use cstore::Pull;
use ctx::Ctx;
use domain::{Code, code_of};
use records::Entry;
use tokio::sync::oneshot;

use crate::fixtures::cases;
use crate::flights::{Flight, Flights};

const RUN: &str = "run-1";

fn pull() -> Entry<Pull> {
    let pull = cases("pulls").next().and_then(|case| case.object("pull")).expect("a pull request");
    Entry::read(pull.to_json().into()).expect("a pull request")
}

/// Work that a joined call must not start.
fn unwanted(_: Ctx) -> Ready<Result<Entry<Pull>>> {
    panic!("the call started work of its own");
}

/// Starts a flight of the run that lands once told to.
async fn start(
    flights: &Flights,
    flight: Flight,
) -> (oneshot::Sender<()>, tokio::task::JoinHandle<Result<Entry<Pull>>>) {
    let (land, told) = oneshot::channel::<()>();
    let flights = flights.clone();
    let (started, has_started) = oneshot::channel::<()>();
    let call = tokio::spawn(async move {
        let work = |_| async move {
            started.send(()).expect("the test waits");
            told.await.expect("the test tells it to land");
            Ok(pull())
        };
        flights.join(&Ctx::background(), flight, RUN, work).await
    });
    has_started.await.expect("the flight starts");
    (land, call)
}

#[tokio::test]
async fn a_call_joins_the_publication_in_progress() {
    let flights = Flights::default();
    let (land, first) = start(&flights, Flight::Publication).await;
    let ctx = &Ctx::background();
    let joined = async {
        let publication = flights.join(ctx, Flight::Publication, RUN, unwanted);
        let read_back = flights.join(ctx, Flight::ReadBack, RUN, unwanted);
        let (publication, read_back, _) = tokio::join!(publication, read_back, async { land.send(()) });
        [publication, read_back].map(|landed| landed.expect("the pull request").value)
    };
    assert_eq!(joined.await, [pull().value, pull().value]);
    assert_eq!(first.await.expect("the first call").expect("the pull request").value, pull().value);
    assert!(!flights.has(RUN));
}

/// A read-back may answer that nothing was sent, which a publication must not take for its own outcome.
#[tokio::test]
async fn a_publication_does_not_join_a_read_back() {
    let flights = Flights::default();
    let (land, read_back) = start(&flights, Flight::ReadBack).await;
    let work = |_| async { Err(Code::Conflict.error()) };
    let published = flights.join(&Ctx::background(), Flight::Publication, RUN, work).await;
    assert_eq!(code_of(&published.expect_err("its own outcome")), Code::Conflict);
    assert!(flights.has(RUN), "the read-back goes on");
    land.send(()).expect("the read-back waits");
    read_back.await.expect("the call").expect("the pull request");
    assert!(!flights.has(RUN));
}

#[tokio::test]
async fn the_flights_of_two_runs_are_apart() {
    let flights = Flights::default();
    let (_land, _first) = start(&flights, Flight::Publication).await;
    assert!(flights.has(RUN) && !flights.has("run-2"));
    let work = |_| async { Ok(pull()) };
    flights.join(&Ctx::background(), Flight::Publication, "run-2", work).await.expect("the other run's work");
}

/// Every caller gets an answer, and the run can be published again.
#[tokio::test]
async fn a_flight_that_panics_fails_its_callers() {
    let flights = Flights::default();
    let ctx = &Ctx::background();
    let crash = |_| async { panic!("the flight crashes") };
    let crashed = flights.join(ctx, Flight::Publication, RUN, crash).await;
    assert_eq!(code_of(&crashed.expect_err("no pull request")), Code::InternalError);
    assert!(!flights.has(RUN));
    let again = flights.join(ctx, Flight::Publication, RUN, |_| async { Ok(pull()) }).await;
    assert_eq!(again.expect("the pull request").value, pull().value);
}

#[tokio::test]
async fn a_call_whose_context_has_ended_starts_nothing() {
    let flights = Flights::default();
    let (ctx, cancel) = Ctx::background().with_cancel();
    cancel.cancel();
    flights.join(&ctx, Flight::Publication, RUN, unwanted).await.expect_err("the call has ended");
    assert!(!flights.has(RUN));
}

/// The flight goes on without the context of the call that started it, up to its deadline.
#[tokio::test]
async fn a_flight_keeps_its_callers_deadline_and_not_its_cancellation() {
    let flights = Flights::default();
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(600);
    let (ctx, cancel) = Ctx::background().with_deadline(deadline).with_cancel();
    let (give, given) = oneshot::channel();
    let work = |ctx: Ctx| async move {
        give.send(ctx).expect("the test waits");
        pending().await
    };
    let call = async {
        flights.join(&ctx, Flight::Publication, RUN, work).await.expect_err("the call has ended");
    };
    let end = async {
        let flown = given.await.expect("the flight's context");
        cancel.cancel();
        flown
    };
    let ((), flown) = tokio::join!(call, end);
    assert_eq!(flown.deadline(), Some(deadline));
    assert!(!flown.is_ended() && flights.has(RUN));
}
