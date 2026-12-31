//! Work whose end nobody could confirm: it keeps its place and its change until a read shows the end or an administrator
//! settles it.

use std::ops::Deref;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use base::Error;
use control_testkit::{ConductedWork, Schedule, World, assert_holds, at, on_paused_clock, recorded, text_at};
use cstore::{Role, TaskKind};
use domain::{Code, code_of};
use jsjson::{Object, Value, obj};
use platform::Dependencies;
use ports::Observation;
use records::Entry;
use runs::Settlement;
use store::{AuditEntry, Kind};
use work_domain::runs::ReviewWork;

use crate::next_passes;

const REASON: &str = "AgentCore 콘솔에서 세션 종료를 확인했습니다.";

/// Code work that was cancelled while its round went on and no conductor could follow it, so its end is not confirmed. It
/// holds the one place of the installation, which other work waits for.
struct UnclearWork {
    work: Arc<ConductedWork>,
    project: String,
    /// The run as it was marked.
    marked: Object,
    waiting: String,
    /// When the scheduled pass that marked it came.
    first: i64,
}

impl Deref for UnclearWork {
    type Target = ConductedWork;

    fn deref(&self) -> &ConductedWork {
        &self.work
    }
}

impl UnclearWork {
    async fn new(test: &str) -> Option<UnclearWork> {
        let case = recorded().case(&format!("work whose end could not be confirmed > {test}"));
        let one_place = |all| Dependencies { concurrency: 1, ..all };
        let world = World::at(case.call("runs.advance", 0), one_place).await?;
        let work = ConductedWork::over(world, case).await;
        let dispatch = &work.dispatch;
        dispatch.conductors.end(&work.conductor);
        dispatch.conductors.lose_starts(true);
        dispatch.clock.pass(5_000).await;
        let first = work.cancel().await;
        dispatch.schedule(Schedule { start: first, passes: 1, ..Schedule::default() }).await;
        work.assert_marked().await;
        let marked = work.record().await;
        assert_holds(&marked, &[("cancelRequested", true.into())]);
        dispatch.conductors.lose_starts(false);
        dispatch.runner.observed.set(|_| Ok(Observation::Unknown));

        let project = marked.text("projectId");
        let (ctx, services) = (&dispatch.ctx, &dispatch.services);
        let input = Value::from(obj! { "title" => "Other", "body" => "Fix another word." });
        let other = services.requests.create(ctx, "admin", &project, &input, None).await.expect("a request").value;
        let (analysis, other) = (TaskKind::Analysis, Some(&*other.id));
        let waiting = services.runs.enqueue(ctx, "admin", &project, analysis, other, ReviewWork::default()).await;
        let waiting = waiting.expect("the work of the request").value.id;
        Some(UnclearWork { work, project, marked, waiting, first })
    }

    /// Runs the scheduled passes of the next minutes.
    async fn passes(&self, passes: usize) {
        let schedule = next_passes(&self.dispatch, self.first, passes);
        self.dispatch.schedule(schedule).await.assert_handed_over();
    }

    /// Lets each read of the work's execution show this from now on.
    fn show(&self, shows: Observation) {
        self.dispatch.runner.observed.set(move |_| Ok(shows));
    }

    /// Asks for the work of the change again, and answers the run that is it.
    async fn ask_again(&self) -> String {
        let (dispatch, request) = (&self.dispatch, self.marked.text("requestId"));
        let runs = &dispatch.services.runs;
        let (change, request) = (TaskKind::Change, Some(&*request));
        let asked = runs.enqueue(&dispatch.ctx, "admin", &self.project, change, request, ReviewWork::default());
        asked.await.expect("the work of the change").value.id
    }

    async fn settle(&self, actor_id: &str, revision: f64) -> base::Result<Entry<cstore::Run>> {
        let settlement = Settlement { revision, reason: REASON.to_owned() };
        let dispatch = &self.dispatch;
        dispatch.services.runs.settle_end(&dispatch.ctx, actor_id, &self.project, &self.run, &settlement).await
    }

    fn marked_revision(&self) -> f64 {
        self.marked.number("revision").expect("the run's revision")
    }

    /// Fails unless the settlement is refused with the code and changes nothing.
    async fn assert_refused(&self, actor_id: &str, revision: f64, code: Code) {
        let refused = self.settle(actor_id, revision).await.expect_err("the settlement was admitted");
        assert_eq!(code_of(&refused), code);
        assert_eq!(self.record().await, self.marked);
        assert_eq!(self.audited("run.end_settled").await, []);
    }

    /// The project's audited actions of the name.
    async fn audited(&self, action: &str) -> Vec<AuditEntry> {
        let history = self.dispatch.store.recent_history(&self.dispatch.ctx, &self.project, 50).await;
        history.expect("the project's history").into_iter().filter(|entry| entry.action == action).collect()
    }

    async fn assert_waiting(&self, status: &str) {
        let waiting = self.dispatch.record(Kind::Runs, &self.waiting).await;
        assert_holds(&waiting, &[("status", status.into())]);
    }

    /// Makes a user of the installation a member of the project.
    async fn add_member(&self, id: &str, role: Role) {
        let (dispatch, now) = (&self.dispatch, self.dispatch.clock.now());
        let user = obj! {
            "id" => id, "projectId" => "installation", "revision" => 0, "createdAt" => now, "updatedAt" => now,
            "name" => id, "operator" => false, "enabled" => true,
        };
        dispatch.put(Kind::Users, user).await;
        let projects = &dispatch.services.projects;
        let added = projects.member(&dispatch.ctx, "admin", &self.project, id, Some(role), None).await;
        added.expect("a new member");
    }
}

#[test]
fn it_is_read_again_at_every_tick_and_gives_its_place_to_waiting_work_once_its_end_shows() {
    on_paused_clock(async || {
        let test = "is read again at every tick and gives its place to waiting work once its end shows";
        let Some(unclear) = UnclearWork::new(test).await else { return };
        let reads = Arc::new(AtomicUsize::new(0));
        let (counted, run) = (reads.clone(), unclear.run.clone());
        unclear.dispatch.runner.observed.set(move |asked| {
            assert_eq!(asked, run);
            counted.fetch_add(1, Ordering::Relaxed);
            Ok(Observation::Unknown)
        });
        unclear.passes(3).await;
        assert_eq!(reads.load(Ordering::Relaxed), 3);
        // While no read tells, it keeps the place and the change.
        assert_holds(&unclear.record().await, &[("status", "unknown".into())]);
        unclear.assert_waiting("queued").await;
        assert_eq!(unclear.ask_again().await, unclear.run);

        unclear.show(Observation::Ended);
        unclear.passes(1).await;
        let ended = [
            ("status", "cancelled".into()),
            ("stage", "cancelled".into()),
            ("rounds", 1.into()),
            ("activeSince", Value::Null),
            ("activeMs", at(&unclear.marked, "activeMs").clone()),
            ("settlement", Value::Null),
        ];
        assert_holds(&unclear.record().await, &ended);
        assert_eq!(unclear.audited("run.end_confirmed").await.len(), 1);
        unclear.assert_waiting("running").await;
        // The reads started, followed and ended nothing.
        unclear.assert_nothing_else();
        assert!(unclear.dispatch.runner.attached().is_empty());
        assert!(unclear.dispatch.runner.is_running(&unclear.execution));
    });
}

#[test]
fn only_an_administrator_of_the_project_settles_it_after_one_more_read_that_does_not_show_it_running() {
    on_paused_clock(async || {
        let test = "is settled as ended only by a current administrator, after one more read";
        let Some(unclear) = UnclearWork::new(test).await else { return };
        let revision = unclear.marked_revision();
        for (member, role) in [("viewer", Role::Viewer), ("contributor", Role::Contributor)] {
            unclear.add_member(member, role).await;
            unclear.assert_refused(member, revision, Code::Forbidden).await;
        }
        unclear.assert_refused("admin", 1.0, Code::Conflict).await;
        unclear.show(Observation::Running);
        unclear.assert_refused("admin", revision, Code::Conflict).await;

        unclear.show(Observation::Unknown);
        let settled_at = unclear.dispatch.clock.now();
        let settled = unclear.settle("admin", revision).await.expect("the settlement");
        let ended = [
            ("status", "cancelled".into()),
            ("stage", "cancelled".into()),
            ("settlement.actorId", "admin".into()),
            ("settlement.at", settled_at.into()),
            ("settlement.reason", REASON.into()),
        ];
        assert_holds(settled.object(), &ended);
        let [audited] = &*unclear.audited("run.end_settled").await else { panic!("one audited settlement") };
        assert_eq!((&*audited.actor_id, &*audited.target_id, audited.at), ("admin", &*unclear.run, settled_at));

        // Its place and its change are free.
        unclear.passes(1).await;
        unclear.assert_waiting("running").await;
        assert_ne!(unclear.ask_again().await, unclear.run);
        let again = unclear.settle("admin", settled.value.revision).await.expect_err("it was settled twice");
        assert_eq!(code_of(&again).status(), 409);
        unclear.assert_nothing_else();
    });
}

#[test]
fn it_is_not_settled_while_the_read_before_the_settlement_fails() {
    on_paused_clock(async || {
        let test = "is not settled while the read right before the settlement fails, and nothing changes";
        let Some(unclear) = UnclearWork::new(test).await else { return };
        let revision = unclear.marked_revision();
        unclear.dispatch.runner.observed.set(|_| Err(Error::msg("the runtime could not be read")));
        unclear.assert_refused("admin", revision, Code::ProviderUnavailable).await;
        unclear.show(Observation::Unknown);
        let settled = unclear.settle("admin", revision).await.expect("the settlement");
        assert_eq!(text_at(settled.object(), "status"), "cancelled");
    });
}
