//! Work that becomes ready while another project ticks.

use std::sync::Arc;

use control::{CONTROLLER_LEASE, SCHEDULE_MS};
use control_testkit::{Dispatch, Happening, Notice, Schedule, assert_holds, on_paused_clock, text_at};
use jsjson::Object;
use platform::Dependencies;
use ports::StepOutcome;
use store::Kind;

/// Running work of a project polled every 30 seconds, which the first scheduled pass gave its conductor, and a second
/// project polled every ten minutes whose request becomes ready.
struct TwoProjects {
    dispatch: Arc<Dispatch>,
    /// When the first scheduled pass came.
    first: i64,
    /// The second project.
    other: String,
    running: String,
    conductor: String,
}

impl TwoProjects {
    async fn new(test: &str, concurrency: usize) -> Option<Arc<TwoProjects>> {
        let test = format!("work that becomes ready while another project ticks > {test}");
        let concurrent = |all| Dependencies { concurrency, ..all };
        let dispatch = Dispatch::at(&test, "dispatchPass", concurrent).await?;
        let named = |name| move |project: &Object| text_at(project, "name") == name;
        let other = text_at(&dispatch.one(Kind::Projects, named("Other project")).await, "id");
        let busy = text_at(&dispatch.one(Kind::Projects, named("Busy project")).await, "id");
        let running = dispatch.one(Kind::Runs, |run| is_change_of(run, &busy)).await;
        let running = text_at(&running, "id");
        dispatch.runner.hold();
        let first = dispatch.clock.now();
        dispatch.schedule(Schedule { start: first, passes: 1, latency_ms: 200, ..Schedule::default() }).await;
        let conductor = text_at(&dispatch.record(Kind::Runs, &running).await, "conductor.id");
        dispatch.start_round(&running, &conductor).await;
        Some(Arc::new(TwoProjects { dispatch, first, other, running, conductor }))
    }

    /// The second project's request comes at the instant and is analysed at once, which makes it ready.
    fn becomes_ready(self: &Arc<Self>, at: i64) -> Happening {
        let two = self.clone();
        Happening::new(at, async move {
            let (dispatch, case) = (&two.dispatch, two.dispatch.case);
            let is_request = |request: &Object| {
                text_at(request, "projectId") == two.other && text_at(request, "title") == "Fix readme"
            };
            let requests = case.first(Kind::Requests, is_request);
            let [request] = &*requests else { panic!("the ready request: {requests:?}") };
            let id = text_at(request, "id");
            let is_of = |record: &Object| text_at(record, "requestId") == id;
            let analysis = case.first(Kind::Runs, |run| is_of(run) && text_at(run, "kind") == "analysis");
            let reviews = case.first(Kind::Reviews, is_of);
            dispatch.write(Kind::Requests, requests.clone()).await;
            dispatch.write(Kind::Runs, analysis).await;
            dispatch.write(Kind::Reviews, reviews).await;
            assert_holds(&dispatch.record(Kind::Requests, &id).await, &[("state", "ready".into())]);
        })
    }

    /// The code work of the second project's request.
    async fn ready_work(&self) -> Object {
        self.dispatch.one(Kind::Runs, |run| is_change_of(run, &self.other)).await
    }

    /// How long after the instant the work's conductor was first started.
    fn started_after(&self, work: &Object, at: i64) -> i64 {
        self.dispatch.conductors.first_started(&text_at(work, "id")).expect("a conductor of the work") - at
    }
}

fn is_change_of(run: &Object, project_id: &str) -> bool {
    text_at(run, "kind") == "change" && text_at(run, "projectId") == project_id
}

fn starts_once_announced(offset: i64) {
    on_paused_clock(async move || {
        let test = format!(
            "starts at once when its readiness is announced {offset} ms into a minute, and only once when the next tick runs"
        );
        let Some(two) = TwoProjects::new(&test, 2).await else { return };
        let ready_at = two.first + SCHEDULE_MS + offset;
        let scheduled = two.dispatch.schedule(Schedule {
            start: two.first + SCHEDULE_MS,
            passes: 2,
            latency_ms: 200,
            happenings: vec![two.becomes_ready(ready_at)],
            notices: vec![Notice { at: ready_at, ended: None }],
            ..Schedule::default()
        });
        scheduled.await.assert_handed_over();
        let work = two.ready_work().await;
        assert_holds(&work, &[("status", "running".into()), ("conductor.confirmed", true.into())]);
        // The announced pass claimed it as it came, while the other project's pass waited between its ticks.
        let started_after = two.started_after(&work, ready_at);
        assert!((0..=1_000).contains(&started_after), "started {started_after} ms after its readiness");
        assert_eq!(two.dispatch.conductors.started_runs(), [two.running.clone(), text_at(&work, "id")]);
    });
}

#[test]
fn starts_at_once_when_its_readiness_is_announced_as_a_pass_ends() {
    starts_once_announced(3_000);
}

#[test]
fn starts_at_once_when_its_readiness_is_announced_in_the_middle_of_a_minute() {
    starts_once_announced(23_000);
}

#[test]
fn starts_at_once_and_only_once_when_its_readiness_is_announced_right_before_the_next_pass() {
    starts_once_announced(57_000);
}

#[test]
fn starts_as_soon_as_a_tick_that_holds_the_lease_lets_it_go() {
    on_paused_clock(async || {
        let test = "starts as soon as a tick that holds the lease when its readiness is announced lets it go";
        let Some(two) = TwoProjects::new(test, 2).await else { return };
        let ready_at = two.first + SCHEDULE_MS + 13_000;
        let leases = two.dispatch.leases.clone();
        // A tick holds the lease for two more seconds when the announcement comes.
        let holds =
            Happening::new(ready_at, async move { leases.give(CONTROLLER_LEASE, "a long tick", ready_at + 2_000) });
        let scheduled = two.dispatch.schedule(Schedule {
            start: two.first + SCHEDULE_MS,
            passes: 1,
            latency_ms: 200,
            happenings: vec![two.becomes_ready(ready_at), holds],
            notices: vec![Notice { at: ready_at, ended: None }],
            ..Schedule::default()
        });
        assert_eq!(scheduled.await.ran.len(), 1);
        let started_after = two.started_after(&two.ready_work().await, ready_at);
        assert!((2_000..=3_000).contains(&started_after), "started {started_after} ms after its readiness");
    });
}

#[test]
fn waits_while_no_place_is_free_and_starts_once_a_conductors_end_frees_one() {
    on_paused_clock(async || {
        // The work was ready before the first pass, which queued it behind the running work, which has the only place.
        let test = "keeps ready work waiting while the installation has no free place, and starts it once a conductor end \
                frees one";
        let Some(two) = TwoProjects::new(test, 1).await else { return };
        assert_holds(&two.ready_work().await, &[("status", "queued".into())]);
        let ends_at = two.first + SCHEDULE_MS + 25_000;
        let ends = {
            let two = two.clone();
            Happening::new(ends_at, async move {
                two.dispatch.runner.release();
                let outcome = two.dispatch.step(&two.running, &two.conductor, 5_000).await;
                assert_eq!(outcome, StepOutcome::End);
                two.dispatch.conductors.end(&two.conductor);
            })
        };
        let scheduled = two.dispatch.schedule(Schedule {
            start: two.first + SCHEDULE_MS,
            passes: 2,
            latency_ms: 200,
            happenings: vec![ends],
            notices: vec![Notice { at: ends_at, ended: Some(two.conductor.clone()) }],
            ..Schedule::default()
        });
        scheduled.await.assert_handed_over();
        let work = two.ready_work().await;
        let started_after = two.started_after(&work, ends_at);
        assert!((0..=1_000).contains(&started_after), "started {started_after} ms after the end");
        assert_eq!(two.dispatch.conductors.started_runs(), [two.running.clone(), text_at(&work, "id")]);
    });
}
