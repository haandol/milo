//! A repository definition with the accounts of a UI test, from its observation to its activation.

use std::sync::Arc;

use async_trait::async_trait;
use base::Result;
use cstore::{FactoryDefinitionRecord, FactoryDefinitionRecordStatus as Status, Profile, Project};
use ctx::Ctx;
use domain::Code;
use jsjson::{Object, Value, arr, obj};
use platform::{Dependencies, hash_text};
use profile::{FactoryDefinitions, LoopObserver, PullRefresher, SharedReads};
use records::{Entry, required};
use replaytest::{Case, RecordedSource, SourceCall, Time, World, failure};
use store::Kind;

use crate::services::{CALLS, projects_of, succeeded, with_decision_basis};

/// The features beside the projects, which this observation has no work for.
struct Others;

#[async_trait]
impl PullRefresher for Others {
    async fn refresh(&self, _: &Ctx, _: &str, _: &str, _: &str) -> Result<()> {
        unreachable!("no improvement work")
    }
}

#[async_trait]
impl LoopObserver for Others {
    async fn observe(
        &self,
        _: &Ctx,
        _: &str,
        _: &str,
        _: &SharedReads,
        _: Option<Entry<FactoryDefinitionRecord>>,
    ) -> Result<()> {
        unreachable!("no definition of the loop")
    }
}

/// A recorded revision of a project without improvement work.
fn recorded_revision() -> &'static Case {
    CALLS.find("treats instructions the administrator writes as plain text", "revise", 0)
}

/// The factory settings of a UI test whose one account has this password.
fn settings(password: &str) -> Object {
    let member = obj! { "username" => "member@example.test", "password" => password };
    obj! {
        "preview" => obj! { "command" => arr!["node", "app.mjs"], "port" => 4100, "routes" => arr!["/login"] },
        "uiTest" => obj! { "accounts" => obj! { "member" => member } },
    }
}

/// The world of the case, whose repository has a `MILO.md` with these settings.
async fn with_definition(case: &Case, settings: &Object) -> Option<World> {
    let sections = settings.iter().map(|(key, value)| format!("{}: {}\n", key.lossy(), value.to_json()));
    let definition = format!("---\n{}---\n", sections.collect::<String>());
    let probe = succeeded("create").source.iter().find(|call| call.operation == "probe").expect("a probe");
    let file = obj! {
        "path" => "MILO.md", "kind" => "text", "encoding" => "utf8", "content" => &definition,
        "digest" => hash_text(&definition), "reason" => Value::Null,
    };
    let head = probe.answer.member("branchSha");
    let snapshot = SourceCall {
        operation: "snapshot".to_owned(),
        answer: obj! { "sha" => head, "complete" => true, "files" => arr![file] }.into(),
        ..probe.clone()
    };
    let source = Arc::new(RecordedSource::steady(vec![probe.clone(), snapshot], Time::new(case.now)));
    let configure = |all| with_decision_basis(Dependencies { source: Some(source), ..all });
    World::start(&CALLS, case, configure).await
}

/// What observing the definition on the default branch records.
async fn observed(world: &World, project_id: &str) -> FactoryDefinitionRecord {
    let (projects, others) = (Arc::new(projects_of(world)), Arc::new(Others));
    let definitions = FactoryDefinitions::new(world.context.clone(), projects, others.clone(), others);
    let observed = definitions.observe(&world.ctx, "admin", project_id, &SharedReads::default()).await;
    observed.expect("an observation").value
}

async fn profiles(world: &World) -> Vec<Object> {
    world.records(&[Kind::Profiles]).await.objects(Kind::Profiles)
}

#[tokio::test]
async fn an_account_whose_password_is_a_stored_credential_of_the_project_is_refused() {
    let case = recorded_revision();
    let [secret] = &*case.secrets else { panic!("one stored credential") };
    let held = settings(&secret.credential.token);
    let Some(world) = with_definition(case, &held).await else { return };
    let project_id = &case.args.text("projectId");
    let before = profiles(&world).await;
    let refused = observed(&world, project_id).await;
    assert_eq!((refused.status, refused.profile_id), (Status::Invalid, None));
    assert!(!refused.problems.is_empty());
    assert_eq!(profiles(&world).await, before);

    let projects = projects_of(&world);
    let revise = async |settings: Object| {
        let revision = case.args.object("input").expect("a revision").clone();
        let revision = revision.with("parentId", Value::Null).with("factory", settings);
        let expected = case.args.number("expected").expect("a project revision");
        projects.revise(&world.ctx, "admin", project_id, &revision, expected).await
    };
    let refusal = revise(held).await.expect_err("a refusal");
    assert_eq!(failure(&refusal), Code::InvalidInput.to_string());
    assert_eq!(profiles(&world).await, before);
    revise(settings("local-only-pass")).await.expect("a revision with another password");
}

#[tokio::test]
async fn a_definition_with_a_local_test_account_becomes_the_active_profile() {
    let case = recorded_revision();
    let Some(world) = with_definition(case, &settings("local-only-pass")).await else { return };
    let (ctx, project_id) = (&world.ctx, &case.args.text("projectId"));
    let proposed = observed(&world, project_id).await;
    let candidate = proposed.profile_id.filter(|_| proposed.status == Status::Proposed).expect("a candidate");
    let project = required::<Project>(ctx, &*world.store, project_id).await.expect("a project").value;
    assert_ne!(project.profile_id, candidate);

    let projects = projects_of(&world);
    let activated = projects.activate_profile(ctx, "admin", project_id, &candidate, project.revision).await;
    assert_eq!(activated.expect("an activation").value.profile_id, candidate);
    let active = required::<Profile>(ctx, &*world.store, &candidate).await.expect("the active profile").value;
    let accounts = active.factory.and_then(|factory| factory.ui_test).and_then(|ui_test| ui_test.accounts);
    assert_eq!(accounts.expect("the accounts").get("member").expect("the account").password, "local-only-pass");
}
