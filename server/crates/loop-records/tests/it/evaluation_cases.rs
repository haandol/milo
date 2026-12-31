//! What is kept of a merged pull request, as recorded and changed, and how a case is archived.

use std::sync::{Arc, LazyLock};

use base::Result;
use cstore::{EvaluationCase, Pull};
use ctx::Ctx;
use domain::Failure;
use jsjson::{JsStr, Object, Value};
use loop_records::EvaluationCases;
use platform::{Context, Dependencies};
use records::{Entry, listed, required};
use store::{Credential, Kind, atomic};

use crate::support::World;

/// The records of a merged Milo pull request, the cases kept of it, and the requests to archive one.
fn recording() -> &'static Object {
    static RECORDING: LazyLock<Object> = LazyLock::new(|| {
        jsjson::decode(include_bytes!("../../testdata/typescript-evaluation-cases.json")).expect("the recording")
    });
    &RECORDING
}

fn recorded_id(name: &str) -> String {
    recording().object("ids").expect("the ids").text(name)
}

/// The recorded records, each changed by `edit`.
fn records(edit: impl Fn(Kind, &mut Object)) -> Vec<(Kind, Object)> {
    let of_kind = |(kind, records): (&JsStr, &'static Value)| {
        let kind = Kind::parse(&kind.lossy()).expect("a kind");
        records.as_array().expect("the kind's records").iter().map(move |record| (kind, record))
    };
    let state = recording().object("state").expect("a state").iter();
    let changed = state.flat_map(of_kind).map(|(kind, record)| {
        let mut record = record.as_object().expect("a record").clone();
        edit(kind, &mut record);
        (kind, record)
    });
    changed.collect()
}

/// A project whose merged pull request may leave evaluation cases.
struct Project {
    world: World,
    cases: EvaluationCases,
}

impl Project {
    /// None skips the test.
    async fn start() -> Option<Project> {
        let world = World::start().await?;
        let now = recording().number("now").expect("the time") as i64;
        let dependencies = Dependencies { clock: Arc::new(move || now), ..Dependencies::new(world.store.clone()) };
        let context = Arc::new(Context::new(dependencies).expect("the context"));
        Some(Project { world, cases: EvaluationCases::new(context) })
    }

    async fn preserve(&self) -> String {
        let World { ctx, store, .. } = &self.world;
        let pull = required::<Pull>(ctx, &**store, &recorded_id("pull")).await.expect("the pull request");
        json(self.cases.preserve(ctx, &pull.value).await)
    }

    async fn stored(&self) -> String {
        json(listed::<EvaluationCase>(&self.world.ctx, &*self.world.store, None).await)
    }

    /// Keeps the credential of the project's source sealed.
    async fn save_secret(&self) {
        let World { ctx, store, .. } = &self.world;
        let recorded = recording().object("credential").expect("a credential");
        let credential = &Credential { token: recorded.text("token"), ..Credential::default() };
        let (project_id, id) = (&recorded_id("project"), &recorded.text("id"));
        let save = |ctx: Ctx| async move { store.save_secret(&ctx, project_id, id, credential).await };
        atomic(&**store, ctx, save).await.expect("a saved credential");
    }
}

fn json(cases: Result<Vec<Entry<EvaluationCase>>>) -> String {
    let cases = cases.expect("the cases");
    cases.iter().map(Entry::object).collect::<Value>().to_json()
}

#[tokio::test]
async fn the_executed_scenario_of_a_merged_change_is_kept_once() {
    let Some(project) = Project::start().await else { return };
    project.world.hold(records(|_, _| {})).await;
    let kept = recording().member("kept").to_json();
    assert_eq!(project.preserve().await, kept);
    assert_eq!(project.preserve().await, "[]");
    assert_eq!(project.stored().await, kept);
}

#[tokio::test]
async fn nothing_is_kept_of_another_pull_request_or_of_a_scenario_without_executed_evidence() {
    fn set(object: Option<&mut Object>, member: &str, value: impl Into<Value>) {
        object.expect("an object").set(member, value);
    }
    /// The change run's verification result of its only scenario.
    fn result(run: &mut Object) -> Option<&mut Object> {
        let results = run.object_mut("businessVerification")?.get_mut("scenarios")?.as_array_mut()?;
        results.first_mut()?.as_object_mut()
    }
    fn scope(run: &mut Object) -> Option<&mut Object> {
        run.object_mut("analysisSnapshot")?.object_mut("workScope")
    }
    type Edit = fn(&mut Object);
    let edits: [(&str, Kind, Edit); 9] = [
        ("an open pull request", Kind::Pulls, |pull| set(pull.object_mut("remote"), "state", "open")),
        ("a closed pull request", Kind::Pulls, |pull| set(pull.object_mut("remote"), "state", "closed")),
        ("a pull request of an unknown run", Kind::Pulls, |pull| set(Some(pull), "runId", "missing")),
        ("a run without a request", Kind::Runs, |run| set(Some(run), "requestId", Value::Null)),
        ("a scenario met by a reading only", Kind::Runs, |run| set(result(run), "evidence", "unexecuted")),
        ("a scenario that did not pass", Kind::Runs, |run| set(result(run), "status", "failed")),
        ("a scenario without its receipt", Kind::Runs, |run| set(result(run), "probe", Value::Undefined)),
        ("a scenario without its probe", Kind::Runs, |run| {
            set(Some(run), "evaluationProbes", Value::Array(vec![]))
        }),
        ("a result without its scenario", Kind::Runs, |run| set(scope(run), "scenarios", Value::Array(vec![]))),
    ];
    let Some(project) = Project::start().await else { return };
    for (name, kind, edit) in edits {
        let edit_own = |of: Kind, record: &mut Object| {
            if of == kind && (kind != Kind::Runs || record.text("kind") == "change") {
                edit(record);
            }
        };
        project.world.hold(records(edit_own)).await;
        assert_eq!(project.preserve().await, "[]", "{name}");
        assert_eq!(project.stored().await, "[]", "{name}");
    }
}

/// The recorded requests in their order, on the case kept before: the input is read exactly, its reason trimmed, bounded
/// in code points and redacted.
#[tokio::test]
async fn a_case_is_archived_as_recorded_and_a_refused_request_leaves_it() {
    let kept = recording().array("kept").expect("the kept cases");
    let kept = kept.iter().map(|case| (Kind::EvaluationCases, case.as_object().expect("a case").clone()));
    let Some(project) = Project::start().await else { return };
    project.world.hold(records(|_, _| {}).into_iter().chain(kept)).await;
    project.save_secret().await;
    for request in recording().array("archives").expect("the requests") {
        let request = request.as_object().expect("a request");
        let name = request.text("name");
        let before = project.stored().await;
        let [actor, project_id, id] = ["actor", "projectId", "id"].map(|member| request.text(member));
        let archived =
            project.cases.archive(&project.world.ctx, &actor, &project_id, &id, request.member("input")).await;
        match archived {
            Ok(case) => {
                assert_eq!(case.object().to_json(), request.member("record").to_json(), "{name}");
                assert_eq!(project.stored().await, format!("[{}]", case.object().to_json()), "{name}");
            }
            Err(error) => {
                let code = error.find::<Failure>().map(|failure| failure.code.to_string());
                assert_eq!(code, Some(request.text("code")), "{name}");
                assert_eq!(project.stored().await, before, "{name}");
            }
        }
    }
}
