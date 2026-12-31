//! The recorded calls of the project services, made again over a store that holds the same records and with a source
//! provider that answers the same.

use std::sync::{Arc, LazyLock, Mutex};

use base::Result;
use cstore::{FactoryDefinitionRecord, FactoryDefinitionRecordStatus, FactoryGoal, Profile, Role, User};
use ctx::Ctx;
use factory::{EffectiveOperations, POLL_MS};
use futures::future::BoxFuture;
use jsjson::{JsStr, Object, Value};
use platform::Dependencies;
use profile::{DefinitionProjects, HeldDefinition};
use projects::{
    FeedbackInput, Projects, ReviewerInput, factory_loop_operations, project_operations, projects_operations,
};
use records::{Entry, required, string_list};
use replaytest::{Answer, Case, Fixture, World, replay};

pub static CALLS: LazyLock<Fixture> =
    LazyLock::new(|| Fixture::read(include_bytes!("../../testdata/typescript-projects-services.json.gz")));

/// The dependencies with the requests feature's rule of a decision's basis.
pub fn with_decision_basis(dependencies: Dependencies) -> Dependencies {
    Dependencies { decision_basis: Some(Arc::new(requests::relevant_decision_basis)), ..dependencies }
}

pub fn projects_of(world: &World) -> Projects {
    Projects::new(world.context.clone())
}

/// The first recorded call of the kind that succeeded.
pub fn succeeded(call: &str) -> &'static Case {
    let found = CALLS.cases.iter().find(|case| case.call == call && case.failure.is_none());
    found.unwrap_or_else(|| panic!("no recorded {call} succeeded"))
}

#[tokio::test(flavor = "multi_thread")]
async fn every_call_answers_and_writes_as_recorded() {
    let differences = replay(&CALLS, |_| true, with_decision_basis, call).await;
    assert!(differences.is_empty(), "{} differences:\n{}", differences.len(), differences.join("\n"));
}

/// Makes one recorded call on the services.
async fn call(case: &Case, world: &World) -> Result<Answer> {
    let World { ctx, context, .. } = world;
    let projects = projects_of(world);
    let args = &case.args;
    let (actor_id, project_id) = (&case.actor_id(), &args.text("projectId"));
    let (raw, input) = (args.member("raw"), args.member("input"));
    let answer = match case.call.as_str() {
        "list" => projects.list(ctx, actor_id).await?.into_iter().collect(),
        "create" => projects.create(ctx, actor_id, raw).await?.raw().into(),
        "change" => projects.change(ctx, actor_id, project_id, raw).await?.raw().into(),
        "reconnect" => projects.reconnect(ctx, actor_id, project_id, raw).await?.raw().into(),
        "feedback" => {
            let [target_type, target_id, body] = ["targetType", "targetId", "body"].map(|key| text(input, key));
            let feedback = FeedbackInput { target_type, target_id, body };
            projects.feedback(ctx, actor_id, project_id, &feedback).await?.raw().into()
        }
        "agentEnabled" => {
            let operator: User = jsjson::from_value(args.member("actor").clone())?;
            projects.agent_enabled(ctx, &operator, &args.text("userId"), raw).await?.raw().into()
        }
        "member" => {
            let role = args.string("role").map(|role| Role::parse(&role.well_formed()).expect("a role"));
            let domain_expert = args.bool("domainExpert");
            let user_id = args.text("userId");
            projects.member(ctx, actor_id, project_id, &user_id, role, domain_expert).await?;
            Value::Null
        }
        "reviewer" => {
            let reviewer = ReviewerInput {
                identity: optional_text(input, "identity"),
                commit_emails: string_list(input.member("commitEmails")),
            };
            projects.reviewer(ctx, actor_id, project_id, &args.text("userId"), &reviewer).await?.raw().into()
        }
        "revise" => {
            let revision = input.as_object().expect("a profile");
            projects.revise(ctx, actor_id, project_id, revision, expected(args)).await?.raw().into()
        }
        "profile" => {
            let candidate = input.as_object().expect("a profile");
            let profile_id = proposed(world, &projects, actor_id, project_id, candidate, expected(args)).await?;
            required::<Profile>(ctx, &*context.store, &profile_id).await?.raw().into()
        }
        "activateProfile" => {
            let profile_id = args.text("profileId");
            projects.activate_profile(ctx, actor_id, project_id, &profile_id, expected(args)).await?.raw().into()
        }
        "definitionHold" => {
            let definition = args.member("definition");
            let definition = HeldDefinition {
                digest: text(definition, "digest"),
                profile_id: optional_text(definition, "profileId"),
                branch_digest: optional_text(definition, "branchDigest"),
                content_digest: optional_text(definition, "contentDigest"),
            };
            Value::or_null(projects.definition_hold(ctx, project_id, &definition).await?)
        }
        "batchPullsToRead" => {
            let recorded: Vec<String> =
                case.result.as_array().expect("pulls").iter().map(|pull| text(pull, "id")).collect();
            assert_eq!(projects.batch_pulls_to_read(ctx, project_id).await?, recorded, "{}", case.test);
            return Ok(Answer::Compared);
        }
        "projectOperations" => {
            let operations = project_operations(ctx, context, project_id).await?;
            let of_projects =
                projects_operations(ctx, context, &[project_id.clone(), "another".to_owned()]).await?;
            assert_eq!(
                jsjson::to_value(&of_projects[project_id])?,
                jsjson::to_value(&operations)?,
                "{}",
                case.test
            );
            assert_eq!(of_projects.len(), 2, "a project without a definition has the defaults");
            return Ok(compared_operations(case, operations));
        }
        "factoryLoopOperations" => {
            return Ok(compared_operations(case, factory_loop_operations(ctx, context, project_id).await?));
        }
        call => panic!("an unknown call {call}"),
    };
    Ok(Answer::Given(answer))
}

/// The bounds and the default of the polling interval rose to 60 s to 10 min and 60 s after the calls were recorded, and
/// an interval applied under the old ones is read within the new ones.
fn compared_operations(case: &Case, operations: EffectiveOperations) -> Answer {
    let mut recorded = case.result.as_object().expect("operations").clone();
    if let Some(interval) = recorded.number("pollIntervalMs") {
        recorded.set("pollIntervalMs", interval.clamp(POLL_MS.min as f64, POLL_MS.max as f64));
    }
    assert_eq!(jsjson::to_value(&operations).unwrap().to_json(), recorded.to_json(), "{}", case.test);
    Answer::Compared
}

/// Stores the candidate as the observation of a repository definition does, and answers its id.
async fn proposed(
    world: &World,
    projects: &Projects,
    actor_id: &str,
    project_id: &str,
    candidate: &Object,
    expected: f64,
) -> Result<String> {
    let stored = Mutex::new(None);
    let record = |_: Ctx, id: String| -> BoxFuture<'_, _> {
        *stored.lock().unwrap() = Some(id);
        let observed = FactoryDefinitionRecord::new(FactoryGoal::Product, FactoryDefinitionRecordStatus::Proposed);
        Box::pin(async move { Entry::read(jsjson::to_value(&observed)?.to_json().into()) })
    };
    projects.propose(&world.ctx, actor_id, project_id, candidate, expected, &record).await?;
    Ok(stored.into_inner().unwrap().expect("a stored candidate"))
}

fn expected(args: &Object) -> f64 {
    args.number("expected").expect("a project revision")
}

fn text(value: &Value, key: &str) -> String {
    optional_text(value, key).unwrap_or_default()
}

fn optional_text(value: &Value, key: &str) -> Option<String> {
    value.member(key).as_js().map(JsStr::well_formed).map(|text| text.into_owned())
}
