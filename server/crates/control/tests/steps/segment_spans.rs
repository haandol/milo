//! The spans and the counted ends of cancelled work whose end the dispatcher marked as unconfirmed: one span for each time
//! the work was executed, whoever ends it, and one count for each end.

use std::sync::{Arc, Mutex, PoisonError};

use async_trait::async_trait;
use base::Result;
use control::TERMINATION_GRACE_MS;
use control_testkit::{
    ConductedWork, Dispatch, Gate, RecordingTelemetry, World, assert_holds, number_at, on_paused_clock, recorded,
    text_at,
};
use ctx::Ctx;
use jsjson::{Object, Raw, Value};
use platform::{Dependencies, StateStore};
use ports::{Observation, StepOutcome};
use store::{Boxed, Kind, Transactions};
use telemetry::Span;
use tokio::task::JoinHandle;

/// How long a step may follow its work: longer than the work has to end once it is asked to stop.
const SLICE_MS: i64 = 120_000;

/// How far the clock of the process of the steps is behind the dispatcher's: work that the dispatcher marks as its grace
/// ends has that much of it left for its step.
const BEHIND_MS: i64 = 1_000;

/// The outcomes of the runs whose ends were counted, in order.
fn ends(telemetry: &RecordingTelemetry) -> Vec<String> {
    let outcome = |attributes: &telemetry::Attributes| attributes.get("milo.outcome").cloned().unwrap_or_default();
    telemetry.points("milo.runs.finished").iter().map(|end| outcome(&end.attributes)).collect()
}

/// The number of spans that were counted as sent.
fn counted_spans(telemetry: &RecordingTelemetry) -> f64 {
    telemetry.points("milo.spans.exported").iter().map(|point| point.value).sum()
}

/// Fails unless the span is that of a change's execution between the instants whose end nobody could confirm.
#[track_caller]
fn assert_unconfirmed(span: &Span, claimed_at: i64, marked_at: i64) {
    assert_eq!((span.start as i64, span.end as i64), (claimed_at, marked_at));
    assert!(span.failed, "{span:?}");
    let expected = [("milo.outcome", "unknown"), ("milo.run.kind", "change")];
    for (key, value) in expected {
        assert_eq!(span.attributes.get(key).map(String::as_str), Some(value), "{key} of {span:?}");
    }
}

#[test]
fn work_left_without_a_conductor_sends_one_span_and_its_end_counts_once_it_is_confirmed() {
    on_paused_clock(async || {
        for (running, is_listed) in [
            ("list its ended conductor until its deadline", true),
            ("cannot be read once its conductor ended", false),
        ] {
            let test = format!("sends one span for its execution segment when the running executions {running}");
            let case = recorded().case(&test);
            let telemetry = Arc::new(RecordingTelemetry::new());
            let recording = |all| Dependencies { telemetry: telemetry.clone(), ..all };
            let Some(world) = World::at(case.call("runs.advance", 0), recording).await else { return };
            let work = ConductedWork::over(world, case).await;
            let (clock, runs) = (&work.dispatch.clock, &work.dispatch.services.runs);
            let claimed_at = number_at(&work.record().await, "activeSince");
            let conductors = &*work.dispatch.conductors;
            let judge = async || runs.judge_stops(&work.dispatch.ctx, conductors, None).await.expect("a judgement");
            clock.pass(5_000).await;
            let stop = work.cancel().await;
            telemetry.clear();
            if !is_listed {
                conductors.refuse_lists();
            }
            // Within its grace the work is its conductor's, whether the executions list that one or cannot be read.
            for after in [1_000, 11_000, 21_000] {
                clock.until(stop + after).await;
                judge().await;
                assert!(work.is_running().await, "{after} ms after the stop, when the executions {running}");
            }
            let marked_at = stop + TERMINATION_GRACE_MS;
            clock.until(marked_at).await;
            conductors.end(&work.conductor);
            judge().await;
            assert_eq!(work.assert_marked().await, marked_at);
            work.assert_first_conductor_kept().await;
            assert!(ends(&telemetry).is_empty());
            let [span] = &*telemetry.spans("milo.run.change") else { panic!("one span of the work") };
            assert_unconfirmed(span, claimed_at, marked_at);

            // However often a later read finds that it ended, the end counts once and no other span is sent.
            work.dispatch.runner.observed.set(|_| Ok(Observation::Ended));
            clock.pass(60_000).await;
            for _ in 0..2 {
                runs.confirm_ends(&work.dispatch.ctx).await.unwrap();
            }
            assert_holds(&work.record().await, &[("status", "cancelled".into())]);
            judge().await;
            assert_eq!(ends(&telemetry), ["cancelled"]);
            assert_eq!(telemetry.spans("milo.run.change").len(), 1);
        }
    });
}

/// The store of the process of the steps, whose reads of runs wait while the test holds them.
struct HeldReads {
    store: Arc<dyn StateStore>,
    gate: Mutex<Option<Gate>>,
}

impl HeldReads {
    /// Lets no read of a run be answered until the test opens the gate.
    fn hold(&self) -> Gate {
        let gate = Gate::closed();
        *self.gate.lock().unwrap_or_else(PoisonError::into_inner) = Some(gate.clone());
        gate
    }
}

#[async_trait]
impl StateStore for HeldReads {
    fn inner(&self) -> &dyn StateStore {
        &*self.store
    }

    async fn get(&self, ctx: &Ctx, kind: Kind, id: &str) -> Result<Option<Raw>> {
        let gate = self.gate.lock().unwrap_or_else(PoisonError::into_inner).clone();
        if let Some(gate) = gate.filter(|_| kind == Kind::Runs) {
            gate.passed().await;
        }
        self.store.get(ctx, kind, id).await
    }
}

impl Transactions for HeldReads {
    fn atomic_dyn<'a>(
        &'a self,
        ctx: &'a Ctx,
        operation: &'a (dyn Fn(Ctx) -> Boxed<'a, Result<()>> + Send + Sync),
    ) -> Boxed<'a, Result<()>> {
        self.store.atomic_dyn(ctx, operation)
    }
}

/// Cancelled work that the dispatcher marked at the end of its grace while a step of its conductor still followed it.
struct MarkedWork {
    /// The process of the dispatcher, which follows no execution.
    dispatch: Arc<Dispatch>,
    /// The process of the steps.
    steps: World,
    telemetry: Arc<RecordingTelemetry>,
    run: String,
    conductor: String,
    claimed_at: i64,
    marked_at: i64,
    /// Holds the step's next look at its run.
    look: Gate,
    step: JoinHandle<Result<StepOutcome>>,
}

/// Starts the first step of the run's new conductor in the process, which comes as the run was claimed by its clock.
async fn start_step(steps: &World, run: &str, conductor: &str) -> JoinHandle<Result<StepOutcome>> {
    steps.clock.pass(BEHIND_MS).await;
    let (runs, ctx) = (steps.services.runs.clone(), steps.ctx.clone());
    let (run, conductor) = (run.to_owned(), conductor.to_owned());
    tokio::spawn(async move { runs.advance(&ctx, &run, &conductor, SLICE_MS).await })
}

impl MarkedWork {
    /// The work of the one recorded test whose name contains `test`; None skips the test. Its execution goes on until it is
    /// cancelled, or `outlives` that.
    async fn of(test: &str, outlives: bool) -> Option<MarkedWork> {
        let case = recorded().case(test);
        let telemetry = Arc::new(RecordingTelemetry::new());
        let recording = |all| Dependencies { telemetry: telemetry.clone(), ..all };
        let world = World::at(case.call("runs.advance", 0), recording).await?;
        let reads = Arc::new(HeldReads { store: world.store.clone(), gate: Mutex::default() });
        let clock = world.clock.read();
        let steps = world.another_with(|all| Dependencies {
            store: reads.clone(),
            clock: Arc::new(move || clock() - BEHIND_MS),
            ..all
        });
        world.runner.hold();
        if outlives {
            world.runner.ignore_cancellations();
        }
        let dispatch = Dispatch::over(world, case);
        let claimed = dispatch.one(Kind::Runs, |run| text_at(run, "kind") == "change").await;
        let (run, conductor) = (text_at(&claimed, "id"), text_at(&claimed, "conductor.id"));
        dispatch.conductors.keep(&run, &conductor);
        let step = start_step(&steps, &run, &conductor).await;
        dispatch.clock.pass(5_000).await;
        assert_eq!(dispatch.runner.builds().len(), 1);

        let look = reads.hold();
        let stop = dispatch.cancel(&run).await;
        telemetry.clear();
        dispatch.conductors.refuse_lists();
        let marked_at = stop + TERMINATION_GRACE_MS;
        dispatch.clock.until(marked_at).await;
        let judged = dispatch.services.runs.judge_stops(&dispatch.ctx, &*dispatch.conductors, None).await;
        judged.expect("a judgement");
        let claimed_at = number_at(&claimed, "activeSince");
        let work = MarkedWork { dispatch, steps, telemetry, run, conductor, claimed_at, marked_at, look, step };
        let unconfirmed = [
            ("status", "unknown".into()),
            ("stage", "termination_unknown".into()),
            ("conductor.id", (&*work.conductor).into()),
        ];
        assert_holds(&work.record().await, &unconfirmed);
        assert_eq!(work.telemetry.spans("milo.run.change").len(), 1);
        Some(work)
    }

    async fn record(&self) -> Object {
        self.dispatch.record(Kind::Runs, &self.run).await
    }

    /// Lets the step look at its run, and ends with it.
    async fn step_ends(&mut self) {
        self.look.open();
        let outcome = (&mut self.step).await.expect("the task of the step").expect("a step that ends");
        assert_eq!(outcome, StepOutcome::End);
    }
}

#[test]
fn work_the_dispatcher_marked_while_a_step_followed_it_has_one_span_however_the_step_ends_it() {
    on_paused_clock(async || {
        for (when, outlives, is_confirmed) in [
            ("the step then stops the execution and ends the work cancelled", false, false),
            ("the execution outlives the grace and the step marks its end unconfirmed itself", true, false),
            ("a read confirms the end before the step ends the work", false, true),
        ] {
            let test = format!(
                "sends one span for a segment the dispatcher marked while a step still followed it, when {when}"
            );
            let Some(mut work) = MarkedWork::of(&test, outlives).await else { return };
            if is_confirmed {
                work.dispatch.runner.observed.set(|_| Ok(Observation::Ended));
                work.dispatch.services.runs.confirm_ends(&work.dispatch.ctx).await.unwrap();
                assert_holds(&work.record().await, &[("status", "cancelled".into())]);
            }
            work.step_ends().await;
            let expected = if outlives {
                [("status", "unknown".into()), ("stage", "termination_unknown".into())]
            } else {
                [("status", "cancelled".into()), ("rounds", 1.into())]
            };
            assert_holds(&work.record().await, &expected);
            let [span] = &*work.telemetry.spans("milo.run.change") else { panic!("one span, when {when}") };
            assert_unconfirmed(span, work.claimed_at, work.marked_at);
            // An end that nobody confirmed is not counted. Each that is sends the run's root once.
            let ends = ends(&work.telemetry);
            assert_eq!(ends, if outlives { &[][..] } else { &["cancelled"] });
            assert_eq!(work.telemetry.spans("milo.run").len(), ends.len());
            assert_eq!(counted_spans(&work.telemetry), 1.0 + ends.len() as f64);
            assert!(!work.dispatch.source.operations().contains(&"publish"), "published, when {when}");
        }
    });
}

#[test]
fn marked_work_that_is_resumed_and_claimed_again_sends_a_span_of_its_next_execution() {
    on_paused_clock(async || {
        let test = "sends a span for the next segment of work the dispatcher marked, once it is resumed";
        let Some(mut work) = MarkedWork::of(test, false).await else { return };
        work.step_ends().await;
        let ended = work.record().await;
        let conductor: Value = (&*work.conductor).into();
        assert_holds(&ended, &[("status", "cancelled".into()), ("segmentSpanned", conductor.clone())]);
        assert_eq!(work.telemetry.spans("milo.run.change").len(), 1);

        let MarkedWork { dispatch, telemetry, run, .. } = &work;
        dispatch.clock.pass(60_000).await;
        let (project, revision) = (text_at(&ended, "projectId"), number_at(&ended, "revision") as f64);
        let runs = &dispatch.services.runs;
        runs.resume(&dispatch.ctx, "admin", &project, run, revision).await.expect("a run to resume");
        assert_holds(&work.record().await, &[("status", "queued".into()), ("conductor", Value::Null)]);
        runs.dispatch(&dispatch.ctx, &*dispatch.conductors, None).await.expect("a dispatch");
        let claimed = work.record().await;
        let next = text_at(&claimed, "conductor.id");
        assert!(!next.is_empty() && next != work.conductor, "claimed again under {next:?}");
        // The mark of the earlier execution stays, and names only the conductor it was made under.
        assert_holds(&claimed, &[("segmentSpanned", conductor)]);

        let step = start_step(&work.steps, run, &next).await;
        dispatch.clock.pass(5_000).await;
        assert_eq!(dispatch.runner.builds().len(), 2);
        dispatch.cancel(run).await;
        assert_eq!(step.await.unwrap().expect("a step that ends"), StepOutcome::End);
        assert_holds(&work.record().await, &[("status", "cancelled".into())]);

        let [first, second] = &*telemetry.spans("milo.run.change") else { panic!("a span of each execution") };
        assert_unconfirmed(first, work.claimed_at, work.marked_at);
        assert_eq!(second.start as i64, number_at(&claimed, "activeSince"));
        assert!(second.start > first.end);
        // Each end sends the one root of the run again, up to that end.
        let [root, last_root] = &*telemetry.spans("milo.run") else { panic!("the root at each end") };
        assert_eq!(root.span_id, last_root.span_id);
        assert!(last_root.end >= second.end);
        for span in [first, second] {
            assert_eq!(span.parent_span_id.as_ref(), Some(&root.span_id));
        }
        assert_eq!(counted_spans(telemetry), 4.0);
        assert_eq!(ends(telemetry), ["cancelled", "cancelled"]);
    });
}
