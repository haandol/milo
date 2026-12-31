//! The recorded calls, made again on the services.

use std::collections::{HashSet, VecDeque};
use std::sync::{Arc, Mutex, PoisonError};

use async_trait::async_trait;
use base::Result;
use cstore::{Document, Policy, ProjectReviewMode, Pull, ReviewRevision, TierValidationRow};
use ctx::Ctx;
use domain::Code;
use jsjson::{Object, Value, obj, to_value};
use records::{Entry, object};
use replaytest::ports::{Answer, Case, Hooks, World};
use serde::Deserialize;
use store::{Kind, Store, atomic};

use super::support::{Services, entry, read, round};
use crate::inputs::OntologyState;
use crate::{PolicyRef, ProgressRecorder, ValidationProgress, ValidationStep};

/// The rubric revision the recorded call is about.
pub fn policy(case: &Case) -> PolicyRef {
    PolicyRef {
        id: case.args.text("id"),
        project_id: case.args.text("projectId"),
        revision: case.args.number("revision").expect("the revision"),
    }
}

/// The texts of a recorded list.
pub fn texts(value: &Value) -> Vec<String> {
    read(value)
}

fn given<T: serde::de::DeserializeOwned>(value: &Value) -> Option<T> {
    (!value.is_nullish()).then(|| read(value))
}

fn record<T: Document>(entry: Entry<T>) -> Answer {
    Answer::Record(Kind::of::<T>(), entry.object().clone())
}

impl Services {
    /// Makes the recorded call again.
    pub async fn call(&self, world: &World, case: &Case) -> Result<Answer> {
        let automation = &*self.automation;
        let ctx = &world.ctx;
        let args = &case.args;
        let actor = &world.user(&args.text("actor")).await;
        let (project_id, id) = (&args.text("projectId"), &args.text("id"));
        let (input, revision) = (args.member("raw"), args.number("revision").unwrap_or_default());
        let pull = || entry::<Pull>(args.member("pull"));
        let project = || given(args.member("project"));
        let value = match &*case.call {
            "mark" => return automation.mark(ctx, actor, project_id, input).await.map(record),
            "counterexample" => {
                let pull_id = &args.text("pullId");
                return automation.counterexample(ctx, actor, project_id, pull_id, input).await.map(record);
            }
            "draft" => return automation.draft(ctx, actor, project_id, input).await.map(record),
            "views" => {
                let policies = args.array("policies").expect("the policies").iter().map(entry::<Policy>);
                automation.views(ctx, project_id, &policies.collect::<Vec<_>>()).await?.into_iter().collect()
            }
            "validate" => {
                let step = step(world, case).await;
                let ids = texts(args.member("exampleIds"));
                return automation.validate(ctx, actor, &policy(case), &ids, step.as_ref()).await.map(record);
            }
            "traceCollectedReview" => {
                automation.trace_collected_review(ctx, &round(args.member("round"))).await;
                Value::Null
            }
            "activate" => return automation.activate(ctx, actor, project_id, id, revision).await.map(record),
            "pause" => return automation.pause(ctx, actor, project_id, id, revision).await.map(record),
            "archive" => return automation.archive(ctx, actor, project_id, id, revision).await.map(record),
            "setReviewMode" => {
                let mode = ProjectReviewMode::parse(&args.text("mode")).expect("a review mode");
                return automation.set_review_mode(ctx, actor, project_id, mode, revision).await.map(record);
            }
            "withdrawAllDisallowed" => {
                automation.withdraw_all_disallowed(ctx, actor, project_id).await?;
                Value::Null
            }
            "afterPullTask" => {
                automation.after_pull_task(ctx, &read(args.member("run"))).await?;
                Value::Null
            }
            "isCurrent" => automation.is_current(ctx, &pull()).await?.into(),
            "classify" => return automation.classify(ctx, actor, project_id, id).await.map(record),
            "raise" => return automation.raise(ctx, actor, project_id, id, input).await.map(record),
            "withdraw" => return automation.withdraw(ctx, actor, project_id, id).await.map(record),
            "unheld" => {
                let delivered = given(args.member("delivered"));
                automation.unheld(ctx, &pull(), project().as_ref(), delivered.as_ref()).await?.into()
            }
            "unruled" => {
                let delivered = given(args.member("delivered"));
                automation.unruled(ctx, &pull(), project().as_ref(), delivered.as_ref()).await?.into()
            }
            "voided" => automation.voided(ctx, &pull().value, project().as_ref()).await?.into(),
            "withdrawVoided" => {
                automation.withdraw_voided(ctx, actor, project_id, id).await?;
                Value::Null
            }
            "reconciler" => match automation.reconciler(ctx, &pull().value).await? {
                Some(user) => object(&world.store.require(ctx, Kind::Users, &user.id).await?)?.into(),
                None => Value::Null,
            },
            "releaseTierLabel" => {
                automation.release_tier_label(ctx, actor, &pull().value).await?;
                Value::Null
            }
            "showAdministered" => {
                automation.show_administered(ctx, id, args.truthy("missing")).await?;
                Value::Null
            }
            "merge" => return automation.merge(ctx, actor, project_id, id).await.map(record),
            "cancelQueued" => {
                automation.cancel_queued(ctx, actor, project_id, id).await?;
                Value::Null
            }
            "stopQueued" => {
                let only: Option<HashSet<String>> = given(args.member("only"));
                automation.stop_queued(ctx, actor, project_id, only.as_ref()).await?;
                Value::Null
            }
            "recordMerge" => {
                automation.record_merge(ctx, &pull().value.id).await?;
                Value::Null
            }
            "activeRubric" => {
                Value::or_null(automation.inputs.rubric(ctx, project_id).await?.map(|active| active.object()))
            }
            "ontologyState" => {
                let project = read(args.member("project"));
                let state = automation.inputs.ontology_state(ctx, &project, &read(args.member("remote"))).await?;
                ontology_state(&state).into()
            }
            call => panic!("an unknown call {call}"),
        };
        Ok(Answer::Value(value))
    }
}

fn ontology_state(state: &OntologyState) -> Object {
    let ontology = state.ontology.as_ref().map(|ontology| {
        let [concepts, model] =
            [to_value(&ontology.concepts), to_value(&ontology.business_model)].map(|part| part.expect("its JSON"));
        obj! { "concepts" => concepts, "businessModel" => model }
    });
    obj! {
        "ontology" => Value::or_null(ontology),
        "input" => Value::or_null(state.input.as_ref()),
        "ready" => state.is_ready(),
        "unconfirmed" => state.is_unconfirmed,
    }
}

/// The step the recorded validation ran in; None when it ran in none.
async fn step(world: &World, case: &Case) -> Option<ValidationStep> {
    let step = case.args.object("step")?;
    Some(ValidationStep {
        progress: Some(step.member("progress")).filter(|progress| !progress.is_nullish()).map(progress),
        detach: step.truthy("detach").then(Ctx::background),
        recorder: Arc::new(StepRecorder::of(world, case).await),
    })
}

fn progress(value: &Value) -> ValidationProgress {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Progress {
        rows: Vec<TierValidationRow>,
        used: Option<ReviewRevision>,
        work_id: Option<String>,
        since: Option<f64>,
        consumed: Vec<String>,
    }
    let Progress { rows, used, work_id, since, consumed } = read(value);
    ValidationProgress { rows, used, work_id, since, consumed }
}

/// Keeps a validation's progress as the control service does: on the control job it runs in, and refused once that job no
/// longer runs as this step left it. Where the recorded test played the step itself, there is no such job, and a record
/// fails as the test's did.
pub struct StepRecorder {
    store: Arc<Store>,
    clock: replaytest::Time,
    hooks: Hooks,
    job: Option<Mutex<Object>>,
    failures: Mutex<VecDeque<Option<Code>>>,
}

impl StepRecorder {
    pub async fn of(world: &World, case: &Case) -> StepRecorder {
        let jobs = world.records().await.objects(Kind::ControlJobs);
        let is_this = |job: &Object| {
            job.text("action") == "policy_validate"
                && job.text("targetId") == case.args.text("id")
                && job.text("state") == "running"
        };
        let recorded = case.hooks.iter().filter(|hook| hook.text("hook") == "step.record");
        let failure = |hook: &Object| hook.string("failure").and_then(|code| Code::parse(&code.to_string()));
        StepRecorder {
            store: world.store.clone(),
            clock: world.time.clone(),
            hooks: world.hooks.clone(),
            job: jobs.into_iter().rfind(is_this).map(Mutex::new),
            failures: Mutex::new(recorded.map(failure).collect()),
        }
    }
}

#[async_trait]
impl ProgressRecorder for StepRecorder {
    async fn record(&self, ctx: &Ctx, progress: &ValidationProgress) -> Result<()> {
        self.hooks.note("step.record", obj! { "progress" => progress.object() });
        let Some(job) = &self.job else {
            let failure = self.failures.lock().unwrap_or_else(PoisonError::into_inner).pop_front().flatten();
            return failure.map_or(Ok(()), |failure| Err(failure.error()));
        };
        let known = job.lock().unwrap_or_else(PoisonError::into_inner).clone();
        let known = &known;
        let written = atomic(&*self.store, ctx, |ctx| async move {
            let current = object(&self.store.require(&ctx, Kind::ControlJobs, &known.text("id")).await?)?;
            let revision = current.number("revision").ok_or(Code::InternalError)?;
            if current.text("state") != "running" || Some(revision) != known.number("revision") {
                return Err(Code::Conflict.error());
            }
            let next = current.with("progress", progress.object()).with("updatedAt", self.clock.now());
            object(&self.store.put(&ctx, Kind::ControlJobs, next.to_json().into(), revision as i64).await?)
        });
        *job.lock().unwrap_or_else(PoisonError::into_inner) = written.await?;
        Ok(())
    }
}
