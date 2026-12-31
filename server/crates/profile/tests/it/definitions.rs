//! What observing `MILO.md` on the default branch records and proposes.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use base::{Error, Result};
use cstore::{FactoryDefinitionRecord, FactoryDefinitionRecordStatus as Status, Profile, Project, Role};
use ctx::Ctx;
use domain::{Code, ensure};
use jsjson::{Object, Value, obj};
use platform::Context;
use profile::{
    DefinitionProjects, ExtensionsRefused, FactoryDefinitions, HeldDefinition, LoopObserver, PullRefresher,
    RecordProposal, SharedReads, ensure_candidate_content, ensure_no_extensions, factory_definition_record_id,
    factory_loop_record_id, validated_workflow,
};
use profile_candidate::{UI_TEST_WITHOUT_PREVIEW, parse_candidate};
use records::{Entry, put};
use replaytest::failure;

use crate::provider::Question;
use crate::support::{ADMIN, World, objects, observation, read, recording};

/// The projects feature: it stores a candidate as an administrator's revision does, and answers the holds and the batch
/// pull requests a test sets.
struct Projects {
    context: Arc<Context>,
    rules: Mutex<Rules>,
}

#[derive(Default)]
struct Rules {
    /// Why a definition is held; None when none is.
    hold: Option<String>,
    batch_pulls: Vec<String>,
    /// Fails the next candidates.
    refusal: Option<Error>,
    judged: Vec<HeldDefinition>,
    /// How many candidates were stored.
    proposed: usize,
}

#[async_trait]
impl DefinitionProjects for Projects {
    async fn propose(
        &self,
        ctx: &Ctx,
        actor_id: &str,
        project_id: &str,
        candidate: &Object,
        expected: f64,
        record: &RecordProposal<'_>,
    ) -> Result<Entry<FactoryDefinitionRecord>> {
        if let Some(refusal) = self.rules().refusal.clone() {
            return Err(refusal);
        }
        let candidate = &parse_candidate(&candidate.into()).map_err(|_| Code::InvalidInput.error())?;
        ensure_no_extensions(&read::<Vec<String>>(candidate.member("extensions")))?;
        let workflow = &jsjson::to_value(&validated_workflow(candidate)?)?;
        let context = &*self.context;
        let stored = context.write(ctx, actor_id, project_id, "profile.created", project_id, |ctx| async move {
            let project = context.project(&ctx, actor_id, project_id, Role::Admin).await?;
            ensure(project.revision == expected, Code::Conflict)?;
            ensure_candidate_content(&ctx, context, project_id, candidate).await?;
            let mut profile = context.new_entity(project_id)?.object();
            for (member, value) in candidate.iter() {
                profile.set(member, value);
            }
            profile.set("workflow", workflow).set("compatible", true).set("validated", true);
            let profile = put::<Profile>(&ctx, &*context.store, profile, 0.0).await?;
            record(ctx, profile.value.id).await
        });
        let stored = stored.await?;
        self.rules().proposed += 1;
        Ok(stored)
    }

    async fn definition_hold(&self, _: &Ctx, _: &str, definition: &HeldDefinition) -> Result<Option<String>> {
        let mut rules = self.rules();
        rules.judged.push(definition.clone());
        Ok(rules.hold.clone())
    }

    async fn batch_pulls_to_read(&self, _: &Ctx, _: &str) -> Result<Vec<String>> {
        Ok(self.rules().batch_pulls.clone())
    }
}

impl Projects {
    fn rules(&self) -> std::sync::MutexGuard<'_, Rules> {
        self.rules.lock().unwrap()
    }
}

/// The delivery feature: it notes the pull requests it reads.
#[derive(Default)]
struct Delivery {
    failure: Mutex<Option<Code>>,
    read: Mutex<Vec<String>>,
}

#[async_trait]
impl PullRefresher for Delivery {
    async fn refresh(&self, _: &Ctx, _: &str, _: &str, pull_id: &str) -> Result<()> {
        self.read.lock().unwrap().push(pull_id.to_owned());
        match *self.failure.lock().unwrap() {
            Some(code) => Err(code.error()),
            None => Ok(()),
        }
    }
}

/// The factory loop feature: it notes what each observation is given.
#[derive(Default)]
struct Loop(Mutex<Vec<LoopObservation>>);

#[derive(Debug, PartialEq)]
struct LoopObservation {
    project_id: String,
    /// Whether the pass had read the source.
    has_source: bool,
    /// Whether the loop's definition had a record before that.
    has_record: bool,
}

#[async_trait]
impl LoopObserver for Loop {
    async fn observe(
        &self,
        _: &Ctx,
        _: &str,
        project_id: &str,
        shared: &SharedReads,
        previous: Option<Entry<FactoryDefinitionRecord>>,
    ) -> Result<()> {
        self.0.lock().unwrap().push(LoopObservation {
            project_id: project_id.to_owned(),
            has_source: shared.source().is_some(),
            has_record: previous.is_some(),
        });
        Ok(())
    }
}

struct Scene {
    world: World,
    projects: Arc<Projects>,
    delivery: Arc<Delivery>,
    factory_loop: Arc<Loop>,
    definitions: FactoryDefinitions,
}

impl Scene {
    /// Holds what a recorded observation started from; None skips the test.
    async fn of(name: &str) -> Option<Scene> {
        let world = World::of(observation(name)).await?;
        let projects = Arc::new(Projects { context: world.context.clone(), rules: Mutex::default() });
        let (delivery, factory_loop) = (Arc::<Delivery>::default(), Arc::<Loop>::default());
        let definitions = FactoryDefinitions::new(
            world.context.clone(),
            projects.clone(),
            delivery.clone(),
            factory_loop.clone(),
        );
        Some(Scene { world, projects, delivery, factory_loop, definitions })
    }

    async fn observe(&self) -> Result<Entry<FactoryDefinitionRecord>> {
        let World { ctx, project_id, .. } = &self.world;
        self.definitions.observe(ctx, ADMIN, project_id, &SharedReads::default()).await
    }

    async fn observed(&self) -> Entry<FactoryDefinitionRecord> {
        self.observe().await.expect("an observation")
    }

    /// The stored record of the project's definition.
    async fn record(&self) -> Option<Entry<FactoryDefinitionRecord>> {
        self.world.stored(&factory_definition_record_id(&self.world.project_id)).await
    }

    /// Changes the active profile as another writer does.
    async fn edit_active_profile(&self, edit: impl FnOnce(Object) -> Object) {
        let active = self.world.record::<Profile>(&self.world.project().await.value.profile_id).await;
        self.world.put::<Profile>(&edit(active.object().clone())).await;
    }

    /// Commits the recorded definition with a UI test added.
    async fn commit_with_ui_test(&self) {
        let definition = self.world.provider.definition();
        let front = definition.strip_suffix("---\n").expect("a definition without a body");
        self.world.provider.commit(&"d".repeat(40), Some(&format!("{front}{UI_TEST}---\n")));
    }
}

const UI_TEST: &str = "uiTest:
  seed: [node, seed.mjs]
  accounts:
    member:
      username: member@example.test
      password: local-only-pass
  login:
    route: /login
    username: { by: name, name: Email }
    password: { by: name, name: Password }
    submit: { by: role, role: button, name: Sign in }
";

/// The polling interval's lower bound since it was raised from the 10 seconds of the recording.
const POLL_FLOOR_MS: f64 = 60_000.0;

/// A recorded observation under the raised bound: an interval that was moved up to the earlier one, as applied and as
/// reported, moves up to this one. No recorded definition writes an interval between the two.
fn under_the_raised_poll_floor(record: &Object) -> Object {
    let mut record = record.clone();
    let raise = |of: &mut Object, member: &str| {
        if let Some(interval) = of.number(member) {
            of.set(member, interval.max(POLL_FLOOR_MS));
        }
    };
    if let Some(operations) = record.object_mut("operations") {
        raise(operations, "pollIntervalMs");
    }
    let adjusted = record.get_mut("adjusted").and_then(Value::as_array_mut).expect("the adjustments");
    for entry in adjusted.iter_mut().filter_map(Value::as_object_mut) {
        if entry.text("key") == "polling.interval_ms" {
            raise(entry, "value");
        }
    }
    record
}

/// The record with the id of a new candidate, which is random, set aside.
fn without_candidate_id(record: &Object) -> String {
    let mut record = record.clone();
    if record.truthy("profileId") {
        record.set("profileId", "a profile");
    }
    record.to_json()
}

#[tokio::test(flavor = "multi_thread")]
async fn every_observation_records_as_recorded() {
    for case in objects(recording(), "observations") {
        let name = case.text("name");
        let Some(scene) = Scene::of(&name).await else { return };
        let observed = scene.observed().await;
        let recorded = under_the_raised_poll_floor(case.object("record").expect("a record"));
        assert_eq!(without_candidate_id(observed.object()), without_candidate_id(&recorded), "{name}");
        assert_eq!(scene.record().await.expect("a record").object(), observed.object(), "{name}");
        let profiles = case.array("profiles").expect("the profiles").len();
        assert_eq!(scene.world.list::<Profile>().await.len(), profiles, "{name}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_definition_becomes_one_candidate_and_leaves_the_active_profile() {
    let Some(scene) = Scene::of("a new body").await else { return };
    let before = scene.world.project().await;
    let proposed = scene.observed().await.value;
    assert_eq!((proposed.status, proposed.profile_id.is_some()), (Status::Proposed, true));
    assert_eq!(scene.world.project().await.value.profile_id, before.value.profile_id);

    let definition = scene.world.provider.definition();
    scene.world.provider.commit(&"c".repeat(40), Some(&definition));
    let again = scene.observed().await.value;
    assert_eq!((again.status, again.profile_id), (Status::Unchanged, proposed.profile_id));
    assert_eq!(scene.projects.rules().proposed, 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_commit_is_read_once_under_one_active_profile() {
    let Some(scene) = Scene::of("operational settings only").await else { return };
    let first = scene.observed().await;
    let second = scene.observed().await;
    assert_eq!(second.object(), first.object());
    assert_eq!(scene.world.provider.repository().reads.len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_definition_an_improvement_batch_changed_is_held_until_the_batch_lets_it_go() {
    let Some(scene) = Scene::of("a new body").await else { return };
    scene.projects.rules().batch_pulls = vec!["pull-1".to_owned()];
    *scene.delivery.failure.lock().unwrap() = Some(Code::ProviderUnavailable);
    let unread = scene.observe().await.expect_err("an unread pull request");
    assert_eq!(failure(&unread), "provider_unavailable");
    assert!(scene.record().await.is_none());

    *scene.delivery.failure.lock().unwrap() = None;
    scene.projects.rules().hold = Some("held for the batch".to_owned());
    let held = scene.observed().await.value;
    let digest = held.digest.clone().expect("a digest");
    assert_eq!((held.status, held.profile_id), (Status::Held, None));
    assert_eq!(held.problems, ["held for the batch"]);
    assert_eq!(held.held_digests, Some(vec![digest.clone()]));
    assert_eq!(scene.projects.rules().proposed, 0);
    assert_eq!(*scene.delivery.read.lock().unwrap(), ["pull-1", "pull-1"]);
    let judged = scene.projects.rules().judged.last().cloned().expect("a judged definition");
    assert!(judged.content_digest.is_some());
    assert_eq!((judged.profile_id, judged.branch_digest), (None, Some(digest.clone())));
    assert_eq!(judged.digest, digest);

    // The same commit is read again once no batch holds its definition.
    scene.projects.rules().hold = None;
    let released = scene.observed().await.value;
    assert_eq!((released.status, released.held_digests), (Status::Proposed, Some(vec![digest])));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_read_that_lands_late_leaves_the_record_another_process_wrote() {
    let Some(scene) = Scene::of("operational settings only").await else { return };
    let World { ctx, context, project_id, .. } = &scene.world;
    let (ctx, project_id) = (ctx.clone(), project_id.clone());
    let other = FactoryDefinitions::new(
        context.clone(),
        scene.projects.clone(),
        scene.delivery.clone(),
        scene.factory_loop.clone(),
    );
    let written = Arc::<Mutex<Option<Object>>>::default();
    let kept = written.clone();
    let observation = async move {
        let record = other.observe(&ctx, ADMIN, &project_id, &SharedReads::default()).await;
        *kept.lock().unwrap() = Some(record.expect("an observation").object().clone());
    };
    scene.world.provider.repository().before = Some((Question::Probe, Box::pin(observation)));
    assert_eq!(failure(&scene.observe().await.expect_err("a late read")), "conflict");
    let written = written.lock().unwrap().take().expect("the other's record");
    assert_eq!(*scene.record().await.expect("a record").object(), written);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refused_candidate_is_recorded_and_a_race_is_not() {
    let Some(scene) = Scene::of("a new body").await else { return };
    scene.projects.rules().refusal = Some(Code::Conflict.error());
    assert_eq!(failure(&scene.observe().await.expect_err("a race")), "conflict");
    assert!(scene.record().await.is_none());

    scene.projects.rules().refusal = Some(Error::new(ExtensionsRefused));
    let refused = scene.observed().await.value;
    assert_eq!((refused.status, refused.profile_id), (Status::Invalid, None));
    assert_eq!(refused.problems, ["프로파일 검증을 통과하지 못했습니다 (not_ready)."]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_workflow_bound_to_stale_evidence_keeps_a_definition_from_becoming_a_candidate() {
    let Some(scene) = Scene::of("a new body").await else { return };
    let references = obj! {
        "baseline" => obj! { "id" => "baseline-gone", "revision" => 1, "sourceSha" => "a".repeat(40) },
        "adrs" => Vec::<Value>::new(), "contextIds" => Vec::<Value>::new(), "ruleIds" => Vec::<Value>::new(),
        "decisions" => Vec::<Value>::new(),
    };
    let bind = |mut profile: Object| {
        profile.object_mut("workflow").expect("a workflow").set("references", references);
        profile
    };
    scene.edit_active_profile(bind).await;
    let stale = scene.observed().await;
    assert_eq!(stale.value.status, Status::Invalid);
    assert_eq!(
        stale.value.problems,
        [
            "활성 워크플로우가 참조하는 기준선이 현재 기준 브랜치와 맞지 않아 워크플로우 호환을 확인할 수 없습니다. 참조를 갱신한 프로파일 개정이 필요합니다."
        ]
    );
    assert_eq!(scene.projects.rules().proposed, 0);
    // That lasts, so the same commit is not read again.
    assert_eq!(scene.observed().await.object(), stale.object());
    assert_eq!(scene.world.provider.repository().reads.len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_ui_test_needs_the_preview_its_application_starts_from() {
    let name = "operational settings only";
    let Some(scene) = Scene::of(name).await else { return };
    let active = scene.world.project().await.value.profile_id;
    scene.commit_with_ui_test().await;
    let refused = scene.observed().await.value;
    assert_eq!((refused.status, refused.profile_id), (Status::Invalid, None));
    assert_eq!(refused.problems, [format!("프로파일 후보 factory.uiTest: {UI_TEST_WITHOUT_PREVIEW}")]);
    assert_eq!(scene.projects.rules().proposed, 0);
    assert_eq!(scene.world.project().await.value.profile_id, active);
    assert_eq!(scene.world.list::<Profile>().await.len(), 1);

    let scene = Scene::of(name).await.unwrap();
    let active = scene.world.project().await.value.profile_id;
    let preview = obj! { "command" => vec!["node", "app.mjs"], "port" => 4100, "routes" => vec!["/login"] };
    scene.edit_active_profile(|profile| profile.with("factory", obj! { "preview" => preview })).await;
    scene.commit_with_ui_test().await;
    let proposed = scene.observed().await;
    assert_eq!(proposed.value.status, Status::Proposed);
    let recorded = under_the_raised_poll_floor(observation(name).object("record").expect("a record"));
    assert_eq!(proposed.object().member("operations"), recorded.member("operations"));
    assert_eq!(scene.world.project().await.value.profile_id, active);

    let candidate = scene.world.record::<Profile>(&proposed.value.profile_id.expect("a candidate")).await;
    let factory = candidate.value.factory.expect("the factory settings");
    assert!(factory.preview.is_some());
    let ui_test = factory.ui_test.expect("a UI test");
    assert_eq!(ui_test.seed.as_deref(), Some(&["node".to_owned(), "seed.mjs".to_owned()][..]));
    assert_eq!(ui_test.login.expect("a login").route, "/login");
    let accounts = ui_test.accounts.expect("the accounts");
    let member = accounts.get("member").expect("the member's account");
    assert_eq!((&*member.username, &*member.password), ("member@example.test", "local-only-pass"));
}

#[tokio::test(flavor = "multi_thread")]
async fn an_active_project_is_observed_at_most_once_a_minute() {
    let Some(scene) = Scene::of("absent").await else { return };
    let ctx = &scene.world.ctx;
    let observe_all = async |until| scene.definitions.observe_all(ctx, until).await.expect("a pass");
    let observations = || scene.factory_loop.0.lock().unwrap().len();

    observe_all(Some(scene.world.context.now())).await;
    assert!(scene.record().await.is_none());
    assert_eq!(observations(), 0);

    observe_all(None).await;
    let first = scene.record().await.expect("a record");
    let project_id = scene.world.project_id.clone();
    let expected = LoopObservation { project_id, has_source: true, has_record: false };
    assert_eq!(*scene.factory_loop.0.lock().unwrap(), [expected]);

    scene.world.advance(59_999);
    observe_all(None).await;
    assert_eq!(observations(), 1);

    // A failed observation of the product's definition leaves its record, and the loop's is made nevertheless.
    scene.world.advance(2);
    scene.world.provider.commit(&"d".repeat(40), None);
    scene.world.provider.repository().snapshot_failure = Some(Code::ProviderUnavailable);
    observe_all(None).await;
    assert_eq!(observations(), 2);
    assert_eq!(scene.record().await.expect("a record").object(), first.object());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_project_that_is_paused_or_without_a_human_administrator_is_not_observed() {
    let Some(scene) = Scene::of("absent").await else { return };
    let project = scene.world.project().await;
    scene.world.put::<Project>(&project.object().clone().with("status", "paused")).await;
    scene.definitions.observe_all(&scene.world.ctx, None).await.expect("a pass");
    assert!(scene.record().await.is_none());

    let scene = Scene::of("absent").await.unwrap();
    let admin = scene.world.record::<cstore::User>(ADMIN).await;
    scene.world.put::<cstore::User>(&admin.object().clone().with("agent", true)).await;
    scene.definitions.observe_all(&scene.world.ctx, None).await.expect("a pass");
    assert!(scene.record().await.is_none());
    assert_eq!(*scene.factory_loop.0.lock().unwrap(), []);
}

#[test]
fn each_goal_has_a_record_of_its_own() {
    let absent = observation("absent");
    let recorded = absent.object("record").expect("a record").text("id");
    assert_eq!(factory_definition_record_id(&absent.text("project")), recorded);
    assert_ne!(factory_loop_record_id("p"), factory_definition_record_id("p"));
    assert_eq!(factory_loop_record_id("p").len(), 32);
}
