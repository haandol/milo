//! Work that goes on beside the ticks: it holds back no read of a ticket, no stop and no handoff of a pass.

use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use async_trait::async_trait;
use base::Result;
use control::{CONTROLLER_LEASE, LEASE_RETRY_MS, SCHEDULE_MS, TERMINATION_GRACE_MS};
use control_loop::{LoopDefinitions, LoopServices, LoopWriteBack};
use control_testkit::{
    Happening, Notice, Schedule, TestClock, assert_holds, number_at, on_paused_clock, text_at, ticket,
};
use cstore::ControlAction;
use ctx::Ctx;
use jsjson::Object;
use store::Kind;

use crate::longest_gap;
use crate::ticket_work::TicketWork;

/// How many scheduled passes begin within `ms`.
fn passes_in(ms: i64) -> usize {
    (ms as usize).div_ceil(SCHEDULE_MS as usize)
}

/// A poll of the project's connection that a person asks for, which a tick admits as a control job. As it starts, a person
/// moves the ticket out of the work states, which nothing tells Milo, and the tracker answers it only later. The ticks' own
/// polls are answered at once.
struct SlowPoll {
    work: Arc<TicketWork>,
    takes_ms: i64,
    /// When the tracker was asked, and the ticket moved.
    asked_at: OnceLock<i64>,
}

impl SlowPoll {
    fn new(work: &Arc<TicketWork>, takes_ms: i64) -> Arc<SlowPoll> {
        let poll = Arc::new(SlowPoll { work: work.clone(), takes_ms, asked_at: OnceLock::new() });
        let asked = Arc::downgrade(&poll);
        work.dispatch.tracker.polled.wait(move |_| {
            let poll = asked.upgrade();
            async move {
                if let Some(poll) = poll {
                    poll.answer().await;
                }
                Ok(Default::default())
            }
        });
        poll
    }

    /// Answers a poll: the first one that is asked once the job runs is the job's.
    async fn answer(&self) {
        let dispatch = &self.work.dispatch;
        let is_running =
            dispatch.list(Kind::ControlJobs).await.iter().any(|job| text_at(job, "state") == "running");
        if is_running && self.asked_at.set(dispatch.clock.now()).is_ok() {
            dispatch.tracker.set_ticket("701", ticket("Backlog", 1));
            dispatch.clock.pass(self.takes_ms).await;
        }
    }

    /// The project's administrator asks for the poll, whose own announcement is lost.
    fn queue(self: &Arc<Self>, at: i64) -> Happening {
        let work = self.work.clone();
        Happening::new(at, async move {
            let connection = text_at(&work.dispatch.one(Kind::EventConnections, |_| true).await, "id");
            let asked = work.dispatch.ask("admin", &work.project, ControlAction::EventsPoll, &connection).await;
            asked.expect("the queued poll");
        })
    }

    fn asked_at(&self) -> i64 {
        *self.asked_at.get().expect("a poll that a pass ran")
    }

    /// Fails unless the job ran once and completed, the ticket was read one polling interval apart meanwhile, but for as
    /// long as another tick's own steps may have held the lease, and its move stopped the work within one interval.
    async fn assert_ran_beside(&self, held_ms: i64) {
        self.assert_completed().await;
        let interval = self.work.poll_interval().await;
        let read_at = self.work.read_instants();
        assert!(longest_gap(&read_at) <= interval + held_ms, "{read_at:?}");
        assert_holds(&self.work.request().await, &[("hold.reason", "inactive".into())]);
        let stopping = self.work.run().await;
        assert_holds(&stopping, &[("cancelRequested", true.into())]);
        let stopped_after = number_at(&stopping, "cancelRequestedAt") - self.asked_at();
        assert!(stopped_after <= interval, "the stop was asked for {stopped_after} ms after the move");
    }

    async fn assert_completed(&self) {
        let job = self.work.dispatch.one(Kind::ControlJobs, |_| true).await;
        assert_holds(&job, &[("state", "completed".into())]);
    }
}

#[test]
fn a_job_of_45_seconds_that_a_scheduled_tick_admits_holds_back_no_read() {
    on_paused_clock(async || {
        for (tick, queued_at) in [("first", -1_000), ("last", 10_000)] {
            let test =
                format!("while a control job that the {tick} tick of a scheduled pass admits takes 45 seconds");
            let Some(work) = TicketWork::new(&test).await else { return };
            let poll = SlowPoll::new(&work, 45_000);
            let happenings = vec![poll.queue(work.first + SCHEDULE_MS + queued_at)];
            work.passes(1, 3, Schedule { happenings, ..Schedule::default() }).await.assert_handed_over();
            poll.assert_ran_beside(0).await;
        }
    });
}

#[test]
fn a_job_that_cannot_continue_later_runs_in_a_pass_of_its_own_beside_the_scheduled_ones() {
    on_paused_clock(async || {
        for takes_ms in [45_000, 280_000] {
            let test =
                format!("while a manual poll that cannot continue later takes {takes_ms} ms in a pass of its own");
            let Some(work) = TicketWork::new(&test).await else { return };
            let poll = SlowPoll::new(&work, takes_ms);
            let queued_at = work.first + SCHEDULE_MS + 10_000;
            let schedule =
                Schedule { happenings: vec![poll.queue(queued_at)], announces: true, ..Schedule::default() };
            let scheduled = work.passes(1, passes_in(takes_ms) + 3, schedule).await;
            // The pass of its own judges stops beside the poll every ten seconds, which takes the lease for that judgement: a
            // scheduled tick that comes at such an instant waits for it once.
            assert!(scheduled.refused <= scheduled.ran.len(), "{scheduled:?}");
            scheduled.assert_in_time();
            let announced_at = *scheduled.announced.first().expect("an announcement");
            assert!(announced_at - queued_at <= SCHEDULE_MS, "announced {} ms after it", announced_at - queued_at);
            poll.assert_ran_beside(LEASE_RETRY_MS).await;
        }
    });
}

#[test]
fn a_job_whose_announcements_are_lost_runs_one_scheduled_pass_later() {
    on_paused_clock(async || {
        for interval in [30_000, 600_000] {
            let test =
                format!("announcements are lost one scheduled pass later, at a polling interval of {interval} ms");
            let Some(work) = TicketWork::new(&test).await else { return };
            let poll = SlowPoll::new(&work, 5_000);
            let queued_at = work.first + SCHEDULE_MS + 10_000;
            let schedule = Schedule {
                happenings: vec![poll.queue(queued_at)],
                announces: true,
                lost: 1,
                ..Schedule::default()
            };
            let scheduled = work.passes(1, 4, schedule).await;
            scheduled.assert_handed_over();
            let [lost_at, again_at, ..] = *scheduled.announced else { panic!("{:?}", scheduled.announced) };
            assert!(lost_at - queued_at <= SCHEDULE_MS && again_at - lost_at <= SCHEDULE_MS, "{scheduled:?}");
            let asked_after = poll.asked_at() - again_at;
            assert!((0..=1_000).contains(&asked_after), "it ran {asked_after} ms after the second announcement");
            poll.assert_completed().await;
        }
    });
}

#[test]
fn an_announced_pass_holds_the_lease_for_its_own_steps_only_and_not_for_the_job_it_admits() {
    on_paused_clock(async || {
        for offset in [10_000, 29_900] {
            let test =
                format!("while a control job that the pass of an announcement {offset} ms into a minute admits");
            let Some(work) = TicketWork::new(&test).await else { return };
            let poll = SlowPoll::new(&work, 45_000);
            let announced_at = work.first + SCHEDULE_MS + offset;
            let let_go_at = Arc::new(OnceLock::new());
            let watches = {
                let (poll, let_go_at) = (poll.clone(), let_go_at.clone());
                Happening::new(announced_at + 1, async move {
                    let dispatch = &poll.work.dispatch;
                    while poll.asked_at.get().is_none() || dispatch.leases.held(CONTROLLER_LEASE).is_some() {
                        dispatch.clock.pass(1).await;
                    }
                    let_go_at.set(dispatch.clock.now()).expect("the first release");
                })
            };
            let schedule = Schedule {
                happenings: vec![poll.queue(announced_at), watches],
                notices: vec![Notice { at: announced_at, ended: None }],
                ..Schedule::default()
            };
            work.passes(1, 3, schedule).await.assert_handed_over();
            let held_ms = let_go_at.get().expect("the release") - announced_at;
            assert!(held_ms < 1_000, "the tick held the lease for {held_ms} ms");
            poll.assert_ran_beside(held_ms).await;
        }
    });
}

/// Work beside the ticks that takes long the first time it comes from an instant on.
struct SlowWork {
    clock: Arc<TestClock>,
    from: i64,
    takes_ms: i64,
    /// When it began and ended.
    ran: Mutex<(Option<i64>, Option<i64>)>,
}

impl SlowWork {
    fn new(clock: &Arc<TestClock>, from: i64, takes_ms: i64) -> Arc<SlowWork> {
        Arc::new(SlowWork { clock: clock.clone(), from, takes_ms, ran: Mutex::default() })
    }

    /// Takes the time if this is the first time; whether it did.
    async fn takes_long(&self) -> bool {
        let ran = || self.ran.lock().unwrap_or_else(PoisonError::into_inner);
        let now = self.clock.now();
        let is_first = now >= self.from && ran().0.is_none();
        if is_first {
            ran().0 = Some(now);
            self.clock.pass(self.takes_ms).await;
            ran().1 = Some(self.clock.now());
        }
        is_first
    }

    fn has_ended(&self) -> bool {
        self.ran.lock().unwrap_or_else(PoisonError::into_inner).1.is_some()
    }
}

/// The reads of the factory definitions, one of which takes long and reads nothing.
struct SlowDefinitions {
    definitions: Arc<dyn LoopDefinitions>,
    slow: Arc<SlowWork>,
}

#[async_trait]
impl LoopDefinitions for SlowDefinitions {
    async fn observe_all(&self, ctx: &Ctx, until: Option<i64>) -> Result<()> {
        if self.slow.takes_long().await { Ok(()) } else { self.definitions.observe_all(ctx, until).await }
    }
}

/// The ticket write-back, one of which takes long and writes nothing.
struct SlowWriteBack {
    write_back: Arc<dyn LoopWriteBack>,
    slow: Arc<SlowWork>,
}

#[async_trait]
impl LoopWriteBack for SlowWriteBack {
    async fn reconcile_all(&self, ctx: &Ctx, until: Option<i64>) -> Result<()> {
        if self.slow.takes_long().await { Ok(()) } else { self.write_back.reconcile_all(ctx, until).await }
    }
}

fn slow_definitions(services: &mut LoopServices, slow: Arc<SlowWork>) {
    services.factory_definitions =
        Arc::new(SlowDefinitions { definitions: services.factory_definitions.clone(), slow });
}

fn slow_write_back(services: &mut LoopServices, slow: Arc<SlowWork>) {
    services.ticket_write_back = Arc::new(SlowWriteBack { write_back: services.ticket_write_back.clone(), slow });
}

/// The ticket work of the recorded test, beside whose ticks from the second scheduled pass on one work takes that long.
async fn beside_slow_work(
    test: &str,
    takes_ms: i64,
    slow_down: fn(&mut LoopServices, Arc<SlowWork>),
) -> Option<(Arc<TicketWork>, Arc<SlowWork>)> {
    let mut world = TicketWork::seed(test, 1).await?;
    let slow = SlowWork::new(&world.clock, world.clock.now() + SCHEDULE_MS + 5_000, takes_ms);
    world.rewire(|services| slow_down(services, slow.clone()));
    Some((TicketWork::begin(world, test, 200, 1).await, slow))
}

#[test]
fn every_scheduled_pass_ends_at_its_handoff_while_slow_work_goes_on() {
    on_paused_clock(async || {
        let slow_downs: [(_, _, fn(&mut LoopServices, Arc<SlowWork>)); 3] = [
            ("definitions", 280_000, slow_definitions),
            ("definitions", 330_000, slow_definitions),
            ("write-back", 280_000, slow_write_back),
        ];
        for (name, takes_ms, slow_down) in slow_downs {
            let test = format!("while the {name} a tick starts beside itself take {takes_ms} ms");
            let Some((work, slow)) = beside_slow_work(&test, takes_ms, slow_down).await else { return };
            let schedule = Schedule { announces: true, ..Schedule::default() };
            work.passes(1, passes_in(takes_ms) + 2, schedule).await.assert_handed_over();
            assert!(slow.has_ended());
            let read_at = work.read_instants();
            assert!(longest_gap(&read_at) <= work.poll_interval().await, "{read_at:?}");
            let goes_on = [("status", "running".into()), ("cancelRequested", false.into())];
            assert_holds(&work.run().await, &goes_on);
        }
    });
}

#[test]
fn a_stop_whose_notices_are_lost_is_marked_within_30_seconds_of_its_judgement_while_slow_reads_go_on() {
    on_paused_clock(async || {
        let test = "marks a stop whose notices are all lost within 30 seconds of its first judgement while the definition \
                    reads beside the ticks take 330 seconds";
        let Some((work, slow)) = beside_slow_work(test, 330_000, slow_definitions).await else { return };
        let dispatch = work.dispatch.clone();
        let conductor = text_at(&work.run().await, "conductor.id");
        // The run's conductor ends, the running executions cannot be read from then on, and the run is cancelled.
        let ends = {
            let (dispatch, conductor) = (dispatch.clone(), conductor.clone());
            Happening::new(work.first + SCHEDULE_MS + 200_000, async move {
                dispatch.conductors.end(&conductor);
                dispatch.conductors.refuse_lists();
            })
        };
        let stop = Arc::new(OnceLock::new());
        let cancels = {
            let (dispatch, run, stop) = (dispatch.clone(), work.runs[0].clone(), stop.clone());
            Happening::new(work.first + SCHEDULE_MS + 221_000, async move {
                stop.set(dispatch.cancel(&run).await).expect("the first cancellation");
            })
        };
        let schedule = Schedule { happenings: vec![ends, cancels], announces: true, ..Schedule::default() };
        work.passes(1, 7, schedule).await.assert_handed_over();
        assert!(slow.has_ended());

        let marked: Object = work.run().await;
        let unconfirmed = [
            ("status", "unknown".into()),
            ("stage", "termination_unknown".into()),
            ("conductor.id", (&*conductor).into()),
        ];
        assert_holds(&marked, &unconfirmed);
        let marked_at = number_at(&marked, "updatedAt");
        let stop = *stop.get().expect("a cancellation");
        assert!(marked_at - stop >= TERMINATION_GRACE_MS, "marked {} ms after the stop", marked_at - stop);
        let judged = dispatch.runs.judgements();
        let first = judged.into_iter().find(|at| *at >= stop).expect("a judgement after the stop");
        assert!(marked_at - first <= TERMINATION_GRACE_MS, "marked {} ms after that judgement", marked_at - first);
    });
}
