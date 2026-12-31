//! Queued work whose ticket may have left the work states since its last read: it starts only on a new read.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use control::{PassOptions, SCHEDULE_MS};
use control_testkit::{Dispatch, assert_holds, at, number_at, on_paused_clock, text_at, ticket};
use domain::{Code, fail};
use jsjson::{Object, Value};
use platform::Dependencies;
use store::Kind;

use crate::{is_code_work, tickets_read};

/// The code work of ticket 701, queued and not claimed yet, in a project polled every ten minutes whose tick ran already.
/// The reads of tickets from then on are the test's.
pub struct QueuedWork {
    pub dispatch: Arc<Dispatch>,
    pub request: String,
    pub run: String,
    earlier_reads: usize,
}

impl QueuedWork {
    pub async fn new(test: &str) -> Option<QueuedWork> {
        QueuedWork::with(test, |all| all).await
    }

    /// The same in a world whose services `configure` changes.
    pub async fn with(test: &str, configure: impl FnOnce(Dependencies) -> Dependencies) -> Option<QueuedWork> {
        let dispatch = Dispatch::at(test, "dispatchPass", configure).await?;
        dispatch.tracker.set_ticket("701", ticket("In Progress", 1));
        dispatch.leases.set_latency(200);
        let scheduled = PassOptions { scheduled_at: Some(dispatch.clock.now()), ..PassOptions::default() };
        dispatch.pass(scheduled).await;
        // Then the ticket's request came and was analysed, which queued its work, outside the control plane.
        let case = dispatch.case;
        dispatch.replay(case.call("dispatchPass", 0), case.call("dispatchPass", 1)).await;
        dispatch.runner.hold();
        let is_of_ticket = |request: &Object| text_at(request, "source.objectId") == "701";
        let request = text_at(&dispatch.one(Kind::Requests, is_of_ticket).await, "id");
        let run = text_at(&code_work_of(&dispatch, &request).await, "id");
        let earlier_reads = dispatch.tracker.reads().len();
        Some(QueuedWork { dispatch, request, run, earlier_reads })
    }

    /// Runs the pass of an announcement.
    pub async fn announce(&self) {
        self.dispatch.pass(notified()).await;
    }

    pub async fn run(&self) -> Object {
        self.dispatch.record(Kind::Runs, &self.run).await
    }

    async fn request(&self) -> Object {
        self.dispatch.record(Kind::Requests, &self.request).await
    }

    /// Fails unless the reads since the work was queued are these many, each of ticket 701 alone.
    #[track_caller]
    fn assert_reads(&self, count: usize) {
        let reads = self.dispatch.tracker.reads();
        assert_eq!(tickets_read(&reads[self.earlier_reads..]), vec![["701"]; count]);
    }

    /// Fails if a conductor or an execution was started.
    #[track_caller]
    fn assert_nothing_started(&self) {
        assert_eq!(self.dispatch.conductors.started(), []);
        assert!(self.dispatch.runner.started().is_empty());
    }
}

fn notified() -> PassOptions {
    PassOptions { is_notified: true, ..PassOptions::default() }
}

async fn code_work_of(dispatch: &Dispatch, request_id: &str) -> Object {
    dispatch.one(Kind::Runs, |run| is_code_work(run) && text_at(run, "requestId") == request_id).await
}

#[test]
fn it_does_not_start_once_its_ticket_moved_which_one_read_finds() {
    on_paused_clock(async || {
        let closed = [("status", "cancelled"), ("state", "cancelled")];
        let held = [("status", "queued"), ("hold.reason", "inactive")];
        for (state, [run, request]) in [("Done", closed), ("Backlog", held)] {
            let test = format!("starts when the ticket moved to {state}, reading it once");
            let Some(work) = QueuedWork::new(&test).await else { return };
            work.dispatch.tracker.set_ticket("701", ticket(state, 1));
            work.announce().await;
            work.assert_reads(1);
            work.assert_nothing_started();
            assert_holds(&work.run().await, &[(run.0, run.1.into())]);
            assert_holds(&work.request().await, &[(request.0, request.1.into())]);
        }
    });
}

#[test]
fn it_starts_once_its_ticket_is_read_in_the_work_states() {
    on_paused_clock(async || {
        let test = "starts once its ticket read back is still in the work states";
        let Some(work) = QueuedWork::new(test).await else { return };
        work.announce().await;
        work.assert_reads(1);
        assert_holds(&work.run().await, &[("status", "running".into())]);
        assert_eq!(work.dispatch.conductors.started_runs(), [&*work.run]);
    });
}

#[test]
fn a_tick_whose_read_of_its_ticket_fails_claims_nothing_and_changes_nothing() {
    on_paused_clock(async || {
        for tick in ["a pass an announcement starts", "its project"] {
            let test = format!(
                "claims nothing on the tick of {tick} when its read of the tickets fails, changing nothing, and starts once \
                 a later tick reads them"
            );
            let Some(work) = QueuedWork::new(&test).await else { return };
            let dispatch = &work.dispatch;
            let before = work.request().await;
            dispatch.tracker.fetched.set(|_| fail(Code::ProviderUnavailable));
            if tick == "its project" {
                dispatch.clock.pass(10 * SCHEDULE_MS).await;
                let scheduled = PassOptions { scheduled_at: Some(dispatch.clock.now()), ..PassOptions::default() };
                dispatch.pass(scheduled).await;
            } else {
                work.announce().await;
            }
            work.assert_reads(1);
            work.assert_nothing_started();
            let unchanged = |path| (path, at(&before, path).clone());
            assert_holds(&work.request().await, &[unchanged("state"), unchanged("ticket"), ("hold", Value::Null)]);
            assert_holds(&work.run().await, &[("status", "queued".into()), ("conductor", Value::Null)]);

            // A later tick reads the ticket, still in the work states.
            dispatch.tracker.fetched.clear();
            work.announce().await;
            work.assert_reads(2);
            assert_holds(&work.run().await, &[("status", "running".into())]);
        }
    });
}

#[test]
fn no_ticket_is_read_while_no_work_is_about_to_start() {
    on_paused_clock(async || {
        // The work waits for a retry that is not due yet.
        let Some(work) = QueuedWork::new("reads nothing when no work is about to start").await else { return };
        let waiting = work.run().await;
        assert_holds(&waiting, &[("retry.failures", 1.into())]);
        assert!(number_at(&waiting, "retry.dueAt") > work.dispatch.clock.now());
        work.announce().await;
        work.assert_reads(0);
        assert_holds(&work.run().await, &[("status", "queued".into())]);
    });
}

#[test]
fn it_does_not_start_on_the_tick_of_another_project_once_its_ticket_closed() {
    on_paused_clock(async || {
        // The other project's tick is due; that of the ticket's project is not.
        let test = "never starts on the tick of another project when its ticket closed";
        let Some(work) = QueuedWork::new(test).await else { return };
        let dispatch = &work.dispatch;
        assert_eq!(dispatch.list(Kind::Projects).await.len(), 2);
        dispatch.tracker.set_ticket("701", ticket("Done", 1));
        dispatch.clock.pass(SCHEDULE_MS).await;
        let scheduled = PassOptions { scheduled_at: Some(dispatch.clock.now()), ..PassOptions::default() };
        dispatch.pass(scheduled).await;
        work.assert_reads(1);
        work.assert_nothing_started();
        assert_holds(&work.run().await, &[("status", "cancelled".into())]);
    });
}

/// The runs of two projects with places for all their work. Each has a ticket's work through its own connection, 701 in the
/// first and 801 in the second, and a request's work without a ticket. All four are queued.
struct TwoConnections {
    dispatch: Arc<Dispatch>,
    /// The requests of the tickets.
    requests: [Object; 2],
    ticketed: [Object; 2],
    plain: [Object; 2],
}

impl TwoConnections {
    async fn new(test: &str) -> Option<TwoConnections> {
        let four = |all| Dependencies { concurrency: 4, ..all };
        let dispatch = Dispatch::at(test, "dispatchPass", four).await?;
        dispatch.runner.hold();
        let (mut requests, mut ticketed, mut plain) = (Vec::new(), Vec::new(), Vec::new());
        for object_id in ["701", "801"] {
            dispatch.tracker.set_ticket(object_id, ticket("In Progress", 1));
            let is_of_ticket = |request: &Object| text_at(request, "source.objectId") == object_id;
            let request = dispatch.one(Kind::Requests, is_of_ticket).await;
            let project_id = text_at(&request, "projectId");
            let is_plain = |request: &Object| {
                text_at(request, "projectId") == project_id && text_at(request, "source.provider") == "direct"
            };
            let without_ticket = text_at(&dispatch.one(Kind::Requests, is_plain).await, "id");
            ticketed.push(code_work_of(&dispatch, &text_at(&request, "id")).await);
            plain.push(code_work_of(&dispatch, &without_ticket).await);
            requests.push(request);
        }
        let two = |records: Vec<Object>| records.try_into().expect("two records");
        Some(TwoConnections { dispatch, requests: two(requests), ticketed: two(ticketed), plain: two(plain) })
    }
}

#[test]
fn a_connection_whose_read_fails_holds_back_its_own_ticket_work_alone() {
    on_paused_clock(async || {
        for tick in ["a pass an announcement starts", "the projects"] {
            let test = format!(
                "starts every other work on the tick of {tick}, and the failing connection's ticket work once a later tick \
                 reads it"
            );
            let Some(two) = TwoConnections::new(&test).await else { return };
            let dispatch = &two.dispatch;
            dispatch.leases.set_latency(200);
            let is_failing = Arc::new(AtomicBool::new(true));
            let (failing, tracker) = (is_failing.clone(), Arc::downgrade(&dispatch.tracker));
            dispatch.tracker.fetched.set(move |asked| {
                if failing.load(Ordering::Relaxed) && asked.object_ids.iter().any(|object_id| object_id == "701") {
                    return fail(Code::ProviderUnavailable);
                }
                let tracker = tracker.upgrade().expect("the test's tracker");
                Ok(asked.object_ids.iter().filter_map(|object_id| tracker.event_of(object_id)).collect())
            });
            let scheduled = PassOptions { scheduled_at: Some(dispatch.clock.now()), ..PassOptions::default() };
            dispatch.pass(if tick == "the projects" { scheduled } else { notified() }).await;

            // Each connection was read once.
            let mut reads = dispatch.tracker.reads();
            reads.sort_unstable_by_key(|read| read.object_ids.clone());
            assert_eq!(tickets_read(&reads), [["701"], ["801"]]);
            let ids = |runs: [&Object; 3]| runs.map(|run| text_at(run, "id"));
            let mut others = ids([&two.ticketed[1], &two.plain[0], &two.plain[1]]);
            let mut started = dispatch.conductors.started_runs();
            others.sort_unstable();
            started.sort_unstable();
            assert_eq!(started, others);
            for run in &others {
                assert_holds(&dispatch.record(Kind::Runs, run).await, &[("status", "running".into())]);
            }
            // What waits for the failed read is as it was.
            let (request, waiting) = (&two.requests[0], &two.ticketed[0]);
            let waiting_id = text_at(waiting, "id");
            assert_holds(waiting, &[("status", "queued".into()), ("conductor", Value::Null)]);
            assert_holds(request, &[("hold", Value::Null)]);
            assert_eq!(dispatch.record(Kind::Runs, &waiting_id).await, *waiting);
            assert_eq!(dispatch.record(Kind::Requests, &text_at(request, "id")).await, *request);

            is_failing.store(false, Ordering::Relaxed);
            dispatch.pass(notified()).await;
            assert_holds(&dispatch.record(Kind::Runs, &waiting_id).await, &[("status", "running".into())]);
            assert!(dispatch.conductors.started_runs().contains(&waiting_id));
        }
    });
}
