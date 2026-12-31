//! The control jobs, over records that recorded tests of them began with.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use automation::ValidationStep;
use base::Result;
use control::{Admission, JobActions, Jobs};
use control_testkit::{Case, Gate, Hook, Repository, World, assert_holds, on_paused_clock, recorded, text_at};
use cstore::{ControlAction, ControlJob, Role, TaskKind, User};
use ctx::{Ctx, Settled};
use domain::{Code, code_of, fail};
use futures::future::{join_all, try_join_all};
use jsjson::{Object, Raw, Value, obj};
use platform::{Dependencies, StateStore};
use routes::Deferral;
use services::Services;
use store::{Boxed, Kind, Transactions};
use work_domain::runs::ReviewWork;

/// The canonical store, whose lists and transactions a test may observe, delay or refuse.
struct Watched {
    store: Arc<dyn StateStore>,
    hooks: Hooks,
}

#[derive(Clone, Default)]
struct Hooks {
    /// Runs once a list read its rows, before they are answered.
    listed: Arc<Hook<Kind, ()>>,
    /// Runs before a transaction begins; an error fails it.
    changing: Arc<Hook<(), ()>>,
}

#[async_trait]
impl StateStore for Watched {
    fn inner(&self) -> &dyn StateStore {
        &*self.store
    }

    async fn list(&self, ctx: &Ctx, kind: Kind, project: Option<&str>) -> Result<Vec<Raw>> {
        let rows = self.store.list(ctx, kind, project).await?;
        if let Some(listed) = self.hooks.listed.asked(|| kind) {
            listed.await?;
        }
        Ok(rows)
    }
}

impl Transactions for Watched {
    fn atomic_dyn<'a>(
        &'a self,
        ctx: &'a Ctx,
        operation: &'a (dyn Fn(Ctx) -> Boxed<'a, Result<()>> + Send + Sync),
    ) -> Boxed<'a, Result<()>> {
        Box::pin(async move {
            if let Some(changing) = self.hooks.changing.asked(|| ()) {
                changing.await?;
            }
            self.store.atomic_dyn(ctx, operation).await
        })
    }
}

/// The operations of the services, which it notes. A poll that waits at a gate answers its count without polling.
struct Actions {
    services: Arc<Services>,
    performed: Mutex<Vec<(ControlAction, String)>>,
    poll: Option<(Gate, f64)>,
}

impl Actions {
    /// What was performed: each action and its target, in order.
    fn performed(&self) -> Vec<(ControlAction, String)> {
        self.performed.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

#[async_trait]
impl JobActions for Actions {
    async fn perform(&self, ctx: &Ctx, actor: &User, job: &ControlJob, step: &ValidationStep) -> Result<Value> {
        let noted = (job.action, job.target_id.clone());
        self.performed.lock().unwrap_or_else(PoisonError::into_inner).push(noted);
        if let Some((gate, count)) = self.poll.as_ref().filter(|_| job.action == ControlAction::EventsPoll) {
            gate.passed().await;
            return Ok(obj! { "count" => *count }.into());
        }
        self.services.perform(ctx, actor, job, step).await
    }
}

/// A recorded test's world, and what its first call asked for: a job of this actor on this target.
struct Setup {
    world: World,
    hooks: Hooks,
    actor: String,
    project: String,
    target: String,
    revision: Option<f64>,
    example_ids: Vec<String>,
}

impl Setup {
    async fn new(test: &str) -> Option<Setup> {
        let case: &Case = recorded().case(test);
        let hooks = Hooks::default();
        let watched = |all: Dependencies| {
            let store = Arc::new(Watched { store: all.store.clone(), hooks: hooks.clone() });
            Dependencies { store, ..all }
        };
        let world = World::at(&case.calls[0], watched).await?;
        let asked = case.calls[0].args.as_array().expect("the call's arguments");
        let text = |at: usize| asked[at].as_js().expect("a text").to_string();
        let examples = asked.get(5).and_then(Value::as_array).unwrap_or_default();
        Some(Setup {
            actor: text(0),
            project: text(1),
            target: text(3),
            revision: asked.get(4).and_then(Value::as_number),
            example_ids: examples.iter().map(|id| id.as_js().expect("an id").to_string()).collect(),
            world,
            hooks,
        })
    }

    /// Jobs of a new process, whose operations are noted.
    fn jobs(&self) -> (Arc<Jobs>, Arc<Actions>) {
        self.jobs_with(None)
    }

    /// Jobs of a new process whose polls wait at the gate and then answer the count.
    fn jobs_polling(&self, gate: &Gate, count: f64) -> (Arc<Jobs>, Arc<Actions>) {
        self.jobs_with(Some((gate.clone(), count)))
    }

    fn jobs_with(&self, poll: Option<(Gate, f64)>) -> (Arc<Jobs>, Arc<Actions>) {
        let services = self.world.services.clone();
        let context = services.context.clone();
        let actions = Arc::new(Actions { services, performed: Mutex::default(), poll });
        (Jobs::with_actions(context, actions.clone()), actions)
    }

    /// Asks for the action on the target as the recorded call did, and answers the job's id.
    async fn ask(&self, action: ControlAction) -> String {
        let (revision, example_ids) = (self.revision, self.example_ids.clone());
        let work = Deferral { action, target_id: &self.target, revision, example_ids };
        self.world.enqueue(&self.actor, &self.project, work).await.unwrap().id
    }

    async fn tick(&self, jobs: &Arc<Jobs>) {
        jobs.tick(&self.world.ctx, Admission::All).await.unwrap();
    }

    /// Ticks once and lets the jobs it admits end.
    async fn run(&self, jobs: &Arc<Jobs>) {
        self.tick(jobs).await;
        jobs.idle().await.unwrap();
    }

    async fn job(&self, id: &str) -> Object {
        self.world.record(Kind::ControlJobs, id).await
    }

    /// How many jobs are in each state: queued, running, completed.
    async fn states(&self) -> [usize; 3] {
        let jobs = self.world.list(Kind::ControlJobs).await;
        ["queued", "running", "completed"]
            .map(|state| jobs.iter().filter(|job| text_at(job, "state") == state).count())
    }

    /// Lets every task go on until it waits for something else than the store.
    async fn settle(&self) {
        self.world.clock.pass(1).await;
    }
}

#[track_caller]
fn assert_fails<T>(result: Result<T>, code: Code) {
    assert_eq!(result.err().map(|error| code_of(&error)), Some(code));
}

#[test]
fn intents_recorded_at_once_are_one_job_which_polls_the_tracker() {
    on_paused_clock(async || {
        let test = "deduplicates concurrent enqueue requests and completes the actual event polling operation";
        let Some(setup) = Setup::new(test).await else { return };
        let ids = join_all((0..5).map(|_| setup.ask(ControlAction::EventsPoll))).await;
        assert!(ids.iter().all(|id| *id == ids[0]), "{ids:?}");
        assert_eq!(setup.world.list(Kind::ControlJobs).await.len(), 1);
        let (jobs, _) = setup.jobs();
        setup.run(&jobs).await;
        let result = obj! { "count" => 0 };
        let ended = [("state", "completed".into()), ("result", result.into()), ("error", Value::Null)];
        assert_holds(&setup.job(&ids[0]).await, &ended);
        assert_eq!(setup.world.tracker.polls().len(), 1);
    });
}

#[test]
fn an_intent_without_a_valid_reviewed_revision_is_not_recorded() {
    on_paused_clock(async || {
        for (name, revision) in [("null", None), ("0", Some(0.0)), ("-1", Some(-1.0)), ("1.5", Some(1.5))] {
            let test = format!("rejects missing or invalid reviewed revision {name} before recording intent");
            let Some(setup) = Setup::new(&test).await else { return };
            let work = Deferral { revision, ..Deferral::new(ControlAction::BaselineAdopt, &setup.target) };
            let asked = setup.world.enqueue(&setup.actor, &setup.project, work).await;
            assert_fails(asked, Code::InvalidInput);
            assert!(setup.world.list(Kind::ControlJobs).await.is_empty());
        }
    });
}

#[test]
fn an_intent_for_a_target_of_another_project_is_not_recorded() {
    on_paused_clock(async || {
        let Some(setup) = Setup::new("rejects unknown actions and targets from another project").await else {
            return;
        };
        let other = setup.world.one(Kind::Projects, |project| text_at(project, "name") == "Other").await;
        let other = text_at(&other, "id");
        let world = &setup.world;
        let asked = world.ask(&setup.actor, &other, ControlAction::EventsPoll, &setup.target);
        assert_fails(asked.await, Code::NotFound);
        assert!(world.list(Kind::ControlJobs).await.is_empty());
    });
}

#[test]
fn the_reviewed_revision_is_checked_again_before_the_operation() {
    on_paused_clock(async || {
        let test = "rechecks the reviewed revision before calling a deferred service";
        let Some(setup) = Setup::new(test).await else { return };
        let id = setup.ask(ControlAction::BaselineAdopt).await;
        let changed = |baseline: &mut Object| {
            baseline.set("summary", "Changed review");
        };
        setup.world.edit(Kind::Baselines, &setup.target, changed).await;
        let (jobs, actions) = setup.jobs();
        setup.run(&jobs).await;
        let failed = [("state", "failed".into()), ("error", "conflict".into()), ("result", Value::Null)];
        assert_holds(&setup.job(&id).await, &failed);
        assert!(actions.performed().is_empty());
        let project = setup.world.record(Kind::Projects, &setup.project).await;
        assert_holds(&project, &[("baselineId", Value::Null)]);
    });
}

#[test]
fn a_job_whose_actor_lost_the_standing_is_not_run() {
    on_paused_clock(async || {
        for (change, code) in
            [("revoked", "forbidden"), ("downgraded", "forbidden"), ("disabled", "unauthenticated")]
        {
            let test = format!("does not dispatch when the queued actor is {change}");
            let Some(setup) = Setup::new(&test).await else { return };
            let world = &setup.world;
            let before = world.record(Kind::EventConnections, &setup.target).await;
            let id = setup.ask(ControlAction::EventsPoll).await;
            if change == "disabled" {
                let disabled = |user: &mut Object| {
                    user.set("enabled", false);
                };
                world.edit(Kind::Users, &setup.actor, disabled).await;
            } else {
                let is_admin = |membership: &Object| {
                    text_at(membership, "projectId") == setup.project
                        && text_at(membership, "role") == "admin"
                        && text_at(membership, "userId") != setup.actor
                };
                let admin = text_at(&world.one(Kind::Memberships, is_admin).await, "userId");
                let role = (change == "downgraded").then_some(Role::Viewer);
                let projects = &world.services.projects;
                let membership = projects.member(&world.ctx, &admin, &setup.project, &setup.actor, role, None);
                membership.await.unwrap();
            }
            let (jobs, actions) = setup.jobs();
            setup.run(&jobs).await;
            assert_holds(&setup.job(&id).await, &[("state", "failed".into()), ("error", code.into())]);
            assert!(actions.performed().is_empty());
            assert_eq!(world.record(Kind::EventConnections, &setup.target).await, before);
        }
    });
}

#[test]
fn a_contributor_validates_a_rubric_of_a_paused_project_with_the_examples_chosen_then() {
    on_paused_clock(async || {
        let test = "preserves contributor policy validation while paused and freezes the selected example IDs";
        let Some(setup) = Setup::new(test).await else { return };
        let world = &setup.world;
        let is_paused = async || {
            assert_holds(&world.record(Kind::Projects, &setup.project).await, &[("status", "paused".into())]);
        };
        is_paused().await;
        let id = setup.ask(ControlAction::PolicyValidate).await;
        let (jobs, _) = setup.jobs();
        setup.run(&jobs).await;
        let examples = Value::from(setup.example_ids.clone());
        let ended = [("state", "completed".into()), ("error", Value::Null), ("exampleIds", examples)];
        assert_holds(&setup.job(&id).await, &ended);
        // The runner answers no review, so each case is judged unfinished.
        let policy = world.record(Kind::Policies, &setup.target).await;
        let rows = policy.array("validation").expect("the validation");
        let expected: Vec<_> = rows.iter().map(|row| text_at(row.as_object().unwrap(), "expected")).collect();
        assert_eq!(expected, ["medium", "high"]);
        is_paused().await;
    });
}

#[test]
fn an_ontology_is_adopted_at_the_revision_that_was_reviewed() {
    on_paused_clock(async || {
        let Some(setup) = Setup::new("dispatches ontology adoption with its exact reviewed revision").await else {
            return;
        };
        Repository::of(&setup.world);
        let id = setup.ask(ControlAction::OntologyAdopt).await;
        let (jobs, _) = setup.jobs();
        setup.run(&jobs).await;
        assert_holds(
            &setup.job(&id).await,
            &[
                ("state", "completed".into()),
                ("result.id", (&*setup.target).into()),
                ("result.status", "adopted".into()),
            ],
        );
        let ontology = setup.world.record(Kind::Ontologies, &setup.target).await;
        assert_holds(&ontology, &[("status", "adopted".into())]);
    });
}

#[test]
fn ticks_at_once_share_one_that_admits_two_jobs() {
    on_paused_clock(async || {
        let test = "coalesces concurrent ticks and uses two local slots without duplicate dispatch";
        let Some(setup) = Setup::new(test).await else { return };
        let world = &setup.world;
        let mut ids = vec![setup.ask(ControlAction::EventsPoll).await];
        for scope in ["two", "three"] {
            let connection = obj! {
                "provider" => "github", "origin" => "https://api.github.com", "scope" => scope,
                "token" => "fixture-event-secret",
            };
            let intake = &world.services.intake;
            let created =
                intake.create(&world.ctx, &setup.actor, &setup.project, &connection.into()).await.unwrap();
            let asked = world.ask(&setup.actor, &setup.project, ControlAction::EventsPoll, &created.value.id).await;
            ids.push(asked.unwrap().id);
        }
        let gate = Gate::closed();
        let (jobs, actions) = setup.jobs_polling(&gate, 1.0);
        try_join_all((0..3).map(|_| jobs.tick(&world.ctx, Admission::All))).await.unwrap();
        setup.settle().await;
        assert_eq!((actions.performed().len(), setup.states().await), (2, [1, 2, 0]));
        // A tick while both places are taken admits nothing.
        setup.tick(&jobs).await;
        setup.settle().await;
        assert_eq!((actions.performed().len(), setup.states().await), (2, [1, 2, 0]));
        assert!(world.runner.started().is_empty());
        gate.open();
        jobs.idle().await.unwrap();
        assert_eq!(setup.states().await, [1, 0, 2]);
        setup.run(&jobs).await;
        assert_eq!(setup.states().await, [0, 0, 3]);
        let mut polled: Vec<_> = actions.performed().into_iter().map(|(_, target)| target).collect();
        polled.sort();
        polled.dedup();
        assert_eq!((polled.len(), actions.performed().len()), (3, 3));
    });
}

#[test]
fn an_unclear_publication_is_never_made_again_and_is_read_back_on_request_while_paused() {
    on_paused_clock(async || {
        let test = "does not automatically retry an uncertain publication and permits explicit read reconciliation \
                    while paused";
        let Some(setup) = Setup::new(test).await else { return };
        let (world, repository) = (&setup.world, Repository::of(&setup.world));
        repository.lose_answers(true);
        let first = setup.ask(ControlAction::RunPublish).await;
        let (jobs, _) = setup.jobs();
        setup.run(&jobs).await;
        let unknown = [("state", "unknown".into()), ("error", "outcome_unknown".into())];
        assert_holds(&setup.job(&first).await, &unknown);
        jobs.recover(&world.ctx).await.unwrap();
        setup.run(&jobs).await;
        assert_eq!(repository.publications(), 1);

        let revision = world.record(Kind::Projects, &setup.project).await.number("revision");
        let paused = obj! { "revision" => revision.unwrap(), "status" => "paused" }.into();
        world.services.projects.change(&world.ctx, &setup.actor, &setup.project, &paused).await.unwrap();
        repository.lose_answers(false);
        let second = setup.ask(ControlAction::RunPublish).await;
        assert_ne!(first, second);
        setup.run(&jobs).await;
        assert_holds(&setup.job(&second).await, &[("error", Value::Null), ("state", "completed".into())]);
        assert_eq!(repository.publications(), 1);
    });
}

/// Records the job as another process ran it.
async fn left_running(setup: &Setup, id: &str) {
    let running = |job: &mut Object| {
        job.set("state", "running");
        job.set("startedAt", 123);
    };
    setup.world.edit(Kind::ControlJobs, id, running).await;
}

#[test]
fn a_job_an_ended_process_left_is_unknown_and_never_run_again() {
    on_paused_clock(async || {
        let test = "marks interrupted running jobs unknown once and never reruns them on restart";
        let Some(setup) = Setup::new(test).await else { return };
        let id = setup.ask(ControlAction::EventsPoll).await;
        left_running(&setup, &id).await;
        let (jobs, actions) = setup.jobs();
        jobs.recover(&setup.world.ctx).await.unwrap();
        let recovered = setup.job(&id).await;
        assert_holds(
            &recovered,
            &[
                ("state", "unknown".into()),
                ("error", "outcome_unknown".into()),
                ("result", Value::Null),
                ("completedAt", Value::Null),
                ("startedAt", 123.into()),
            ],
        );
        jobs.recover(&setup.world.ctx).await.unwrap();
        setup.run(&jobs).await;
        assert_eq!(setup.job(&id).await, recovered);
        assert!(actions.performed().is_empty());
    });
}

#[test]
fn recovery_keeps_a_result_that_lands_after_it_listed_the_jobs() {
    on_paused_clock(async || {
        let Some(setup) = Setup::new("does not overwrite a result that commits after the recovery scan").await
        else {
            return;
        };
        let setup = Arc::new(setup);
        let id = setup.ask(ControlAction::EventsPoll).await;
        left_running(&setup, &id).await;
        let lands = {
            let (setup, id) = (setup.clone(), id.clone());
            move |kind| {
                let (setup, id) = (setup.clone(), id.clone());
                async move {
                    if kind == Kind::ControlJobs {
                        setup.hooks.listed.clear();
                        let completed = |job: &mut Object| {
                            job.set("state", "completed");
                            job.set("result", obj! { "count" => 7 });
                            job.set("completedAt", 123);
                        };
                        setup.world.edit(Kind::ControlJobs, &id, completed).await;
                    }
                    Ok(())
                }
            }
        };
        setup.hooks.listed.wait(lands);
        let (jobs, _) = setup.jobs();
        jobs.recover(&setup.world.ctx).await.unwrap();
        let count = obj! { "count" => 7 };
        let ended = [("state", "completed".into()), ("result", count.into()), ("completedAt", 123.into())];
        assert_holds(&setup.job(&id).await, &ended);
    });
}

#[test]
fn a_result_the_store_refuses_fails_the_next_tick_and_leaves_the_job_running() {
    on_paused_clock(async || {
        let test =
            "observes a fenced result-write rejection and exposes it on the next tick without losing running state";
        let Some(setup) = Setup::new(test).await else { return };
        let (world, gate) = (&setup.world, Gate::closed());
        let (jobs, actions) = setup.jobs_polling(&gate, 1.0);
        let id = setup.ask(ControlAction::EventsPoll).await;
        setup.tick(&jobs).await;
        setup.settle().await;
        assert_eq!(actions.performed().len(), 1);
        setup.hooks.changing.set(|()| fail(Code::NotReady));
        gate.open();
        assert_fails(jobs.idle().await, Code::NotReady);
        assert_fails(jobs.tick(&world.ctx, Admission::All).await, Code::NotReady);
        let running = [("state", "running".into()), ("result", Value::Null), ("completedAt", Value::Null)];
        assert_holds(&setup.job(&id).await, &running);
        assert_fails(jobs.close(&world.ctx, Duration::from_millis(20)).await, Code::NotReady);
        setup.hooks.changing.clear();
        let (next, _) = setup.jobs();
        next.recover(&world.ctx).await.unwrap();
        assert_holds(&setup.job(&id).await, &[("state", "unknown".into())]);
        assert_eq!(actions.performed().len(), 1);
    });
}

#[test]
fn work_that_ends_within_the_grace_is_recorded_while_the_process_closes() {
    on_paused_clock(async || {
        let Some(setup) = Setup::new("lets settled work finish during shutdown and rejects further enqueue").await
        else {
            return;
        };
        let (ctx, gate) = (setup.world.ctx.clone(), Gate::closed());
        let (jobs, actions) = setup.jobs_polling(&gate, 2.0);
        let id = setup.ask(ControlAction::EventsPoll).await;
        setup.tick(&jobs).await;
        setup.settle().await;
        let closing = Settled::spawn({
            let (jobs, ctx) = (jobs.clone(), ctx.clone());
            async move { jobs.close(&ctx, Duration::from_secs(1)).await }
        });
        setup.settle().await;
        assert_holds(&setup.job(&id).await, &[("state", "running".into())]);
        gate.open();
        closing.join().await.unwrap();
        let count = obj! { "count" => 2 };
        assert_holds(&setup.job(&id).await, &[("state", "completed".into()), ("result", count.into())]);
        // The closed process runs nothing more.
        let another = setup.ask(ControlAction::EventsPoll).await;
        setup.tick(&jobs).await;
        assert_holds(&setup.job(&another).await, &[("state", "queued".into())]);
        assert_eq!(actions.performed().len(), 1);
    });
}

#[test]
fn work_that_outlasts_the_grace_is_unknown_whatever_it_answers_later() {
    on_paused_clock(async || {
        let test = "times out hung work, records uncertainty and ignores its late successful result";
        let Some(setup) = Setup::new(test).await else { return };
        let (ctx, gate) = (&setup.world.ctx, Gate::closed());
        let (jobs, actions) = setup.jobs_polling(&gate, 99.0);
        let id = setup.ask(ControlAction::EventsPoll).await;
        setup.tick(&jobs).await;
        setup.settle().await;
        assert_fails(jobs.close(ctx, Duration::from_millis(20)).await, Code::OutcomeUnknown);
        // The grace is over, so the record of it goes on past the close.
        setup.settle().await;
        let unknown = [("state", "unknown".into()), ("result", Value::Null), ("completedAt", Value::Null)];
        assert_holds(&setup.job(&id).await, &unknown);
        gate.open();
        jobs.idle().await.unwrap();
        assert!(jobs.is_quiet());
        assert_holds(&setup.job(&id).await, &unknown);
        setup.tick(&jobs).await;
        assert_eq!(actions.performed().len(), 1);
    });
}

#[test]
fn a_tick_whose_list_comes_after_the_close_admits_nothing() {
    on_paused_clock(async || {
        let Some(setup) = Setup::new("does not dispatch a queue scan that completes after close").await else {
            return;
        };
        let (ctx, gate) = (setup.world.ctx.clone(), Gate::closed());
        let id = setup.ask(ControlAction::EventsPoll).await;
        let listed = gate.clone();
        setup.hooks.listed.wait(move |_| {
            let gate = listed.clone();
            async move {
                gate.passed().await;
                Ok(())
            }
        });
        let (jobs, actions) = setup.jobs();
        let ticking = Settled::spawn({
            let (jobs, ctx) = (jobs.clone(), ctx.clone());
            async move { jobs.tick(&ctx, Admission::All).await }
        });
        setup.settle().await;
        assert_fails(jobs.close(&ctx, Duration::from_millis(10)).await, Code::OutcomeUnknown);
        gate.open();
        ticking.join().await.unwrap();
        assert_holds(&setup.job(&id).await, &[("state", "queued".into())]);
        assert!(actions.performed().is_empty());
    });
}

#[test]
fn the_close_does_not_wait_for_a_store_that_records_the_unknown_outcome_late() {
    on_paused_clock(async || {
        let test = "bounds shutdown even when uncertainty persistence waits, and handles its later rejection";
        let Some(setup) = Setup::new(test).await else { return };
        let (ctx, polling, storing) = (&setup.world.ctx, Gate::closed(), Gate::closed());
        let (jobs, _) = setup.jobs_polling(&polling, 1.0);
        let id = setup.ask(ControlAction::EventsPoll).await;
        setup.tick(&jobs).await;
        setup.settle().await;
        let refuses = storing.clone();
        setup.hooks.changing.wait(move |()| {
            let storing = refuses.clone();
            async move {
                storing.passed().await;
                fail(Code::NotReady)
            }
        });
        let began = setup.world.clock.now();
        assert_fails(jobs.close(ctx, Duration::from_millis(10)).await, Code::OutcomeUnknown);
        assert_eq!(setup.world.clock.now() - began, 10);
        storing.open();
        setup.settle().await;
        setup.hooks.changing.clear();
        assert_holds(&setup.job(&id).await, &[("state", "running".into())]);
        assert_fails(jobs.tick(ctx, Admission::All).await, Code::NotReady);
        polling.open();
        assert_fails(jobs.idle().await, Code::NotReady);
        let (next, _) = setup.jobs();
        next.recover(ctx).await.unwrap();
        assert_holds(&setup.job(&id).await, &[("state", "unknown".into())]);
    });
}

#[test]
fn a_run_whose_end_the_store_refuses_stops_admission_and_keeps_what_recovery_needs() {
    on_paused_clock(async || {
        // Any project will do.
        let test = "deduplicates concurrent enqueue requests and completes the actual event polling operation";
        let Some(setup) = Setup::new(test).await else { return };
        let (world, gate) = (&setup.world, Gate::closed());
        Repository::of(world);
        let (runner, ends) = (world.runner.clone(), gate.clone());
        world.runner.performed.wait(move |work| {
            // Nothing of a run that one process executes is left for another to follow.
            runner.forget(&work.work_id);
            let ends = ends.clone();
            async move {
                ends.passed().await;
                fail(Code::NotReady)
            }
        });
        let runs = &world.services.runs;
        let asked =
            runs.enqueue(&world.ctx, &setup.actor, &setup.project, TaskKind::Baseline, None, ReviewWork::default());
        let id = asked.await.unwrap().value.id;
        runs.tick(&world.ctx).await.unwrap();
        setup.settle().await;
        assert_eq!(world.runner.started().len(), 1);
        setup.hooks.changing.set(|()| fail(Code::NotReady));
        gate.open();
        setup.settle().await;
        // The refusal shows before anyone waits for the run.
        assert_fails(runs.tick(&world.ctx).await, Code::NotReady);
        assert_fails(runs.idle(&world.ctx).await, Code::NotReady);
        let run = world.record(Kind::Runs, &id).await;
        assert_holds(&run, &[("status", "running".into())]);
        assert!(run.number("activeSince").is_some(), "{run:?}");
        setup.hooks.changing.clear();
        world.another().services.runs.recover(&world.ctx).await.unwrap();
        assert_holds(&world.record(Kind::Runs, &id).await, &[("status", "awaiting_user".into())]);
    });
}
