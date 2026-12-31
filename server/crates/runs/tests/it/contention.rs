//! Writes lost to other writers, which move the fence between a transaction's snapshot and its write. That says nothing of
//! the work: the round's result, its outcome and the publication are recorded by a later step instead.

use std::collections::HashSet;
use std::sync::{Arc, Mutex, PoisonError};

use async_trait::async_trait;
use base::Result;
use cstore::RunStatus;
use ctx::Ctx;
use domain::contended;
use jsjson::{Object, Value};
use ports::{CONDUCTOR_TAKEOVER_MS, ConductorPort, StepOutcome};
use replaytest::{World, on_threads};
use runs::ExecutionStep;
use store::guard;

use crate::work::{Work, limited_to};

/// How often the store tries one transaction.
const ATTEMPTS: u32 = 5;

/// Loses `lose` transactions of a store in a row, from the one numbered `first` on: it moves the fence after their snapshot
/// in every attempt, as other processes' commits do. The store runs its transactions one after another, so it sees one at a
/// time.
struct Contender {
    first: usize,
    lose: usize,
    seen: Mutex<Seen>,
}

#[derive(Default)]
struct Seen {
    transactions: usize,
    lost: usize,
    /// How often the transaction it loses now was tried.
    attempts: u32,
    /// Whether an attempt was let through, which checks once more before it commits.
    is_through: bool,
}

impl Contender {
    fn on(world: &World, first: usize, lose: usize) -> Arc<Contender> {
        let contender = Arc::new(Contender { first, lose, seen: Mutex::default() });
        let (table, losing) = (world.table.clone(), contender.clone());
        world.store.set_lease_guard(Some(guard(move |_| {
            let (table, is_lost) = (table.clone(), losing.loses());
            async move {
                if is_lost {
                    table.advance().await;
                }
                Ok(())
            }
        })));
        contender
    }

    /// Whether the attempt that checks now is one to lose.
    fn loses(&self) -> bool {
        let mut seen = self.seen.lock().unwrap_or_else(PoisonError::into_inner);
        if seen.is_through {
            seen.is_through = false;
            return false;
        }
        if !(self.first..self.first + self.lose).contains(&seen.transactions) {
            seen.is_through = true;
            seen.transactions += 1;
            return false;
        }
        seen.attempts += 1;
        if seen.attempts == ATTEMPTS {
            seen.attempts = 0;
            seen.transactions += 1;
            seen.lost += 1;
        }
        true
    }

    /// How many transactions it saw, and how many of them it lost.
    fn counts(&self) -> (usize, usize) {
        let seen = self.seen.lock().unwrap_or_else(PoisonError::into_inner);
        (seen.transactions, seen.lost)
    }
}

/// Makes the conductor's steps as its state machine does, one that lost its writes again, until the conductor ends.
async fn conducted(work: &Work, conductor: &str) {
    for _ in 0..40 {
        match work.runs.advance(&work.world.ctx, &work.run_id, conductor, 20_000).await {
            Ok(StepOutcome::End) => return,
            Ok(_) => {}
            Err(error) => assert!(contended(&error), "a step failed: {error}"),
        }
        let run = work.run().await;
        let is_ended = matches!(run.status, RunStatus::Failed | RunStatus::AwaitingExternal);
        assert!(!is_ended, "contention ended the work: {:?} in {}", run.status, run.stage);
    }
    panic!("the conductor never ends");
}

/// What came of a conducted change: its status, its rounds and those on record, and how many executions and publications it
/// took.
async fn outcome(work: &Work) -> (RunStatus, f64, usize, usize, usize) {
    let run = work.run().await;
    (run.status, run.rounds, run.attempts.len(), work.runner.started(), work.publisher.published())
}

#[tokio::test(flavor = "multi_thread")]
async fn no_contended_write_of_a_step_ends_the_round_or_starts_it_again() {
    let Some(quiet) = Work::change(|_| ()).await else { return };
    let counting = Contender::on(&quiet.world, 0, 0);
    conducted(&quiet, "conductor").await;
    quiet.world.store.set_lease_guard(None);
    let expected = outcome(&quiet).await;
    assert_eq!((expected.0, expected.3, expected.4), (RunStatus::Completed, 3, 1));

    let (writes, _) = counting.counts();
    let cases = [1, 8].into_iter().flat_map(|lose| (0..writes).map(move |first| (first, lose))).collect();
    let differences = on_threads(cases, async |table, (first, lose)| {
        let work = Work::change_on(table, |_| ()).await;
        let contender = Contender::on(&work.world, first, lose);
        conducted(&work, "conductor").await;
        work.world.store.set_lease_guard(None);
        let (_, lost) = contender.counts();
        let outcome = outcome(&work).await;
        let is_same = lost > 0 && outcome == expected;
        let difference = || format!("{lose} writes from write {first}: {lost} lost, {outcome:?}");
        (!is_same).then(difference).into_iter().collect()
    });
    let differences = differences.await;
    assert!(differences.is_empty(), "{differences:#?}");
}

/// Starts every conductor and lists none as running.
#[derive(Default)]
pub struct StartedConductors(Mutex<Vec<String>>);

impl StartedConductors {
    pub fn started(&self) -> Vec<String> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

#[async_trait]
impl ConductorPort for StartedConductors {
    async fn start(&self, _: &Ctx, _: &str, conductor: &str) -> Result<()> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).push(conductor.to_owned());
        Ok(())
    }

    async fn live(&self, _: &Ctx) -> Result<Option<HashSet<String>>> {
        Ok(Some(HashSet::new()))
    }

    fn first_step_ms(&self) -> i64 {
        0
    }
}

/// The conductor ended before the publication could be written: a new one publishes the change, and nothing of the work runs
/// again.
#[tokio::test(flavor = "multi_thread")]
async fn a_completed_change_whose_publication_was_contended_is_published_by_its_next_conductor() {
    let Some(work) = Work::change(|_| ()).await else { return };
    work.publisher.set_contended(true);
    assert_eq!(work.advance("conductor", 20_000).await, StepOutcome::Continue);
    let run = work.run().await;
    assert_eq!((run.status, run.result_id), (RunStatus::Completed, None));

    work.publisher.set_contended(false);
    let taken_over = work.world.context.now() - CONDUCTOR_TAKEOVER_MS - 1;
    work.edit(|run| {
        let conductor = run.object("conductor").expect("the conductor").clone();
        run.set("conductor", conductor.with("ended", true).with("since", taken_over));
    })
    .await;
    let conductors = StartedConductors::default();
    work.runs.dispatch(&work.world.ctx, &conductors, None).await.unwrap();
    let next = work.run().await.conductor.get().expect("the change's conductor").id.clone();
    assert_ne!(next, "conductor");
    assert!(conductors.started().contains(&next));
    conducted(&work, &next).await;
    assert_eq!(work.run().await.status, RunStatus::Completed);
    assert_eq!((work.runner.started(), work.publisher.published()), (3, 1));
}

/// The next step cannot tell whether the changes of failed work may be published, so the work waits visibly.
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_change_whose_draft_stays_contended_waits_for_its_publication() {
    // The plan uses 2 tokens, so the build is the last work.
    let Some(work) = Work::change(limited_to(&[("tokens", 3.0)])).await else { return };
    work.publisher.set_contended(true);
    let run = work.conducted_to_its_end("conductor").await;
    assert_eq!((run.status, &*run.stage), (RunStatus::AwaitingExternal, "publication_waiting"));
    assert_eq!(run.reason.as_deref(), Some("not_ready"));
}

/// A resident controller has no later step, and keeps admitting other work.
#[tokio::test(flavor = "multi_thread")]
async fn a_resident_controller_goes_on_with_contended_work() {
    let unconducted = |run: &mut Object| {
        run.set("conductor", Value::Null);
    };
    let Some(work) = Work::change(unconducted).await else { return };
    let contender = Contender::on(&work.world, 3, 4);
    work.runs.spawn(&work.run_id, ExecutionStep::default());
    work.runs.idle(&work.world.ctx).await.expect("the controller still admits work");
    assert_eq!(contender.counts().1, 4);
    assert_eq!(work.run().await.status, RunStatus::Completed);
    assert_eq!((work.runner.started(), work.publisher.published()), (3, 1));
}
