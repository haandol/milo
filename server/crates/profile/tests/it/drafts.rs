//! The factory definition draft of a project.

use cstore::{FactoryDraft, Profile, Role, Run};
use jsjson::{Object, obj};
use profile::{DraftRejected, FactoryDrafts, factory_draft_at, factory_draft_id};
use replaytest::failure;

use crate::support::{ADMIN, World, objects, recording};

fn recorded() -> &'static Object {
    recording().object("drafts").expect("the recorded drafts")
}

/// The recorded draft's text.
fn draft_text() -> String {
    recorded().object("saved").expect("a draft").text("text")
}

fn draft(revision: i64, text: &str) -> Object {
    obj! { "revision" => revision, "text" => text }
}

struct Scene {
    world: World,
    drafts: FactoryDrafts,
}

impl Scene {
    async fn new() -> Option<Scene> {
        let world = World::of(recorded()).await?;
        let drafts = FactoryDrafts::new(world.context.clone());
        Some(Scene { world, drafts })
    }

    async fn save(&self, actor_id: &str, input: &Object) -> base::Result<Object> {
        let World { ctx, project_id, .. } = &self.world;
        Ok(self.drafts.save(ctx, actor_id, project_id, &input.into()).await?.object().clone())
    }

    async fn read(&self, actor_id: &str) -> base::Result<Option<Object>> {
        let World { ctx, project_id, .. } = &self.world;
        Ok(self.drafts.draft(ctx, actor_id, project_id).await?.map(|draft| draft.object().clone()))
    }

    async fn at(&self, revision: i64) -> Option<FactoryDraft> {
        let World { ctx, context, project_id, .. } = &self.world;
        factory_draft_at(ctx, &*context.store, project_id, revision as f64).await.expect("the kept revisions")
    }

    async fn stored(&self) -> Object {
        self.world.record::<FactoryDraft>(&factory_draft_id(&self.world.project_id)).await.object().clone()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_draft_is_stored_and_changes_nothing_else() {
    let Some(scene) = Scene::new().await else { return };
    let world = &scene.world;
    let (project, profiles) = (world.project().await, world.texts::<Profile>().await);
    assert_eq!(scene.read(ADMIN).await.unwrap(), None);
    let saved = scene.save(ADMIN, &draft(0, &draft_text())).await.expect("a draft");
    assert_eq!(saved.to_json(), recorded().member("saved").to_json());
    assert_eq!(scene.read(ADMIN).await.unwrap(), Some(saved.clone()));
    assert_eq!(world.project().await.object(), project.object());
    assert_eq!(world.texts::<Profile>().await, profiles);
    assert_eq!(world.list::<Run>().await.len(), 0);
    let id = factory_draft_id(&world.project_id);
    let audit = format!("{} admin factory_draft.saved {id} {}", world.project_id, world.context.now());
    assert_eq!(world.audits().await, std::slice::from_ref(&audit));

    // The same text again over the same revision stores nothing new.
    let again = scene.save(ADMIN, &draft(1, &draft_text())).await.expect("a draft");
    assert_eq!(again.to_json(), saved.to_json());
    assert_eq!(again.to_json(), recorded().member("again").to_json());
    assert_eq!(world.audits().await, [audit]);
}

/// A recorded refused draft, its long text made of the unit it repeats.
fn refused_draft(refusal: &Object) -> Object {
    let mut input = refusal.object("input").expect("an input").clone();
    if let Some(repeat) = input.delete("repeat") {
        let count = repeat.member("count").as_number().expect("a count") as usize;
        let unit = repeat.member("unit").as_js().expect("a unit").lossy().repeat(count);
        input.set("text", unit);
    }
    input
}

#[tokio::test(flavor = "multi_thread")]
async fn an_invalid_secret_bearing_or_stale_draft_is_refused_and_the_stored_one_stays() {
    let Some(scene) = Scene::new().await else { return };
    let saved = scene.save(ADMIN, &draft(0, &draft_text())).await.expect("a draft");
    for refusal in objects(recorded(), "refusals") {
        let recorded = refusal.object("failure").expect("a failure");
        let error = scene.save(ADMIN, &refused_draft(refusal)).await.expect_err("a refusal");
        let code = match &*recorded.text("code") {
            // The refusal of the input's own shape.
            "zod" => "invalid_input".to_owned(),
            code => code.to_owned(),
        };
        assert_eq!(failure(&error), code, "{error}");
        if let Some(rejected) = error.find::<DraftRejected>() {
            assert_eq!(rejected.to_string(), recorded.text("message"));
        }
        for secret in ["ghp_abcdefghijklmnop", "fixture-source-secret"] {
            assert!(!format!("{error} {error:?}").contains(secret), "{error}");
        }
        assert_eq!(scene.stored().await, saved, "{error}");
    }

    let text = draft_text().replacen("npm ci", "npm install", 1);
    let revised = scene.save(ADMIN, &draft(1, &text)).await.expect("a revision");
    assert_eq!(revised.to_json(), recorded().member("revised").to_json());
    assert_eq!(scene.at(1).await.expect("the first revision").text, draft_text());
    assert_eq!(scene.at(3).await, None);
}

#[tokio::test(flavor = "multi_thread")]
async fn only_an_administrator_writes_or_reads_the_draft() {
    let Some(scene) = Scene::new().await else { return };
    let saved = scene.save(ADMIN, &draft(0, &draft_text())).await.expect("a draft");
    scene.world.add_member("member", Role::Contributor).await;
    let write = scene.save("member", &draft(1, &draft_text().replacen("npm ci", "npm install", 1))).await;
    assert_eq!(failure(&write.expect_err("a refused write")), "forbidden");
    assert_eq!(failure(&scene.read("member").await.expect_err("a refused read")), "forbidden");
    assert_eq!(scene.stored().await, saved);
}

#[tokio::test(flavor = "multi_thread")]
async fn of_two_writers_over_one_revision_one_stores() {
    let Some(scene) = Scene::new().await else { return };
    let drafts =
        ["npm install", "npm ci --offline"].map(|install| draft(0, &draft_text().replacen("npm ci", install, 1)));
    let written = futures::future::join_all(drafts.iter().map(|draft| scene.save(ADMIN, draft))).await;
    let (stored, refused): (Vec<_>, Vec<_>) = written.into_iter().partition(Result::is_ok);
    assert_eq!((stored.len(), refused.len()), (1, 1));
    assert_eq!(failure(refused[0].as_ref().expect_err("a conflict")), "conflict");
    assert_eq!(scene.stored().await, *stored[0].as_ref().unwrap());
    assert!(scene.at(1).await.is_some());
    assert_eq!(scene.at(2).await, None);
}
