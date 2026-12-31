//! The parts of a pass, their order, their overlap and their failures, on a store without work.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use async_trait::async_trait;
use base::{Error, Result};
use control_loop::{Loop, PassOptions, RemoteOptions};
use cruntime::{RuntimeCheckResult, RuntimeDiscard, RuntimeReviewResult};
use ctx::Ctx;
use domain::Code;
use jsjson::{Object, Raw, Value};
use platform::{Context, Dependencies, OperationsLogEntry, StateStore};
use ports::{CollectedRounds, Lifecycle, Recovery, Runner, ToolReadiness, WorkResult, WorkspaceOwner};
use replaytest::Time;
use store::{Boxed, Kind, Transactions};
use storetest::Table;
use tokio::sync::{Semaphore, watch};

use crate::features::{Answers, services_of};
use crate::support::Broken;

const NOW: i64 = 1_800_000_000_000;

/// What a whole pass calls before the work beside it, which runs side by side.
const IN_ORDER: [&str; 3] = ["ticketReconciliation.reconcileAll", "patternPeriods.due", "benchmarks.advance"];
const BESIDE: [&str; 3] = ["factoryDefinitions.observeAll", "telemetry.snapshot", "tickets.reconcileAll"];

fn whole_pass() -> Vec<String> {
    IN_ORDER.iter().chain(&BESIDE).map(ToString::to_string).collect()
}

/// The features, each call of which does nothing. They note the calls in order, and the entries of the operational log.
#[derive(Default)]
struct Idle {
    state: Mutex<State>,
    /// How many calls were made.
    made: watch::Sender<usize>,
}

#[derive(Default)]
struct State {
    calls: Vec<String>,
    logged: Vec<String>,
    outcomes: HashMap<String, Outcome>,
}

/// What a call named by a test does instead.
#[derive(Clone)]
enum Outcome {
    Fails(Error),
    Panics,
    /// Waits for a permit.
    Waits(Arc<Semaphore>),
}

impl Idle {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn calls(&self) -> Vec<String> {
        self.state().calls.clone()
    }

    /// The calls with the last `count` of them, which ran side by side, in the order of their names.
    fn calls_with_last(&self, count: usize) -> Vec<String> {
        let mut calls = self.calls();
        let together = calls.len().saturating_sub(count);
        calls[together..].sort_unstable();
        calls
    }

    /// The operational log's entries as `event code`, sorted, since the work beside the loop runs side by side.
    fn logged(&self) -> Vec<String> {
        let mut logged = self.state().logged.clone();
        logged.sort_unstable();
        logged
    }

    fn fail(&self, call: &str, error: impl Into<Error>) {
        self.state().outcomes.insert(call.to_owned(), Outcome::Fails(error.into()));
    }

    fn panic(&self, call: &str) {
        self.state().outcomes.insert(call.to_owned(), Outcome::Panics);
    }

    /// Makes the call wait; each permit added to the answer lets one go on.
    fn hold(&self, call: &str) -> Arc<Semaphore> {
        let held = Arc::new(Semaphore::new(0));
        self.state().outcomes.insert(call.to_owned(), Outcome::Waits(held.clone()));
        held
    }

    /// Waits until `count` calls were made.
    async fn reaches(&self, count: usize) {
        let mut made = self.made.subscribe();
        made.wait_for(|made| *made >= count).await.expect("the features");
    }
}

#[async_trait]
impl Answers for Idle {
    async fn answer(&self, ctx: &Ctx, call: &str, _: Vec<Value>) -> Result<Value> {
        let outcome = {
            let mut state = self.state();
            state.calls.push(call.to_owned());
            state.outcomes.get(call).cloned()
        };
        self.made.send_modify(|made| *made += 1);
        match outcome {
            None => Ok(Value::Null),
            Some(Outcome::Fails(error)) => Err(error),
            Some(Outcome::Panics) => panic!("the observation failed"),
            Some(Outcome::Waits(held)) => {
                ctx.run(held.acquire()).await?.expect("an open semaphore").forget();
                Ok(Value::Null)
            }
        }
    }
}

/// A loop over the store with idle features and a clock the test sets.
fn loop_over(
    store: Arc<dyn StateStore>,
    idle: &Arc<Idle>,
    time: &Time,
    runner: Option<Arc<dyn Runner>>,
) -> Arc<Loop> {
    let (clock, notes) = (time.clone(), idle.clone());
    let log = move |OperationsLogEntry { event, code, .. }: OperationsLogEntry| {
        notes.state().logged.push(format!("{event} {}", code.unwrap_or_default()));
    };
    let context = Context::new(Dependencies {
        runner,
        clock: Arc::new(move || clock.now()),
        operations_log: Some(Arc::new(log)),
        ..Dependencies::new(store)
    });
    let context = Arc::new(context.expect("a context"));
    let services = services_of(idle, &context);
    Arc::new(Loop::new(context, services))
}

/// An idle loop at [`NOW`] over a table of the test's own; None skips the test.
async fn idle_loop() -> Option<(Table, Arc<Idle>, Arc<Loop>)> {
    let table = Table::create().await?;
    let idle = Arc::new(Idle::default());
    let control = loop_over(apitest::store(&table), &idle, &Time::new(NOW), None);
    Some((table, idle, control))
}

/// Makes a whole pass and waits for the work beside it. It is the tick of no project, so its reconciliation keeps no
/// interval.
async fn pass(control: &Arc<Loop>) -> Result<()> {
    let ended = control.pass(&Ctx::background(), Some(&HashSet::new()), PassOptions::default()).await;
    control.settled().await;
    ended
}

/// The tickets of running work are reconciled first, then the due pattern reviews start, the pull requests and remote
/// receipts are reconciled with the benchmarks, and last the work beside the loop starts.
#[tokio::test]
async fn a_pass_runs_its_parts_in_order() {
    let Some((_table, idle, control)) = idle_loop().await else { return };
    pass(&control).await.expect("a pass");
    assert_eq!(idle.calls_with_last(BESIDE.len()), whole_pass());
    assert_eq!(idle.logged(), Vec::<String>::new());
}

#[tokio::test]
async fn a_pass_leaves_out_the_parts_a_caller_does_itself() {
    let Some((_table, idle, control)) = idle_loop().await else { return };
    let options = PassOptions { skip_tickets: true, skip_polls: true, skip_remote: true, skip_beside: true };
    control.pass(&Ctx::background(), Some(&HashSet::new()), options).await.expect("a pass");
    control.settled().await;
    assert_eq!(idle.calls(), ["patternPeriods.due"]);
}

/// Every part runs, the pass succeeds, and the next pass tries every one of them again. Each failure, which no record
/// keeps, is logged at each pass with its public code only.
#[tokio::test]
async fn a_failing_duty_stops_no_other_and_is_tried_again() {
    let Some((_table, idle, control)) = idle_loop().await else { return };
    for call in whole_pass() {
        idle.fail(&call, Code::ProviderUnavailable);
    }
    pass(&control).await.expect("a pass");
    assert_eq!(idle.calls_with_last(BESIDE.len()), whole_pass());
    pass(&control).await.expect("the next pass");
    assert_eq!(idle.calls_with_last(BESIDE.len())[IN_ORDER.len() + BESIDE.len()..], whole_pass());
    let parts = [
        "benchmarks",
        "factory_definitions",
        "pattern_reviews",
        "telemetry_snapshot",
        "ticket_reconciliation",
        "ticket_write_back",
    ];
    let logged = parts.map(|part| format!("control.{part}_failed provider_unavailable"));
    assert_eq!(idle.logged(), logged.into_iter().flat_map(|line| [line.clone(), line]).collect::<Vec<_>>());
}

/// The store with every list of one kind failing, or only the first.
struct Failing {
    store: Arc<dyn StateStore>,
    kind: Kind,
    fails: AtomicBool,
    is_once: bool,
}

impl Failing {
    fn lists_of(kind: Kind, table: &Table) -> Failing {
        Failing { store: apitest::store(table), kind, fails: AtomicBool::new(true), is_once: false }
    }
}

#[async_trait]
impl StateStore for Failing {
    fn inner(&self) -> &dyn StateStore {
        &*self.store
    }

    async fn list(&self, ctx: &Ctx, kind: Kind, project: Option<&str>) -> Result<Vec<Raw>> {
        if kind == self.kind && self.fails.fetch_and(!self.is_once, SeqCst) {
            Err(Broken)?;
        }
        self.store.list(ctx, kind, project).await
    }
}

impl Transactions for Failing {
    fn atomic_dyn<'a>(
        &'a self,
        ctx: &'a Ctx,
        operation: &'a (dyn Fn(Ctx) -> Boxed<'a, Result<()>> + Send + Sync),
    ) -> Boxed<'a, Result<()>> {
        self.store.atomic_dyn(ctx, operation)
    }
}

/// It fails with that failure and starts neither the reconciliation of pull requests nor the work beside the loop. The
/// next pass runs in full again.
#[tokio::test]
async fn a_pass_that_cannot_read_its_work_fails_and_the_next_runs() {
    let Some(table) = Table::create().await else { return };
    let store = Arc::new(Failing::lists_of(Kind::Requests, &table));
    let idle = Arc::new(Idle::default());
    let control = loop_over(store.clone(), &idle, &Time::new(NOW), None);
    let failure = pass(&control).await.expect_err("the unread work");
    assert!(failure.has::<Broken>(), "{failure}");
    assert_eq!(idle.calls(), IN_ORDER[..2]);

    store.fails.store(false, SeqCst);
    pass(&control).await.expect("the next pass");
    assert_eq!(idle.calls_with_last(BESIDE.len())[2..], whole_pass());
}

/// Once the first ends, a pass runs again.
#[tokio::test]
async fn a_pass_while_one_runs_does_nothing() {
    let Some((_table, idle, control)) = idle_loop().await else { return };
    let (ctx, held) = (Ctx::background(), idle.hold(IN_ORDER[0]));
    let options = PassOptions { skip_beside: true, ..PassOptions::default() };
    let meanwhile = async {
        idle.reaches(1).await;
        pass(&control).await.expect("an overlapping pass");
        held.add_permits(2);
    };
    let (first, ()) = tokio::join!(control.pass(&ctx, None, options), meanwhile);
    first.expect("the first pass");
    assert_eq!(idle.calls(), IN_ORDER);
    // Its reconciliation waits for its time.
    control.pass(&ctx, None, options).await.expect("the next pass");
    assert_eq!(idle.calls()[IN_ORDER.len()..], IN_ORDER[..2]);
}

/// The first one waits in its benchmarks; once it ended, one runs again.
#[tokio::test]
async fn a_reconciliation_while_one_runs_does_nothing() {
    let Some((_table, idle, control)) = idle_loop().await else { return };
    let (ctx, held) = (Ctx::background(), idle.hold("benchmarks.advance"));
    let due = Some(&HashSet::from(["p".to_owned()]));
    let meanwhile = async {
        idle.reaches(1).await;
        control.remote(&ctx, due, RemoteOptions::default()).await.expect("an overlapping reconciliation");
        held.add_permits(2);
    };
    let (first, ()) = tokio::join!(control.remote(&ctx, due, RemoteOptions::default()), meanwhile);
    first.expect("the first reconciliation");
    assert_eq!(idle.calls(), ["benchmarks.advance"]);
    control.remote(&ctx, due, RemoteOptions::default()).await.expect("the next reconciliation");
    assert_eq!(idle.calls(), ["benchmarks.advance"; 2]);
}

/// The time counts from the last such reconciliation, also for a first one at a clock under ten seconds. One of due
/// projects runs at every call and leaves that time as it was, and one of the duties alone advances no benchmark.
#[tokio::test]
async fn a_reconciliation_without_due_projects_runs_at_most_every_ten_seconds() {
    let Some(table) = Table::create().await else { return };
    let (idle, time) = (Arc::new(Idle::default()), Time::new(0));
    let control = loop_over(apitest::store(&table), &idle, &time, None);
    let (some, none) = (HashSet::from(["p".to_owned()]), HashSet::new());
    let whole = RemoteOptions::default();
    let duties = RemoteOptions { cleanup: true, ..whole };
    for (at, due, options, reconciliations) in [
        (5_000, None, whole, 0),
        (10_000, None, whole, 1),
        (15_000, Some(&some), whole, 2),
        (19_999, None, whole, 2),
        (20_000, Some(&none), duties, 2),
        (20_000, None, whole, 3),
    ] {
        time.set(at);
        control.remote(&Ctx::background(), due, options).await.expect("a reconciliation");
        assert_eq!(idle.calls(), vec!["benchmarks.advance"; reconciliations], "at {at}");
    }
}

/// It starts at once, goes on when the caller's context ends, is waited for, and starts again once it ended.
#[tokio::test]
async fn the_work_beside_the_loop_runs_once_at_a_time_and_settles() {
    let Some((_table, idle, control)) = idle_loop().await else { return };
    let held = [BESIDE[0], BESIDE[2]].map(|call| idle.hold(call));
    let until = Some(NOW + 60_000);
    let (ctx, caller) = Ctx::background().with_cancel();
    control.beside(&ctx, until);
    caller.cancel();
    idle.reaches(2).await;
    control.beside(&Ctx::background(), until);
    assert!(!control.is_quiet());
    assert!(futures::poll!(Box::pin(control.settled())).is_pending(), "it settled while work ran");
    held.iter().for_each(|held| held.add_permits(2));
    control.settled().await;
    assert!(control.is_quiet());
    assert_eq!(idle.calls_with_last(2), [BESIDE[0], BESIDE[2]]);
    assert_eq!(idle.logged(), Vec::<String>::new(), "the ended context stopped the work");

    control.beside(&Ctx::background(), until);
    control.settled().await;
    assert_eq!(idle.calls().len(), 4);
}

/// The other part and the next start go on. Each failure is logged by its part's name with a code of the closed set:
/// neither the text of a failure nor the value of a panic is.
#[tokio::test]
async fn failures_of_the_work_beside_the_loop_change_nothing_else() {
    let Some((_table, idle, control)) = idle_loop().await else { return };
    idle.panic(BESIDE[0]);
    idle.fail(BESIDE[2], Broken);
    for _ in 0..2 {
        control.beside(&Ctx::background(), Some(0));
        control.settled().await;
    }
    assert_eq!(idle.calls().iter().filter(|call| *call == BESIDE[2]).count(), 2);
    let [observing, writing] =
        ["control.factory_definitions_failed control_panic", "control.ticket_write_back_failed internal_error"];
    assert_eq!(idle.logged(), [observing, observing, writing, writing]);
}

/// A runner that removes cached workspaces; there is none to remove.
struct Discarding;

#[async_trait]
impl Runner for Discarding {
    async fn readiness(&self, _: &Ctx) -> Result<ToolReadiness> {
        unreachable!("the loop only removes workspaces")
    }

    async fn perform(&self, _: &Ctx, _: Object, _: &Lifecycle) -> Result<WorkResult> {
        unreachable!("the loop only removes workspaces")
    }

    async fn assess(&self, _: &Ctx, _: Object, _: &Lifecycle) -> Result<RuntimeReviewResult> {
        unreachable!("the loop only removes workspaces")
    }

    async fn check(&self, _: &Ctx, _: Object, _: &Lifecycle) -> Result<RuntimeCheckResult> {
        unreachable!("the loop only removes workspaces")
    }

    async fn recover(&self, _: &Ctx, _: &HashSet<String>, _: CollectedRounds) -> Result<Recovery> {
        unreachable!("the loop only removes workspaces")
    }

    async fn discard_workspace(&self, _: &Ctx, _: &WorkspaceOwner, _: Option<Object>) -> Result<RuntimeDiscard> {
        Ok(RuntimeDiscard { discarded: true, ..RuntimeDiscard::default() })
    }
}

/// Ended requests give their cached workspace back at each pass, after the due pattern reviews.
#[tokio::test]
async fn a_failing_workspace_removal_stops_nothing_else() {
    let Some(table) = Table::create().await else { return };
    // The removal is the first to list the projects.
    let store = Arc::new(Failing { is_once: true, ..Failing::lists_of(Kind::Projects, &table) });
    let idle = Arc::new(Idle::default());
    let control = loop_over(store.clone(), &idle, &Time::new(NOW), Some(Arc::new(Discarding)));
    pass(&control).await.expect("a pass");
    assert!(!store.fails.load(SeqCst), "the pass removed no workspace");
    assert_eq!(idle.logged(), ["control.workspace_discard_failed internal_error"]);
    assert_eq!(idle.calls_with_last(BESIDE.len()), whole_pass());
}
