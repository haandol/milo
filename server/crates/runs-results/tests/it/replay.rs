//! Every recorded acceptance made again.

use std::sync::Arc;

use base::{Result, err};
use domain::ModelOutputRejected;
use futures::FutureExt;
use replaytest::{Answer, Case, World, replay};
use store::Kind;

use crate::recording::{RECORDING, is_canonical, is_rejected};
use crate::scene::{Watched, make, results_over};

#[tokio::test(flavor = "multi_thread")]
async fn every_result_is_accepted_or_refused_as_recorded() {
    let differences = replay(&RECORDING, is_canonical, |all| all, accept).await;
    assert!(differences.is_empty(), "{} differences\n{}", differences.len(), differences.join("\n"));
}

async fn accept(case: &Case, world: &World) -> Result<Answer> {
    let accepted = make(&world.ctx, &results_over(world.store.clone(), case), case).await;
    let is_refused_as_malformed = accepted.as_ref().is_err_and(|error| error.has::<ModelOutputRejected>());
    assert_eq!(is_refused_as_malformed, is_rejected(case), "{}", case.test);
    assert_audits_in_order(case, world).await;
    accepted.map(|()| Answer::Compared)
}

/// The replay compares the entries of an acceptance and not their order.
async fn assert_audits_in_order(case: &Case, world: &World) {
    let written: Vec<String> = world.table.state().await.audit.into_iter().map(|entry| entry.action).collect();
    let recorded: Vec<&str> = case.audits.iter().flatten().map(|entry| &*entry.action).collect();
    assert_eq!(written, recorded, "{}", case.test);
}

/// An acceptance is one transaction. When the run's own write fails, as for a server that stops after the writes of the
/// baseline, the model, the analysis, the decision, the ticket review, the screens or the request, nothing of it is
/// written or audited, and a server started again accepts the same result as if nothing had happened.
#[tokio::test(flavor = "multi_thread")]
async fn an_interrupted_acceptance_writes_nothing_and_is_made_again() {
    let accepted = |case: &Case| case.failure.is_none() && is_canonical(case);
    let differences = replay(&RECORDING, accepted, |all| all, accept_after_an_interruption).await;
    assert!(differences.is_empty(), "{} differences\n{}", differences.len(), differences.join("\n"));
}

async fn accept_after_an_interruption(case: &Case, world: &World) -> Result<Answer> {
    let lost = err!("the connection to the store was lost");
    let before = {
        let lost = lost.clone();
        move |kind| {
            let written = if kind == Kind::Runs { Err(lost.clone()) } else { Ok(()) };
            std::future::ready(written).boxed()
        }
    };
    let losing = Arc::new(Watched { store: world.store.clone(), before });
    let interrupted = make(&world.ctx, &results_over(losing, case), case).await;
    assert!(interrupted.is_err_and(|error| error.same(&lost)), "{}", case.test);
    let written =
        world.records(&RECORDING.kinds).await.differences(&RECORDING.records(case.before), &RECORDING.kinds);
    assert!(written.is_empty(), "{}: {}", case.test, written.join("\n"));
    assert_eq!(world.audits().await, Vec::<String>::new(), "{}", case.test);

    accept(case, world).await
}

/// What the replay checks of a refusal, that it leaves every record as it was, rests on this.
#[test]
fn a_recorded_refusal_changed_nothing() {
    let mut refused = RECORDING.cases.iter().filter(|case| case.failure.is_some()).peekable();
    assert!(refused.peek().is_some());
    for case in refused {
        assert_eq!(RECORDING.records(case.before), RECORDING.records(case.after), "{}", case.test);
        assert!(case.audits.as_ref().is_some_and(Vec::is_empty), "{}", case.test);
    }
}
