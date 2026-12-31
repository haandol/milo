//! The recorded calls of landing and of the pull request tasks in `testdata/typescript-landing.json.gz`, and the services
//! they are made on again.

use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use async_trait::async_trait;
use base::Result;
use cstore::{Project, Pull, RemotePull, Run, RunKind, User};
use ctx::Ctx;
use delivery::{Delivery, DeliveryObserver};
use jsjson::{Object, Value, arr, obj, to_value};
use landing::{Landing, PullReviewInputs, PullTasks};
use platform::Dependencies;
use ports::Lifecycle;
use projects::DecisionApprovals;
use pull_tasks::{PullTaskExecutor, PullTaskOutcome, PullTaskQueue};
use records::{Entry, listed, required};
use replaytest::ports::{Answer, Call, Case, Fixture, Hooks, Rules, World};
use runs::{ExecutionEnd, RunFollower, Runs};
use serde::Serialize;
use serde::de::DeserializeOwned;
use store::Kind;

pub static FIXTURE: LazyLock<Fixture> = LazyLock::new(|| {
    let rules = Rules {
        kinds: &[
            Kind::Users,
            Kind::Memberships,
            Kind::Reviewers,
            Kind::Projects,
            Kind::Profiles,
            Kind::Baselines,
            Kind::Ontologies,
            Kind::Requests,
            Kind::Decisions,
            Kind::Runs,
            Kind::Pulls,
            Kind::Policies,
            Kind::Operations,
            Kind::Reviews,
            Kind::Evolutions,
            Kind::TicketStatuses,
            Kind::TicketReviews,
            Kind::EventConnections,
        ],
        created: &[Kind::Pulls, Kind::Operations, Kind::Runs],
        own_actions: Some(&[
            "external.admitted",
            "publication.recorded",
            "pull.integrated",
            "pull.ci_repaired",
            "pull.ci_rerun",
            "run.queued",
        ]),
        configure: |dependencies| Dependencies {
            decision_basis: Some(Arc::new(requests::relevant_decision_basis)),
            ..dependencies
        },
        asked: |_, input| input,
    };
    Fixture::read(include_bytes!("../../testdata/typescript-landing.json.gz"), rules)
});

/// Landing and the pull request tasks over a world, with hooks that note their calls in the world.
pub struct Services<'a> {
    pub world: &'a World,
    pub delivery: Arc<Delivery>,
    pub landing: Landing,
    tasks: PullTasks,
    observer: Arc<Observer>,
}

impl Services<'_> {
    pub fn of<'a>(world: &'a World, case: &Case) -> Services<'a> {
        Services::with_queue(world, case, |admission| admission)
    }

    /// The services with what `queue` makes of the runs' own queue.
    pub fn with_queue<'a>(
        world: &'a World,
        case: &Case,
        queue: impl FnOnce(Arc<dyn PullTaskQueue>) -> Arc<dyn PullTaskQueue>,
    ) -> Services<'a> {
        let context = &world.context;
        let approvals = Arc::new(DecisionApprovals::new(context.clone()));
        let runs = Runs::new(context.clone(), approvals.clone());
        let delivery = Arc::new(Delivery::new(context.clone(), approvals, runs.clone()));
        let observer = Arc::new(Observer { hooks: world.hooks.clone(), flaky: Mutex::default() });
        delivery.observe(Arc::downgrade(&observer) as _);
        runs.follow(Arc::downgrade(&observer) as _);
        let inputs = ReviewInputs { recorded: case.hooks.clone(), hooks: world.hooks.clone() };
        Services {
            world,
            delivery: delivery.clone(),
            landing: Landing::new(context.clone(), delivery, queue(runs.clone()), runs),
            tasks: PullTasks::new(context.clone(), Arc::new(inputs)),
            observer,
        }
    }

    /// Makes the recorded call again.
    pub async fn call(&self, case: &Case) -> Result<Answer> {
        let ctx = &self.world.ctx;
        let args = &case.args;
        let actor = &self.world.user(&args.text("actor")).await;
        match &*case.call {
            "consider" => {
                self.landing.consider(ctx, actor, &read(args.member("project")), &recorded_pull(case)).await?;
            }
            "integrates" => {
                let project: Project = read(args.member("project"));
                let integrates = self.landing.integrates(ctx, &project, &recorded_pull(case).value).await?;
                return Ok(Answer::Value(integrates.into()));
            }
            "repaired" => self.landing.repaired(ctx, actor, &read(args.member("run"))).await?,
            "resolved" => self.landing.resolved(ctx, actor, &read(args.member("run"))).await?,
            "execute" => {
                let outcome = self.execute(&read(args.member("run"))).await?;
                return Ok(Answer::Value(outcome_object(&outcome).into()));
            }
            call => panic!("an unknown call {call}"),
        }
        Ok(Answer::Value(Value::Null))
    }

    pub async fn execute(&self, run: &Run) -> Result<PullTaskOutcome> {
        self.tasks.run(&self.world.ctx, run, &Lifecycle::default()).await
    }

    /// Makes a pass over the recorded call's pull request as the store holds it now.
    pub async fn consider(&self, case: &Case) -> Result<()> {
        let actor = self.world.user(&case.args.text("actor")).await;
        let project = read(case.args.member("project"));
        let pull = self.pull(&recorded_pull(case).value.id).await;
        self.landing.consider(&self.world.ctx, &actor, &project, &pull).await
    }

    pub async fn pull(&self, id: &str) -> Entry<Pull> {
        required(&self.world.ctx, &*self.world.context.store, id).await.expect("the pull request")
    }

    pub async fn runs(&self, kind: RunKind) -> Vec<Run> {
        let runs = listed::<Run>(&self.world.ctx, &*self.world.context.store, None).await.expect("the runs");
        runs.into_iter().map(|run| run.value).filter(|run| run.kind == kind).collect()
    }

    /// How many flaky CI records each read added that added any.
    pub fn flaky_added(&self) -> Vec<usize> {
        self.observer.flaky.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

/// The pull request the recorded call was made with.
pub fn recorded_pull(case: &Case) -> Entry<Pull> {
    let pull = case.args.object("pull").expect("the call's pull request");
    Entry::read(pull.to_json().into()).expect("a recorded pull request")
}

pub fn read<T: DeserializeOwned>(value: &Value) -> T {
    jsjson::from_value(value.clone()).expect("a recorded argument")
}

fn json(value: &impl Serialize) -> Value {
    to_value(value).expect("a contract value has a JSON form")
}

/// The task's answer with the members the recording has.
fn outcome_object(outcome: &PullTaskOutcome) -> Object {
    obj! {
        "checks" => json(&outcome.checks),
        "pullReview" => Value::or_undefined(outcome.pull_review.as_ref().map(json)),
        "changes" => Value::or_undefined(outcome.changes.as_ref().map(json)),
        "model" => Value::or_null(outcome.model.as_ref()),
        "toolVersion" => Value::or_null(outcome.tool_version.as_ref()),
        "usage" => Value::or_null(outcome.usage.as_ref().map(json)),
        "attempts" => Value::or_undefined(outcome.attempts.as_ref().map(json)),
    }
}

/// The provider's answer that the pull request shows no failure text for the named checks.
pub fn no_failure_text(remote: &RemotePull, names: &[&str]) -> Call {
    let input = arr![json(remote), names];
    Call { operation: "ciFailures".to_owned(), input, answer: arr![], ..Call::default() }
}

/// The review feature's inputs as recorded, each kind in its order.
struct ReviewInputs {
    recorded: Vec<Object>,
    hooks: Hooks,
}

impl ReviewInputs {
    /// Notes the question and answers what was recorded for the first of its kind that was not asked yet.
    fn answer(&self, hook: &str, args: Object) -> Value {
        let asked = self.hooks.all().iter().filter(|noted| noted.text("hook") == hook).count();
        self.hooks.note(hook, args);
        let recorded = self.recorded.iter().filter(|recorded| recorded.text("hook") == hook).nth(asked);
        recorded.map_or(Value::Null, |recorded| recorded.member("answer").clone())
    }
}

#[async_trait]
impl PullReviewInputs for ReviewInputs {
    async fn active_rubric(&self, _: &Ctx, project_id: &str) -> Result<Value> {
        let policy = self.answer("activeRubric", obj! { "projectId" => project_id });
        Ok(if policy.is_nullish() { Value::Null } else { policy.member("rubric").clone() })
    }

    async fn ontology(&self, _: &Ctx, project: &Project, remote: &RemotePull) -> Result<Value> {
        Ok(self.answer("ontology", obj! { "project" => &project.id, "remote" => json(remote) }))
    }
}

struct Observer {
    hooks: Hooks,
    flaky: Mutex<Vec<usize>>,
}

#[async_trait]
impl DeliveryObserver for Observer {
    async fn release_tier_label(&self, _: &Ctx, actor: &User, pull: &Entry<Pull>) -> Result<()> {
        self.hooks.note("releaseTierLabel", obj! { "actor" => &actor.id, "pull" => &pull.value.id });
        Ok(())
    }

    async fn merged(&self, _: &Ctx, pull: &Entry<Pull>, is_first: bool) -> Result<()> {
        self.hooks.note("onMerged", obj! { "pull" => &pull.value.id, "first" => is_first });
        Ok(())
    }

    fn run_ended(&self, run: &Entry<Run>) {
        self.hooks.note("onEnded", obj! { "run" => &run.value.id });
    }

    fn flaky_ci_added(&self, _: &Entry<Pull>, added: usize) {
        self.flaky.lock().unwrap_or_else(PoisonError::into_inner).push(added);
    }
}

impl RunFollower for Observer {
    fn execution_ended(&self, run: &Run, _: ExecutionEnd) {
        self.hooks.note("runs.onEnded", obj! { "run" => &run.id });
    }
}
