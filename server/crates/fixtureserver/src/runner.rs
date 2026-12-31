//! The Code Runtime of a fixture that serves tests.

#[cfg(test)]
#[path = "runner_tests.rs"]
mod runner_tests;

use std::collections::{BTreeSet, HashSet};
use std::sync::{Arc, Mutex, PoisonError};

use async_trait::async_trait;
use base::{Result, system_now};
use cruntime::{AnalysisKind, Limits, RuntimeCheckResult, RuntimeReviewResult};
use ctx::Ctx;
use domain::{Code, DevelopmentCheck, Stage, WorkflowProfile, default_workflow, fail, validate_workflow};
use jsjson::{Object, Value, arr, from_value, obj, stringify_string};
use platform::random_uuid;
use ports::{
    CheckedReadiness, CollectedRounds, InfrastructureFailure, Lifecycle, Recovery, Runner, ToolReadiness,
    WorkResult,
};
use runtime_client::{MAX_ACTIVE_MS, record_readiness, recorded_readiness};
use serde::Deserialize;
use store::Store;

use crate::candidates::{Candidates, assessment, evaluated, passed_checks};
use crate::repository::GUIDE_PATH;
use crate::tree::{citation, file, items, text};

/// The revision of the image this runtime says it is.
const IMAGE_REVISION: &str = "ffffffffffffffffffffffffffffffffffffffff";

/// A runtime that answers every kind of work with the fixture's candidate for it and runs no model and no check. It
/// refuses an input that the runtime contract refuses, as the real runtime's client does. An execution ends before its
/// call answers, so no later step follows one and the callbacks of a step are not told.
pub struct FixtureRunner {
    store: Arc<Store>,
    candidates: Arc<Candidates>,
    /// Whether its readiness was recorded.
    is_recorded: tokio::sync::Mutex<bool>,
    verification: Mutex<Verification>,
}

/// What the verification of a factory definition answers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Verification {
    /// Every check passed.
    #[default]
    Passed,
    /// Every check passed but lint, which needs the network.
    LintExcluded,
    /// The same, for another definition than the one that was asked about.
    OtherDigest,
}

impl FixtureRunner {
    pub fn new(store: Arc<Store>, candidates: Arc<Candidates>) -> FixtureRunner {
        FixtureRunner {
            store,
            candidates,
            is_recorded: tokio::sync::Mutex::new(false),
            verification: Mutex::default(),
        }
    }

    pub fn verify_with(&self, verification: Verification) {
        *self.verification.lock().unwrap_or_else(PoisonError::into_inner) = verification;
    }

    /// Records the readiness once, as the real client does with each report that changes. Work goes on without the record.
    async fn record_readiness(&self, ctx: &Ctx) {
        let mut is_recorded = self.is_recorded.lock().await;
        if *is_recorded {
            return;
        }
        let checked = CheckedReadiness {
            readiness: readiness(),
            image_revision: IMAGE_REVISION.to_owned(),
            observed_at: system_now(),
        };
        *is_recorded = record_readiness(&ctx.without_cancel(), &*self.store, &checked).await.is_ok();
    }

    /// Starts an execution of the input, which the contract must allow, and answers its id.
    async fn start(&self, ctx: &Ctx, input: &Object, lifecycle: &Lifecycle) -> Result<String> {
        if lifecycle.attach.is_some() {
            return Err(InfrastructureFailure::new(Code::NotReady).into());
        }
        if let Err(problem) = cruntime::check("runtimeInput", &input.into()) {
            eprintln!("fixture: a runner input outside the runtime contract: {problem}");
            return fail(Code::InvalidInput);
        }
        self.record_readiness(ctx).await;
        random_uuid()
    }

    /// What the runtime answers to a work input: a plan or an evaluation in those phases of a change, otherwise the
    /// candidate of its run.
    fn work(&self, input: &Object) -> Object {
        let kind = text(input.member("run").member("kind"));
        let answer = match (&*kind, &*input.text("phase")) {
            ("change", "plan") => plan(input),
            ("change", "evaluate") => {
                let candidate = evaluated(input, "Evaluated the build with the plan.");
                let assessment = assessment(input, &candidate);
                let mut answer = obj! { "candidate" => candidate, "workflowObservations" => arr![] };
                if let Some(assessment) = assessment {
                    answer.set("businessAssessment", assessment);
                }
                answer
            }
            _ => {
                let candidate = self.candidates.candidate(input, AnalysisKind::Feature, ticket_review(input));
                let observations = Value::from_iter(observation(input, &candidate));
                let mut answer = obj! { "candidate" => candidate, "workflowObservations" => observations };
                if let Some(asked) = input.object("factoryVerification") {
                    answer.set("factoryVerification", self.factory_verification(asked));
                }
                answer
            }
        };
        with_model(answer)
    }

    fn factory_verification(&self, asked: &Object) -> Object {
        let verification = *self.verification.lock().unwrap_or_else(PoisonError::into_inner);
        let hooks = [("tools", "installTools"), ("afterCreate", "afterCreate")];
        let hooks = hooks
            .into_iter()
            .filter(|(asked_as, _)| verification == Verification::Passed && !asked.member(*asked_as).is_nullish());
        let preparation: Value = hooks
            .map(|(_, hook)| obj! { "hook" => hook, "status" => "passed", "durationMs" => 1, "output" => "" })
            .collect();
        let check = |check: &Object| {
            let is_excluded = verification != Verification::Passed && check.text("name") == "lint";
            check
                .clone()
                .with("status", if is_excluded { "excluded" } else { "passed" })
                .with("reason", if is_excluded { "network".into() } else { Value::Null })
                .with("step", "check")
                .with("exitCode", if is_excluded { 1 } else { 0 })
                .with("durationMs", 1)
        };
        let checks: Value = items(asked.member("checks")).iter().filter_map(Value::as_object).map(check).collect();
        let digest = match verification {
            Verification::OtherDigest => "another definition".into(),
            Verification::Passed | Verification::LintExcluded => asked.member("digest").clone(),
        };
        obj! { "digest" => digest, "preparation" => preparation, "checks" => checks }
    }
}

fn readiness() -> ToolReadiness {
    let version = || Some("fixture".to_owned());
    ToolReadiness {
        codex: version(),
        adr_writer: version(),
        ontology_writer: version(),
        runtime: true,
        model_configured: true,
    }
}

/// The answer with the model that made it and what it used.
fn with_model(answer: Object) -> Object {
    let usage = obj! { "inputTokens" => 1, "outputTokens" => 1 };
    answer.with("model", "fixture-only").with("toolVersion", "fixture").with("usage", usage)
}

/// The time an input states as it is sent: at least a millisecond and at most what an execution may take.
fn remaining_ms(input: &Object) -> f64 {
    let stated = input.number("remainingMs").filter(|stated| *stated > 0.0 && stated.is_finite());
    stated.map_or(1.0, |stated| js::min(stated, MAX_ACTIVE_MS as f64))
}

/// A review or check task as the runtime input of this kind. The scope is the client's and is not sent.
fn task_input(kind: &str, task: &Object) -> Object {
    let mut input = obj! { "kind" => kind };
    input.extend(task.clone());
    input.delete("scope");
    input.with("remainingMs", remaining_ms(task))
}

/// The plan of every scenario.
fn plan(input: &Object) -> Object {
    let planned = |scenario: &Value| {
        let quoted = |member: &str| scenario.member(member).as_js().map(stringify_string).unwrap_or_default();
        let id = scenario.member("id");
        obj! {
            "scenarioId" => id,
            "interface" => format!("The order lookup guide states the corrected wording for {}.", text(id)),
            "testMethod" => format!(
                "Read the guide with the input {} and expect {}.", quoted("input"), quoted("expectedOutcome"),
            ),
        }
    };
    let scenarios = items(input.member("analysis").member("workScope").member("scenarios"));
    obj! {
        "candidate" => evaluated(input, "Planned every required scenario."),
        "plan" => obj! {
            "scenarios" => scenarios.iter().map(planned).collect::<Value>(),
            "notes" => "Controlled fixture plan.",
            "scenarioProblems" => arr![],
        },
        "workflowObservations" => arr![],
    }
}

/// The review of a ticket that states everything, when the input asks for one and its texts are not fixed yet.
fn ticket_review(input: &Object) -> Option<Object> {
    let asked = input.object("ticketReview")?;
    if asked.bool("fixed") == Some(true) {
        return None;
    }
    let present = |text: &str| obj! { "present" => true, "text" => text };
    let supplemented = |text: &str| obj! { "source" => "supplemented", "text" => text };
    Some(obj! {
        "intent" => present("Customers stop abandoning checkout."),
        "goal" => present("Checkout completes in one step."),
        "kpi" => supplemented("Checkout completion rate rises by 5 points."),
        "tension" => supplemented("Refund requests must not rise."),
    })
}

/// What a run's one built-in step did; None when the profile's workflow has another step for the run's stage, or hands it
/// something.
fn observation(input: &Object, candidate: &Object) -> Option<Object> {
    #[derive(Deserialize)]
    struct Profile {
        stages: Vec<Stage>,
        checks: Vec<DevelopmentCheck>,
        limits: Limits,
        workflow: Option<Value>,
    }

    let run = input.member("run");
    let kind = text(run.member("kind"));
    let stage = Stage::parse(&kind).filter(|_| candidate.text("kind") == kind)?;
    let Profile { stages, checks, limits, workflow } = from_value(run.member("profile").clone()).ok()?;
    let builtin = default_workflow(&[stage], &checks).steps.pop()?;
    let workflow = validate_workflow(&WorkflowProfile { stages, checks, limits, workflow }).ok()?;
    let mut steps = workflow.steps.iter().filter(|step| step.stage == stage);
    let (Some(step), None) = (steps.next(), steps.next()) else { return None };

    let is_entered = workflow.entries.iter().any(|entry| entry.stage == stage && entry.step_id == step.id);
    let is_handed = workflow.handoffs.iter().any(|handoff| handoff.from == step.id || handoff.to == step.id);
    let same = |a: &[String], b: &[String]| BTreeSet::from_iter(a) == BTreeSet::from_iter(b);
    if !is_entered || is_handed || !same(&step.inputs, &builtin.inputs) || !same(&step.outputs, &builtin.outputs) {
        return None;
    }
    let checks = if stage == Stage::Change { candidate.member("checks").clone() } else { arr![] };
    Some(obj! {
        "stepId" => &step.id, "inputs" => builtin.inputs, "outputs" => builtin.outputs, "checks" => checks,
    })
}

/// The review of a pull request that every perspective finds low, for the rubric's first fast lane, with the guide's first
/// line as its evidence.
pub fn review(task: &Object) -> Object {
    let files = items(task.member("snapshot").member("files"));
    let read = file(task, |path| path == GUIDE_PATH).or(files.first()).unwrap_or(&Value::Undefined);
    let content = text(read.member("content"));
    let evidence = arr![citation(read, content.trim().lines().next().unwrap_or_default())];
    let lane = items(task.member("rubric").member("fastLanes")).first().map(|lane| {
        obj! {
            "name" => lane.member("name"), "purposeMatches" => true, "changeTypeMatches" => true,
            "reason" => "Fixture lane.",
        }
    });
    let perspective = |perspective: &str| {
        obj! {
            "perspective" => perspective, "tier" => "low", "reasons" => arr!["Controlled fixture review."],
            "evidence" => &evidence,
        }
    };
    let weakening = obj! {
        "weakens" => false, "reasons" => arr!["Controlled fixture review found no weakening."],
        "evidence" => &evidence,
    };
    obj! {
        "perspectives" => ["business", "complexity", "novelty", "verification"].map(perspective),
        "similar" => arr![],
        "fixedCategories" => arr![],
        "newStructure" => false,
        "newIntegration" => false,
        "newDependency" => false,
        "weakening" => weakening,
        "defects" => arr![],
        "importance" => "low",
        "importanceEvidence" => &evidence,
        "effects" => arr!["documentation"],
        "fastLane" => Value::or_null(lane),
        "uncertainties" => arr![],
    }
}

#[async_trait]
impl Runner for FixtureRunner {
    async fn readiness(&self, ctx: &Ctx) -> Result<ToolReadiness> {
        self.record_readiness(ctx).await;
        Ok(readiness())
    }

    async fn perform(&self, ctx: &Ctx, input: Object, lifecycle: &Lifecycle) -> Result<WorkResult> {
        let sent = input.clone().with("remainingMs", remaining_ms(&input));
        let work_id = self.start(ctx, &obj! { "kind" => "perform", "work" => sent }, lifecycle).await?;
        Ok(WorkResult { result: from_value(self.work(&input).into())?, work_id })
    }

    async fn assess(&self, ctx: &Ctx, task: Object, lifecycle: &Lifecycle) -> Result<RuntimeReviewResult> {
        self.start(ctx, &task_input("assess", &task), lifecycle).await?;
        Ok(from_value(with_model(obj! { "review" => review(&task) }).into())?)
    }

    async fn check(&self, ctx: &Ctx, task: Object, lifecycle: &Lifecycle) -> Result<RuntimeCheckResult> {
        self.start(ctx, &task_input("check", &task), lifecycle).await?;
        Ok(from_value(obj! { "checks" => passed_checks(task.member("checks")) }.into())?)
    }

    async fn recover(&self, _: &Ctx, _: &HashSet<String>, _: CollectedRounds) -> Result<Recovery> {
        Ok(Recovery { terminated: true, followed: Vec::new() })
    }

    async fn recorded_readiness(&self, ctx: &Ctx) -> Result<Option<CheckedReadiness>> {
        recorded_readiness(ctx, &*self.store, IMAGE_REVISION).await
    }
}
