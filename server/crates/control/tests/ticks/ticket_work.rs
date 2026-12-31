//! The reads of the tickets of running work, at its project's polling interval.

use std::sync::Arc;

use control::SCHEDULE_MS;
use control_testkit::{
    Dispatch, Happening, Schedule, Scheduled, TicketRead, World, assert_holds, number_at, on_paused_clock,
    recorded, text_at, ticket,
};
use jsjson::{Object, Value};
use platform::Dependencies;
use ports::StepOutcome;
use store::Kind;

use crate::{is_code_work, longest_gap, settled_at_once};

/// The code work of a project's tickets, which one connection without a webhook reads. The first scheduled pass gave each
/// run its conductor, whose first step started a round that goes on. The reads of the tickets from then on are the test's.
pub struct TicketWork {
    pub dispatch: Arc<Dispatch>,
    latency_ms: i64,
    /// When the first scheduled pass came.
    pub first: i64,
    pub project: String,
    pub requests: Vec<String>,
    pub runs: Vec<String>,
    earlier_reads: usize,
}

impl TicketWork {
    /// The one ticket's work of a recorded test, whose ticks begin 200 ms late.
    pub async fn new(test: &str) -> Option<Arc<TicketWork>> {
        TicketWork::of(test, 200, 1).await
    }

    /// The work of as many tickets, the first being 701, whose ticks begin that late.
    async fn of(test: &str, latency_ms: i64, tickets: usize) -> Option<Arc<TicketWork>> {
        let world = TicketWork::seed(test, tickets).await?;
        Some(TicketWork::begin(world, test, latency_ms, tickets).await)
    }

    /// The world the work of a recorded test begins in, for a test that changes its services first.
    pub async fn seed(test: &str, tickets: usize) -> Option<World> {
        let concurrent = |all| Dependencies { concurrency: tickets.max(2), ..all };
        World::at(recorded().case(test).call("dispatchPass", 0), concurrent).await
    }

    pub async fn begin(world: World, test: &str, latency_ms: i64, tickets: usize) -> Arc<TicketWork> {
        let dispatch = Dispatch::over(world, recorded().case(test));
        let project = text_at(&dispatch.one(Kind::Projects, |_| true).await, "id");
        let (mut requests, mut runs) = (Vec::new(), Vec::new());
        for number in 1..=tickets {
            let object_id = (700 + number).to_string();
            dispatch.tracker.set_ticket(&object_id, ticket("In Progress", number));
            let is_of_ticket = |request: &Object| text_at(request, "source.objectId") == object_id;
            let request = text_at(&dispatch.one(Kind::Requests, is_of_ticket).await, "id");
            let is_work = |run: &Object| is_code_work(run) && text_at(run, "requestId") == request;
            runs.push(text_at(&dispatch.one(Kind::Runs, is_work).await, "id"));
            requests.push(request);
        }
        dispatch.runner.hold();
        let first = dispatch.clock.now();
        let only =
            Schedule { start: first, passes: 1, latency_ms, is_settled: settled_at_once(), ..Schedule::default() };
        dispatch.schedule(only).await;
        for run in &runs {
            let conductor = text_at(&dispatch.record(Kind::Runs, run).await, "conductor.id");
            dispatch.start_round(run, &conductor).await;
        }
        let earlier_reads = dispatch.tracker.reads().len();
        Arc::new(TicketWork { dispatch, latency_ms, first, project, requests, runs, earlier_reads })
    }

    /// The reads of the tickets since the work started.
    pub fn reads(&self) -> Vec<TicketRead> {
        self.dispatch.tracker.reads().split_off(self.earlier_reads)
    }

    /// When each of those reads was made.
    pub fn read_instants(&self) -> Vec<i64> {
        self.reads().iter().map(|read| read.at).collect()
    }

    /// Runs as many scheduled passes from the scheduled minute after the first pass.
    pub async fn passes(&self, minute: i64, passes: usize, schedule: Schedule) -> Scheduled {
        let start = self.first + minute * SCHEDULE_MS;
        self.dispatch.schedule(Schedule { start, passes, latency_ms: self.latency_ms, ..schedule }).await
    }

    /// The work of the first ticket.
    pub async fn run(&self) -> Object {
        self.dispatch.record(Kind::Runs, &self.runs[0]).await
    }

    /// The request of the first ticket.
    pub async fn request(&self) -> Object {
        self.dispatch.record(Kind::Requests, &self.requests[0]).await
    }

    /// The project's polling interval as it applies now.
    pub async fn poll_interval(&self) -> i64 {
        let context = &self.dispatch.services.context;
        let operations = projects::project_operations(&self.dispatch.ctx, context, &self.project).await;
        operations.expect("the project's settings").poll_interval_ms as i64
    }
}

fn running() -> [(&'static str, Value); 2] {
    [("status", "running".into()), ("cancelRequested", false.into())]
}

#[test]
fn are_read_again_at_every_tick() {
    on_paused_clock(async || {
        for latency in [200, 1_000] {
            let test = format!(
                "are read again at every tick, at most 30 seconds apart across scheduled minutes, when a tick takes \
                 {latency} ms before its first read"
            );
            let Some(work) = TicketWork::of(&test, latency, 1).await else { return };
            work.passes(1, 4, Schedule::default()).await.assert_handed_over();
            let read_at = work.read_instants();
            assert!((3..=5).contains(&read_at.len()), "four minutes of work were read at {read_at:?}");
            assert!(longest_gap(&read_at) <= SCHEDULE_MS, "{read_at:?}");
            assert_holds(&work.run().await, &running());
        }
    });
}

#[test]
fn stop_the_work_at_the_next_tick_once_a_person_moves_one_right_after_a_read() {
    on_paused_clock(async || {
        for latency in [200, 1_000] {
            let test = format!(
                "stop at the next tick when a person moves one out of the work states right after a tick read it \
                 ({latency} ms before the first read)"
            );
            let Some(work) = TicketWork::of(&test, latency, 1).await else { return };
            let dispatch = &work.dispatch;
            let only = Schedule { is_settled: settled_at_once(), ..Schedule::default() };
            work.passes(1, 1, only).await.assert_handed_over();
            // Nothing tells Milo of the move.
            let last_read = *work.read_instants().last().expect("a read of the ticket");
            dispatch.clock.until(last_read + 1).await;
            let moved_at = dispatch.clock.now();
            dispatch.tracker.set_ticket("701", ticket("Backlog", 1));
            // The live conductor's next step comes within ten seconds of the tick that sees the move.
            let step = Happening::new(work.first + 2 * SCHEDULE_MS + 10_000, {
                let work = work.clone();
                async move {
                    let conductor = text_at(&work.run().await, "conductor.id");
                    assert_eq!(work.dispatch.step(&work.runs[0], &conductor, 5_000).await, StepOutcome::End);
                }
            });
            let only = Schedule { happenings: vec![step], is_settled: settled_at_once(), ..Schedule::default() };
            work.passes(2, 1, only).await.assert_handed_over();

            let seen_at =
                work.read_instants().into_iter().find(|at| *at >= moved_at).expect("a read after the move");
            assert!(seen_at - moved_at <= SCHEDULE_MS, "read {} ms after the move", seen_at - moved_at);
            assert_holds(&work.request().await, &[("hold.reason", "inactive".into())]);
            // The step ended the work as held, which keeps its round.
            let ended = work.run().await;
            let held = [
                ("cancelRequested", true.into()),
                ("status", "cancelled".into()),
                ("stage", "held".into()),
                ("rounds", 1.into()),
            ];
            assert_holds(&ended, &held);
            let asked_after = number_at(&ended, "cancelRequestedAt") - moved_at;
            assert!(asked_after <= SCHEDULE_MS, "the stop was asked for {asked_after} ms after the move");
        }
    });
}

#[test]
fn of_one_connection_cost_one_read_a_tick_however_many_run() {
    on_paused_clock(async || {
        let test = "of one connection cost one tracker read per tick, however many run";
        let Some(work) = TicketWork::of(test, 200, 10).await else { return };
        let is_running = |run: &Object| text_at(run, "status") == "running";
        assert_eq!(work.dispatch.matching(Kind::Runs, is_running).await.len(), 10);
        let scheduled = work.passes(1, 2, Schedule::default()).await;
        scheduled.assert_handed_over();
        let reads = work.reads();
        assert_eq!(reads.len(), scheduled.ran.len());
        let tickets: Vec<String> = (701..=710).map(|number: i64| number.to_string()).collect();
        for mut read in reads {
            read.object_ids.sort_unstable();
            assert_eq!(read.object_ids, tickets);
        }
    });
}

#[test]
fn are_read_once_in_each_scheduled_pass_at_the_shortest_interval() {
    on_paused_clock(async || {
        let test = "come six times a minute at a 10-second interval, each within a scheduled pass";
        let Some(work) = TicketWork::new(test).await else { return };
        let scheduled = work.passes(1, 4, Schedule::default()).await;
        scheduled.assert_handed_over();
        let read_at = work.read_instants();
        // The ticks keep to the scheduled minutes.
        for pass in &scheduled.ran[1..] {
            let minute = pass.scheduled..pass.scheduled + SCHEDULE_MS;
            assert_eq!(read_at.iter().filter(|at| minute.contains(at)).count(), 1, "{pass:?}: {read_at:?}");
        }
        assert!(longest_gap(&read_at) <= SCHEDULE_MS, "{read_at:?}");
    });
}

#[test]
fn are_read_once_in_ten_minutes_at_a_ten_minute_interval_and_the_passes_between_end_at_once() {
    on_paused_clock(async || {
        let test = "come once in ten minutes at a 10-minute interval, and the passes in between hold the dispatcher no \
                    longer than a tick";
        let Some(work) = TicketWork::new(test).await else { return };
        let scheduled = work.passes(1, 21, Schedule::default()).await;
        scheduled.assert_handed_over();
        let read_at = work.read_instants();
        assert!(read_at.len() == 2 && longest_gap(&read_at) == 600_000, "{read_at:?}");
        for pass in &scheduled.ran {
            assert!(pass.ended - pass.begun <= 5_000, "a pass without a tick due took long: {pass:?}");
        }
    });
}
