//! The rounds' inputs, as the JSON documents the runtime receives. Every round has a copy of its own, made from the first
//! change run and what earlier rounds answered.

use base::Result;
use cruntime::{
    BusinessAssessment, Candidate, Check, PlanOutput, RuntimeWorkInputRunProfile, WorkflowEntry, WorkflowHandoff,
    WorkflowStep,
};
use domain::{Stage, WorkflowProfile, default_workflow};
use jsjson::{Object, Value, arr, from_value, obj, to_value};
use sha2::{Digest, Sha256};

use crate::scripts::{UI_ACCOUNT, UI_PASSWORD, UI_PORT, UI_USERNAME, seed, web_app};

/// The accepted decision that the business change realizes.
const CONTRACT_PATH: &str = "docs/adr/answers/0001-answer.md";
const CONTRACT: &str = "# Answer\n\n## Status\n\nAccepted (2026-01-01)\n\nThe answer becomes after.";

/// The one registered check of the fixture's profile.
const CHECK_NAME: &str = "independent isolation and tree check";

pub fn sha256_hex(text: &str) -> String {
    hex::encode(Sha256::digest(text))
}

/// The change run the gate starts from: one registered check that verifies the isolation and the changed files
/// independently.
pub fn change(now: i64, bun: &str, repository: &[(&str, String)]) -> Object {
    let record = |members: Object| {
        let mut record = obj! {
            "id" => "native-work", "projectId" => "native-project", "revision" => 1, "createdAt" => now,
            "updatedAt" => now,
        };
        record.extend(members);
        record
    };
    let check = obj! { "name" => CHECK_NAME, "command" => arr![bun, "check.mjs"] };
    let profile = record(obj! {
        "name" => "Native fixture",
        "checks" => arr![check],
        "requiredCi" => arr![],
        "limits" => obj! { "activeMs" => 60_000, "rounds" => 3 },
        "stages" => arr!["change"],
        "harnessInstructions" => "",
        "extensions" => arr![],
        "compatible" => true,
        "validated" => true,
        "parentId" => Value::Null,
    });
    let sha = "a".repeat(40);
    let run = record(obj! {
        "kind" => "change",
        "requestId" => Value::Null,
        "logicalKey" => "native",
        "actorId" => "fixture",
        "originalActorId" => "fixture",
        "resumedBy" => arr![],
        "status" => "running",
        "stage" => "change",
        "reason" => Value::Null,
        "sourceSha" => &sha,
        "baselineId" => Value::Null,
        "ontologyId" => Value::Null,
        "profile" => profile,
        "decisionIds" => arr![],
        "decisionRevisions" => arr![],
        "basis" => "local fixture",
        "activeMs" => 0,
        "rounds" => 1,
        "activeSince" => now,
        "cancelRequested" => false,
        "predecessorId" => Value::Null,
        "changes" => arr![],
        "checks" => arr![],
        "attempts" => arr![],
        "model" => Value::Null,
        "toolVersion" => Value::Null,
        "usage" => Value::Null,
        "resultId" => Value::Null,
    });
    let project = record(obj! {
        "name" => "Native validation",
        "status" => "active",
        "profileId" => "native-work",
        "baselineId" => Value::Null,
        "ontologyEnabled" => false,
        "authorityEpoch" => 1,
    });
    let files: Value = repository.iter().map(|(path, content)| source_file(path, content)).collect();
    obj! {
        "run" => run,
        "remainingMs" => 60_000,
        "project" => project,
        "snapshot" => obj! { "sha" => sha, "complete" => true, "files" => files },
        "request" => obj! { "title" => "native-complete", "body" => "Exercise the native command." },
        "decisions" => arr![],
        "ontology" => Value::Null,
        "previousFailure" => Value::Null,
    }
}

/// The input with the request title that tells the provider which round asks.
pub fn titled(input: &Object, title: &str) -> Object {
    let mut titled = input.clone();
    part(&mut titled, &["request"]).set("title", title);
    titled
}

/// The change run in a workflow of two steps: one writes the change without a check, the other verifies what was handed
/// to it with every registered check.
pub fn staged_workflow(change: &Object) -> Result<Object> {
    let mut staged = titled(change, "native-workflow");
    let profile = part(&mut staged, &["run", "profile"]);
    let checks: Vec<Check> = from_value(profile.member("checks").clone())?;
    let mut workflow = default_workflow(&[Stage::Change], &checks);
    let writer = WorkflowStep {
        id: "native-write".to_owned(),
        required_checks: Vec::new(),
        outputs: vec!["change_candidate".to_owned(), "change_scope".to_owned()],
        ..workflow.steps.pop().expect("a stage has a step")
    };
    let checker = WorkflowStep {
        id: "native-check".to_owned(),
        purpose: "Verify the delivered change.".to_owned(),
        responsibility: "Return independent checks for the delivered source.".to_owned(),
        inputs: [&writer.inputs[..], &writer.outputs].concat(),
        outputs: vec!["development_check_results".to_owned()],
        required_checks: checks,
        ..writer.clone()
    };
    workflow.entries = vec![WorkflowEntry { step_id: writer.id.clone(), ..WorkflowEntry::new(Stage::Change) }];
    workflow.handoffs = vec![WorkflowHandoff {
        from: writer.id.clone(),
        to: checker.id.clone(),
        artifacts: checker.inputs.clone(),
    }];
    workflow.steps = vec![writer, checker];
    profile.set("workflow", to_value(&workflow)?);
    Ok(staged)
}

/// What the workflow of the input is judged against.
pub fn workflow_profile(input: &Object) -> Result<WorkflowProfile> {
    let profile: RuntimeWorkInputRunProfile = from_value(input.member("run").member("profile").clone())?;
    let workflow = profile.workflow.as_ref().map(to_value).transpose()?;
    Ok(WorkflowProfile { stages: profile.stages, checks: profile.checks, limits: profile.limits, workflow })
}

/// The analysis that scopes the business change to its accepted decision, as a model process answers it.
pub fn analysis() -> Object {
    let reference = obj! {
        "path" => CONTRACT_PATH, "digest" => sha256_hex(CONTRACT), "quote" => "The answer becomes after.",
    };
    let source = obj! { "path" => "answer.txt", "digest" => sha256_hex("before"), "quote" => "before" };
    let inferred = |members: Object| {
        let mut finding = obj! { "evidence" => arr![&reference], "sourceVerdict" => "inferred" };
        finding.extend(members);
        finding
    };
    let context = inferred(obj! {
        "id" => "answers", "name" => "Answers", "meaning" => "Answer behavior.",
        "responsibility" => "Return the required answer.",
    });
    let concept = inferred(obj! {
        "id" => "answer", "contextId" => "answers", "name" => "Answer", "meaning" => "The stored answer.",
        "importance" => "low",
    });
    let rule = inferred(obj! {
        "id" => "answer-rule", "name" => "Answer rule", "meaning" => "The answer becomes after.",
        "contextId" => "answers", "stepIds" => arr!["answer-step"], "realizations" => arr![&reference],
        "unresolvedReason" => Value::Null,
    });
    let step = inferred(obj! {
        "id" => "answer-step", "name" => "Update answer", "meaning" => "Return the required answer.",
        "contextId" => "answers", "processId" => "answer-process", "inputs" => arr!["before"],
        "outputs" => arr!["after"], "predecessors" => arr![], "ruleIds" => arr!["answer-rule"],
        "realizations" => arr![&reference], "unresolvedReason" => Value::Null,
    });
    let work_unit = inferred(obj! {
        "id" => "answer-work", "contextId" => "answers", "responsibility" => "Return the required answer.",
        "ruleIds" => arr!["answer-rule"], "stepIds" => arr!["answer-step"], "handoffIds" => arr![],
        "allowedPaths" => arr!["answer.txt"], "realizations" => arr![&reference], "preconditions" => arr![],
    });
    let covered = |status: &str| {
        obj! {
            "status" => status, "reason" => "The single answer responsibility is represented.",
            "evidence" => arr![&reference],
        }
    };
    let coverage = obj! {
        "contexts" => covered("complete"), "rules" => covered("complete"), "flows" => covered("complete"),
        "handoffs" => covered("not_applicable"),
    };
    let scenario = obj! {
        "id" => "answer-after",
        "source" => "request",
        "criterion" => "The stored answer is after.",
        "input" => "before",
        "expectedOutcome" => "after",
        "behavior" => "changed",
        "ruleIds" => arr!["answer-rule"],
        "handoffIds" => arr![],
        "checkRefs" => arr![CHECK_NAME],
        "evidence" => arr![&reference, &source],
        "verification" => obj! {
            "source" => "supplemented", "kind" => "registered_check", "detail" => CHECK_NAME,
            "evidence" => arr![&source],
        },
    };
    let discrepancy = obj! {
        "scenarioId" => "answer-after", "ruleIds" => arr!["answer-rule"], "expected" => "after",
        "actual" => "before", "contract" => arr![&reference], "evidence" => arr![&source],
    };
    obj! {
        "kind" => "bug",
        "summary" => "Restore the existing answer rule.",
        "affectedPaths" => arr!["answer.txt"],
        "checkCandidates" => arr!["Read after from the actual changed answer."],
        "evidence" => arr![&reference],
        "importance" => "low",
        "uncertainties" => arr![],
        "contractChanges" => false,
        "workScope" => obj! {
            "basis" => "source",
            "contexts" => arr![context],
            "concepts" => arr![concept],
            "rules" => arr![rule],
            "steps" => arr![step],
            "handoffs" => arr![],
            "coverage" => coverage,
            "workUnits" => arr![work_unit],
            "sharedScope" => arr![],
            "scenarios" => arr![scenario],
            "importanceEvidence" => arr![&reference],
            "uncertainties" => arr![],
        },
        "discrepancies" => arr![discrepancy],
    }
}

/// The change run with an accepted decision, its index and the adopted analysis that scopes the work to it.
pub fn business(change: &Object, analysis: &Object) -> Object {
    let mut business = titled(change, "native-business");
    let mapping = obj! {
        "categories" => obj! {
            "answers" => obj! {
                "adrs" => arr![obj! { "path" => CONTRACT_PATH, "status" => "Accepted (2026-01-01)" }],
                "dependsOn" => arr![],
            },
        },
    };
    let decision = [text_file(CONTRACT_PATH, CONTRACT), text_file("docs/adr/.mapping.json", &mapping.to_json())];
    add_files(&mut business, decision);
    let mut adopted = analysis.clone();
    adopted.extend(obj! {
        "baselineId" => "native-baseline",
        "sourceSha" => part(&mut business, &["snapshot"]).member("sha"),
        "ontologyId" => Value::Null,
        "requestRevision" => 1,
        "baselineRevision" => 1,
        "ontologyRevision" => Value::Null,
        "requestSourceRevision" => "1",
    });
    part(&mut business, &["run"]).set("analysisSnapshot", &adopted).set("baselineId", "native-baseline");
    part(&mut business, &["project"]).set("baselineId", "native-baseline");
    business.with("analysis", adopted)
}

/// The plan phase of the business change.
pub fn planning(business: &Object) -> Object {
    business.clone().with("phase", "plan")
}

/// The evaluation of what the build of the business change left, by the plan the plan phase answered.
pub fn evaluation(business: &Object, plan: &PlanOutput, built: &Candidate, now: i64) -> Result<Object> {
    let mut evaluation = business.clone().with("phase", "evaluate");
    let plan = obj! {
        "revision" => 1, "scenarios" => to_value(&plan.scenarios)?, "notes" => &plan.notes, "createdAt" => now,
    };
    evaluation.set("plan", plan);
    part(&mut evaluation, &["run"])
        .set("changes", to_value(&built.changes)?)
        .set("checks", to_value(&built.checks)?);
    Ok(evaluation)
}

/// A later evaluation by the same plan revision, whose probes are fixed, of a candidate without the change.
pub fn repeated_evaluation(evaluation: &Object, assessed: &BusinessAssessment) -> Result<Object> {
    let mut repeated = evaluation.clone().with("evaluationProbes", to_value(&assessed.probes)?);
    part(&mut repeated, &["run"]).set("changes", arr![]);
    Ok(repeated)
}

/// The evaluation with the UI test lane on: the base adds the web app and its seed, the candidate the "New order" button,
/// and the round has the time two sides need. The evaluator writes its probe and its UI test anew, so nothing is fixed.
pub fn ui_evaluation(evaluation: &Object, bun: &str) -> Object {
    let mut ui = evaluation.clone().with("remainingMs", 900_000);
    let app = [("app/server.mjs", web_app(false, UI_PORT)), ("scripts/seed.mjs", seed(UI_PORT))];
    add_files(&mut ui, app.map(|(path, content)| source_file(path, &content)));
    let change = obj! { "path" => "app/server.mjs", "content" => web_app(true, UI_PORT), "encoding" => "utf8" };
    part(&mut ui, &["run"]).set("changes", arr![change]);
    part(&mut ui, &["run", "profile"]).set("factory", ui_factory(bun));
    ui
}

/// The factory settings that turn the UI test lane on: the web app as a preview, the seed, the account, the declared
/// sign-in, and the `afterCreate` hook the app needs.
fn ui_factory(bun: &str) -> Object {
    let named = |name: &str| obj! { "by" => "name", "name" => name };
    let login = obj! {
        "route" => "/login",
        "username" => named("Email"),
        "password" => named("Password"),
        "submit" => obj! { "by" => "role", "role" => "button", "name" => "Sign in" },
        "success" => obj! { "kind" => "path", "route" => "/dashboard" },
    };
    obj! {
        "hooks" => obj! { "afterCreate" => "echo ok > .prepared" },
        "preview" => obj! {
            "command" => arr![bun, "app/server.mjs"], "port" => UI_PORT, "readySeconds" => 20,
            "routes" => arr!["/login", "/dashboard"],
        },
        "uiTest" => obj! {
            "seed" => arr![bun, "scripts/seed.mjs"],
            "seedSeconds" => 30,
            "accounts" => obj! { UI_ACCOUNT => obj! { "username" => UI_USERNAME, "password" => UI_PASSWORD } },
            "login" => login,
        },
    }
}

/// The preparation of an ontology of the repository, which the provider answers by the title.
pub fn ontology(change: &Object, title: &str) -> Object {
    let mut ontology = titled(change, title);
    part(&mut ontology, &["run"]).set("kind", "ontology").set("stage", "ontology");
    part(&mut ontology, &["project"]).set("ontologyEnabled", true);
    ontology
}

/// A read-only session review of the completed change.
pub fn review(change: &Object, completed: &Candidate) -> Result<Object> {
    let mut review = titled(change, "native-review");
    let run = part(&mut review, &["run"]);
    let session = obj! {
        "runId" => "native-source-work",
        "revision" => 1,
        "kind" => "change",
        "sourceSha" => run.member("sourceSha"),
        "baselineId" => Value::Null,
        "ontologyId" => Value::Null,
        "profile" => run.member("profile"),
        "decisions" => arr![],
        "analysis" => Value::Null,
        "request" => Value::Null,
        "status" => "completed",
        "stage" => "checks_passed",
        "reason" => Value::Null,
        "cancelRequested" => false,
        "changes" => to_value(&completed.changes)?,
        "checks" => to_value(&completed.checks)?,
        "workflowObservations" => arr![],
        "resultId" => Value::Null,
        "rounds" => 1,
        "activeMs" => 1,
        "budgetId" => "native-budget",
    };
    let observation = obj! {
        "id" => "native-observation", "runId" => "native-source-work", "kind" => "outcome", "value" => "passed",
        "digest" => sha256_hex("passed"),
    };
    let evidence = obj! {
        "reviewId" => "native-review-target",
        "kind" => "session",
        "iterationId" => "native-iteration",
        "requestId" => Value::Null,
        "ontologyEnabled" => false,
        "sessions" => arr![session],
        "observations" => arr![observation],
        "scenarios" => arr![],
        "missing" => arr!["Business scope is unavailable."],
    };
    run.set("kind", "review").set("reviewId", "native-review-target").set("reviewSnapshot", &evidence);
    Ok(review.with("review", evidence))
}

/// The object below the input at these names.
fn part<'a>(input: &'a mut Object, names: &[&str]) -> &'a mut Object {
    names.iter().fold(input, |object, name| object.object_mut(name).expect("the fixture has this object"))
}

fn add_files(input: &mut Object, files: impl IntoIterator<Item = Object>) {
    let snapshot = part(input, &["snapshot"]);
    let kept = snapshot.array("files").unwrap_or_default();
    let files: Value = kept.iter().cloned().chain(files.into_iter().map(Value::from)).collect();
    snapshot.set("files", files);
}

fn text_file(path: &str, content: &str) -> Object {
    obj! {
        "path" => path, "content" => content, "digest" => sha256_hex(content), "encoding" => "utf8", "kind" => "text",
        "reason" => Value::Null,
    }
}

fn source_file(path: &str, content: &str) -> Object {
    text_file(path, content).with("mode", "100644")
}
