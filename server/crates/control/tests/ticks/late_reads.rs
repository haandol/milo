//! A polling interval that a change of MILO.md sets, once a read beside the ticks applies it.

use std::sync::{Arc, Mutex, PoisonError};

use async_trait::async_trait;
use base::Result;
use control::{HANDOFF_MS, SCHEDULE_MS, Status};
use control_loop::LoopDefinitions;
use control_testkit::{
    Dispatch, Happening, PortCall, Schedule, TestClock, World, number_at, on_paused_clock, recorded, text_at,
};
use ctx::Ctx;
use futures::FutureExt;
use jsjson::{Object, Value};
use store::{Kind, Store};

use crate::longest_gap;

/// The changes that the recorded tests wrote. That from 30 to 10 seconds is none any more: both are below the shortest.
const CHANGES: [(i64, i64); 2] = [(600_000, 10_000), (10_000, 600_000)];

/// The interval that a written one is read as.
fn applied(written: i64) -> i64 {
    written.clamp(60_000, 600_000)
}

/// The reads of the factory definitions, which note when one first applied the interval to the project.
struct NotedDefinitions {
    definitions: Arc<dyn LoopDefinitions>,
    interval: i64,
    store: Arc<Store>,
    clock: Arc<TestClock>,
    applied_at: Arc<Mutex<Option<i64>>>,
}

#[async_trait]
impl LoopDefinitions for NotedDefinitions {
    async fn observe_all(&self, ctx: &Ctx, until: Option<i64>) -> Result<()> {
        let observed = self.definitions.observe_all(ctx, until).await;
        let definitions = self.store.list(ctx, Kind::FactoryDefinitions, None).await?;
        let applies =
            definitions.iter().map(|definition| definition.object().expect("a definition")).any(|record| {
                text_at(&record, "goal") == "product"
                    && number_at(&record, "operations.pollIntervalMs") == self.interval
            });
        if applies {
            self.applied_at.lock().unwrap_or_else(PoisonError::into_inner).get_or_insert(self.clock.now());
        }
        observed
    }
}

/// A project whose connection is polled, and a change of its MILO.md that sets the interval alone, merged 150 seconds after
/// the first scheduled pass.
struct IntervalChange {
    dispatch: Arc<Dispatch>,
    start: i64,
    before: i64,
    after: i64,
    /// The commit that changes it.
    commit: String,
    applied_at: Arc<Mutex<Option<i64>>>,
    profiles: usize,
}

impl IntervalChange {
    async fn new(test: &str, written_before: i64, written: i64) -> Option<Arc<IntervalChange>> {
        let case = recorded().case(&format!("a polling interval a MILO.md change sets > {test}"));
        let mut world = World::at(case.call("dispatchPass", 0), |all| all).await?;
        let (after, applied_at) = (applied(written), Arc::default());
        note_applied(&mut world, after, &applied_at);
        let dispatch = Dispatch::over(world, case);
        let is_product = |definition: &Object| text_at(definition, "goal") == "product";
        let observed = dispatch.one(Kind::FactoryDefinitions, is_product).await;
        assert_eq!(number_at(&observed, "operations.pollIntervalMs"), written_before);
        // Some of the recorded tests probed the merged commit last.
        dispatch.provider.move_branch(&text_at(&observed, "commit"));
        let profiles = dispatch.list(Kind::Profiles).await.len();
        Some(Arc::new(IntervalChange {
            start: dispatch.clock.now() + 1_000,
            commit: commit_that_sets(&dispatch, written),
            before: applied(written_before),
            after,
            applied_at,
            profiles,
            dispatch,
        }))
    }

    fn merged_at(&self) -> i64 {
        self.start + 150_000
    }

    fn merge(self: &Arc<Self>) -> Happening {
        let change = self.clone();
        Happening::new(self.merged_at(), async move { change.dispatch.provider.move_branch(&change.commit) })
    }

    /// Runs passes a minute apart until two polls came after the change applied.
    async fn passes(self: &Arc<Self>, happenings: Vec<Happening>) {
        let passes = if self.before.max(self.after) == 600_000 { 26 } else { 7 };
        let change = self.clone();
        let is_settled = move || {
            let has_applied = change.applied().is_some();
            let is_settled = has_applied && change.polls_after_it().len() >= 2;
            std::future::ready(is_settled).boxed()
        };
        let schedule = Schedule {
            start: self.start,
            passes,
            latency_ms: 200,
            happenings,
            is_settled: Some(Box::new(is_settled)),
            ..Schedule::default()
        };
        self.dispatch.schedule(schedule).await.assert_in_time();
        let applied_after = self.applied_at() - self.merged_at();
        assert!(applied_after > 0, "applied {applied_after} ms after the merge");
        // A change of the polling interval alone makes no candidate of a profile.
        assert_eq!(self.dispatch.list(Kind::Profiles).await.len(), self.profiles);
    }

    fn applied(&self) -> Option<i64> {
        *self.applied_at.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn applied_at(&self) -> i64 {
        self.applied().expect("a read that applied the interval")
    }

    fn polls_after_it(&self) -> Vec<i64> {
        let applied_at = self.applied_at();
        self.dispatch.tracker.polls().into_iter().filter(|at| *at > applied_at).collect()
    }
}

/// Lets the definition reads of the process note when one first applied the interval.
fn note_applied(world: &mut World, interval: i64, applied_at: &Arc<Mutex<Option<i64>>>) {
    let (store, clock, applied_at) = (world.store.clone(), world.clock.clone(), applied_at.clone());
    world.rewire(|services| {
        let definitions = services.factory_definitions.clone();
        services.factory_definitions =
            Arc::new(NotedDefinitions { definitions, interval, store, clock, applied_at });
    });
}

/// The commit whose MILO.md sets the interval. The recording has no snapshot of it that another process read, and another
/// recorded test's is then answered in its place.
fn commit_that_sets(dispatch: &Dispatch, interval: i64) -> String {
    let content = format!("---\npolling:\n  interval_ms: {interval}\n---\n");
    let sets_it = |snapshot: &Object| {
        let mut files = snapshot.array("files").unwrap_or_default().iter().filter_map(Value::as_object);
        files.any(|file| file.text("path") == "MILO.md" && file.text("content") == content)
    };
    let known = dispatch.provider.snapshots();
    if let Some(snapshot) = known.values().find(|snapshot| sets_it(snapshot)) {
        return snapshot.text("sha");
    }
    let asked = recorded().cases.iter().flat_map(|case| case.asked("source", "snapshot"));
    let mut snapshots = asked.filter_map(PortCall::answered).filter_map(Value::as_object);
    let is_new = |snapshot: &&Object| !known.contains_key(&snapshot.text("sha")) && sets_it(snapshot);
    let snapshot = snapshots.find(is_new).expect("a recorded commit that sets the interval");
    dispatch.provider.add_snapshot(snapshot.clone());
    snapshot.text("sha")
}

#[test]
fn the_polls_after_the_tick_that_applied_it_keep_the_new_interval() {
    on_paused_clock(async || {
        for (written_before, written) in CHANGES {
            let test =
                format!("times the polls after the tick that applied it: from {written_before} ms to {written} ms");
            let Some(change) = IntervalChange::new(&test, written_before, written).await else { return };
            change.passes(vec![change.merge()]).await;
            let polls = change.polls_after_it();
            let next_after = polls[0] - change.applied_at();
            if change.after < change.before {
                assert!(next_after <= change.after + HANDOFF_MS, "polled {next_after} ms after it applied");
                assert!(longest_gap(&polls) <= change.after, "{polls:?}");
            } else {
                assert!(next_after >= change.after - 1_000, "polled {next_after} ms after it applied");
            }
        }
    });
}

/// Fails unless the first poll after the change applied came when it was scheduled, by the interval before, and the one
/// after it by the new interval, to a second (Symphony SPEC 5.3.2, 16.2).
#[track_caller]
fn assert_keeps_the_scheduled_poll(change: &IntervalChange) {
    let applied_at = change.applied_at();
    let polls = change.dispatch.tracker.polls();
    let last = polls.iter().filter(|at| **at <= applied_at).max().copied().unwrap_or_default();
    let [first, second, ..] = *change.polls_after_it() else { panic!("{polls:?}, applied at {applied_at}") };
    let off = [first - (last + change.before), second - (first + change.after)];
    assert!(off.iter().all(|ms| ms.abs() <= 1_000), "off by {off:?} ms: {polls:?}");
}

/// Lets the provider answer the snapshot of the commit two seconds after it was asked for.
fn answer_late(change: &IntervalChange) {
    let (clock, commit) = (change.dispatch.clock.clone(), change.commit.clone());
    change.dispatch.provider.reading.wait(move |sha| {
        let (clock, is_late) = (clock.clone(), sha == commit);
        async move {
            clock.pass(if is_late { 2_000 } else { 0 }).await;
            Ok(())
        }
    });
}

#[test]
fn a_read_that_lands_after_its_tick_leaves_the_poll_already_scheduled_and_times_the_ones_after_it() {
    on_paused_clock(async || {
        for (written_before, written) in CHANGES {
            let test = format!(
                "keeps the poll already scheduled and times the ones after it by the interval from {written_before} ms to \
                 {written} ms that a read that lands two seconds after its tick applies"
            );
            let Some(change) = IntervalChange::new(&test, written_before, written).await else { return };
            answer_late(&change);
            change.passes(vec![change.merge()]).await;
            assert_keeps_the_scheduled_poll(&change);
        }
    });
}

#[test]
fn a_read_of_another_process_leaves_the_poll_already_scheduled_and_times_the_ones_after_it() {
    on_paused_clock(async || {
        for (written_before, written) in CHANGES {
            let test = format!(
                "keeps the poll already scheduled and times the ones after it by the interval from {written_before} ms to \
                 {written} ms that a pass a change announcement starts applies"
            );
            let Some(change) = IntervalChange::new(&test, written_before, written).await else { return };
            answer_late(&change);
            // The announcement of the merge starts a pass of the conductor step a second later, which reads the definition
            // first and waits for it.
            let reads_first = {
                let change = change.clone();
                Happening::new(change.merged_at() + 1_000, async move {
                    let mut other = change.dispatch.another();
                    note_applied(&mut other, change.after, &change.applied_at);
                    let passed = Box::pin(other.notified_pass()).await;
                    assert_eq!(passed.expect("a pass that ends"), Status::Dispatched);
                    let applied_after = change.applied_at() - change.merged_at();
                    assert!(
                        (3_000..SCHEDULE_MS).contains(&applied_after),
                        "applied {applied_after} ms after the merge"
                    );
                })
            };
            change.passes(vec![change.merge(), reads_first]).await;
            assert_keeps_the_scheduled_poll(&change);
        }
    });
}
