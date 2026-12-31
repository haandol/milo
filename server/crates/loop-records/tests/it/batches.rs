//! Which definitions an improvement batch holds, which of its pull requests are read before that is judged, and when it
//! stops being in effect.

use std::sync::Arc;

use async_trait::async_trait;
use base::Result;
use cstore::Run;
use domain::{Code, FACTORY_PATH, Failure};
use factory_loop_domain::CommitAncestry;
use jsjson::{Object, Value, obj};
use loop_records::{ProfileSwitch, batch_pulls_to_read, is_definition_held, record_deactivations};
use platform::{Context, Dependencies};
use profile::HeldDefinition;
use records::listed;
use store::{Kind, atomic};

use crate::support::{CALLS, World, records_before};

/// The digest of the definition the batch's commit wrote and its bundle compared.
const BATCHS: &str = "ce6c936cf5eab723a24a05339ffbbe855a0917dfa5aee384e06023fbc3f98058";

/// The digest of a person's definition, written after the batch started and before its merge.
const PERSONS: &str = "0ea3459723f540c2cf99852d486a30aa21d93791518a3c22e4d4ca433ea44482";

/// A project with one improvement batch, whose pull request changed `MILO.md` and was merged and whose bundle waits for
/// its decision.
#[derive(Clone)]
struct Project(Vec<(Kind, Object)>);

impl Project {
    fn recorded() -> Project {
        let test = "activates the never applied candidate of it once a person merged and reverted";
        Project(records_before(CALLS.find(test, "observe", 1)))
    }

    fn with(
        mut self,
        is_meant: impl Fn(Kind, &Object) -> bool,
        edit: impl FnOnce(&mut Object) -> &mut Object,
    ) -> Project {
        let mut meant = self.0.iter_mut().filter(|(kind, record)| is_meant(*kind, record));
        let (_, record) = meant.next().expect("the record to change");
        edit(record);
        assert!(meant.next().is_none(), "more than one record to change");
        self
    }

    fn with_batch(self, edit: impl FnOnce(&mut Object) -> &mut Object) -> Project {
        self.with(
            |kind, record| kind == Kind::Runs && record.has("improvement"),
            |run| edit(run.object_mut("improvement").expect("an improvement")),
        )
    }

    /// The batch with this in place of the one file change of its commit.
    fn with_commit(self, path: &str, content: &str) -> Project {
        self.with_batch(|batch| {
            let changes = batch.get_mut("commit").and_then(Value::as_array_mut).expect("a commit");
            changes[0].as_object_mut().expect("a change").set("path", path).set("content", content)
        })
    }

    fn with_pull(self, state: &str, merge_commit: Option<&str>) -> Project {
        self.with(
            |kind, record| kind == Kind::Pulls && record.text("logicalKey").starts_with("improvement:"),
            |pull| {
                let remote = pull.object_mut("remote").expect("a remote");
                remote.set("state", state).set("mergeCommitSha", Value::or_undefined(merge_commit))
            },
        )
    }

    fn with_bundle(self, status: &str) -> Project {
        self.with(|kind, _| kind == Kind::Evolutions, |bundle| bundle.set("status", status))
    }

    /// The bundle adopted, with the profile it activated.
    fn with_activation(self, profile_id: &str) -> Project {
        let activation = obj! {
            "baselineId" => "baseline", "ontologyId" => Value::Null, "profileId" => profile_id, "sourceSha" => "sha",
        };
        self.with_bundle("adopted")
            .with(|kind, _| kind == Kind::Evolutions, |bundle| bundle.set("activation", activation))
    }

    fn with_profile(self, digest: &str, edit: impl FnOnce(&mut Object) -> &mut Object) -> Project {
        self.with(|kind, record| kind == Kind::Profiles && holds(record, digest), edit)
    }

    /// The profile that holds the definition, with this member of its source.
    fn with_source(self, digest: &str, member: &str, value: &str) -> Project {
        self.with_profile(digest, |profile| profile.object_mut("source").expect("a source").set(member, value))
    }

    fn with_held_digests(self, digests: &[&str]) -> Project {
        let is_product =
            |kind, record: &Object| kind == Kind::FactoryDefinitions && record.text("goal") == "product";
        self.with(is_product, |record| record.set("heldDigests", digests))
    }

    fn id(&self) -> String {
        self.0.iter().find(|(kind, _)| *kind == Kind::Projects).expect("the project").1.text("id")
    }

    fn profile_id(&self, digest: &str) -> String {
        let is_of = |(kind, record): &&(Kind, Object)| *kind == Kind::Profiles && holds(record, digest);
        self.0.iter().find(is_of).expect("the profile").1.text("id")
    }
}

fn holds(profile: &Object, digest: &str) -> bool {
    profile.object("source").is_some_and(|source| source.text("digest") == digest)
}

/// What the provider answers of whether a candidate's commit holds the merge.
#[derive(Clone, Copy)]
enum History {
    Answers(Option<bool>),
    Fails,
    /// It must not be asked.
    Unasked,
}

#[async_trait]
impl CommitAncestry for History {
    async fn contains(&self, version: &str, commit: &str) -> Result<Option<bool>> {
        match self {
            History::Answers(answer) => Ok(*answer),
            History::Fails => Err(Code::ProviderUnavailable.into()),
            History::Unasked => panic!("asked whether {version} holds {commit}"),
        }
    }
}

/// The definition with the digest, which is not what the default branch holds.
fn definition(digest: &str) -> HeldDefinition {
    HeldDefinition { digest: digest.to_owned(), profile_id: None, branch_digest: None, content_digest: None }
}

fn on_branch(digest: &str) -> HeldDefinition {
    HeldDefinition { branch_digest: Some(digest.to_owned()), ..definition(digest) }
}

impl World {
    async fn holds(&self, project: Project, definition: &HeldDefinition, history: History) -> Result<bool> {
        let project_id = project.id();
        self.hold(project.0).await;
        is_definition_held(&self.ctx, &*self.store, &project_id, definition, &history).await
    }
}

#[tokio::test]
async fn what_a_batch_wrote_or_compared_is_held_whatever_became_of_the_batch() {
    let Some(world) = World::start().await else { return };
    let project = Project::recorded;
    let rows = [
        ("merged and waiting", project()),
        ("not merged as far as Milo knows", project().with_pull("open", None)),
        ("rejected", project().with_bundle("rejected")),
        ("written and never compared", project().with_source(BATCHS, "path", "docs/MILO.md")),
        ("compared, then written otherwise", project().with_commit(FACTORY_PATH, "Another.\n")),
        (
            "compared by a bundle that another one replaced",
            project()
                .with_commit(FACTORY_PATH, "Another.\n")
                .with_batch(|batch| batch.set("evolutionId", Value::Undefined)),
        ),
    ];
    for (name, project) in rows {
        assert!(world.holds(project, &definition(BATCHS), History::Unasked).await.unwrap(), "{name}");
    }

    let of_provider = HeldDefinition { content_digest: Some(BATCHS.to_owned()), ..definition("blob-of-provider") };
    assert!(world.holds(project(), &of_provider, History::Unasked).await.unwrap());
    assert!(!world.holds(project(), &definition("another"), History::Unasked).await.unwrap());
    let elsewhere = project().with_commit("docs/guide.md", "A guide.\n");
    assert!(!world.holds(elsewhere, &definition(BATCHS), History::Unasked).await.unwrap());
}

#[tokio::test]
async fn a_definition_the_project_had_before_the_batch_stays_selectable() {
    let Some(world) = World::start().await else { return };
    let project = Project::recorded;
    let rows = [
        ("in a profile", project().with_profile(BATCHS, |profile| profile.set("createdAt", 1))),
        ("as what its work started from", project().with_batch(|batch| batch.set("baseDefinition", BATCHS))),
    ];
    for (name, project) in rows {
        assert!(!world.holds(project, &on_branch(BATCHS), History::Unasked).await.unwrap(), "{name}");
    }
}

#[tokio::test]
async fn only_the_very_profile_an_adopted_bundle_activated_is_selected_again() {
    let Some(world) = World::start().await else { return };
    let project = Project::recorded().with_bundle("adopted");
    let activated = project.profile_id(BATCHS);
    let under = |profile_id: &str| HeldDefinition { profile_id: Some(profile_id.to_owned()), ..definition(BATCHS) };
    assert!(!world.holds(project.clone(), &under(&activated), History::Unasked).await.unwrap());
    assert!(world.holds(project, &under("another-profile"), History::Unasked).await.unwrap());
    let waiting = Project::recorded();
    assert!(world.holds(waiting, &under(&activated), History::Unasked).await.unwrap());
}

#[tokio::test]
async fn what_the_branch_holds_is_the_merged_definition_until_a_candidate_is_known_to_lack_the_merge() {
    let Some(world) = World::start().await else { return };
    let project = Project::recorded;
    let restored = &on_branch(PERSONS);
    let rows = [
        ("the candidate lacks the merge", project(), History::Answers(Some(false)), false),
        ("the candidate holds the merge", project(), History::Answers(Some(true)), true),
        ("the provider cannot say", project(), History::Answers(None), true),
        ("the provider names no merge commit", project().with_pull("merged", None), History::Unasked, true),
        ("the batch is not merged", project().with_pull("open", None), History::Unasked, false),
        ("the batch was decided", project().with_bundle("rejected"), History::Unasked, false),
    ];
    for (name, project, history, is_held) in rows {
        assert_eq!(world.holds(project, restored, history).await.unwrap(), is_held, "{name}");
    }

    assert!(!world.holds(project(), &definition(PERSONS), History::Unasked).await.unwrap(), "not on the branch");
    let failed = world.holds(project(), restored, History::Fails).await.unwrap_err();
    assert_eq!(failed.find::<Failure>().map(|failure| failure.code), Some(Code::ProviderUnavailable));
}

#[tokio::test]
async fn what_an_observation_recorded_held_stays_held_after_the_decision() {
    let Some(world) = World::start().await else { return };
    let decided = Project::recorded().with_bundle("rejected").with_held_digests(&["earlier", PERSONS]);
    assert!(world.holds(decided, &on_branch(PERSONS), History::Unasked).await.unwrap());
}

#[tokio::test]
async fn only_the_open_pull_request_of_an_undecided_batch_that_changes_the_definition_is_read() {
    let Some(world) = World::start().await else { return };
    let open = || Project::recorded().with_pull("open", None);
    let project_id = open().id();
    let pull = open().0.into_iter().find(|(_, record)| record.text("logicalKey").starts_with("improvement:"));
    let pull_id = pull.expect("the batch's pull request").1.text("id");
    let rows = [
        ("open", open(), vec![pull_id]),
        ("merged", Project::recorded(), vec![]),
        ("rejected", open().with_bundle("rejected"), vec![]),
        ("changes no definition", open().with_commit("docs/guide.md", "A guide.\n"), vec![]),
    ];
    for (name, project, expected) in rows {
        world.hold(project.0).await;
        let pulls = batch_pulls_to_read(&world.ctx, &*world.store, &project_id).await.unwrap();
        assert_eq!(pulls, expected, "{name}");
    }
}

#[tokio::test]
async fn a_batch_stops_being_in_effect_once_when_another_profile_replaces_the_one_it_activated() {
    let Some(world) = World::start().await else { return };
    let World { ctx, store, .. } = &world;
    let (project, project_id) = (Project::recorded(), &Project::recorded().id());
    let activated = &project.profile_id(BATCHS);
    let replaced = &project.0.iter().find(|(kind, _)| *kind == Kind::Evolutions).expect("the bundle").1;
    let replaced = &replaced.object("before").expect("what it replaced").text("profileId");
    let context =
        &Context::new(Dependencies { clock: Arc::new(|| 7), ..Dependencies::new(store.clone()) }).unwrap();
    let deactivated = async || {
        let runs = listed::<Run>(ctx, &**store, Some(project_id)).await.unwrap();
        let mut batches = runs.iter().filter_map(|run| run.object().object("improvement"));
        batches.next().expect("the batch").member("deactivated").clone()
    };
    let switch = async |from: &str, to: &str| {
        let switch = ProfileSwitch { project_id, from, to, actor_id: "admin" };
        atomic(&**store, ctx, |ctx| async move { record_deactivations(&ctx, context, switch).await })
            .await
            .unwrap();
        deactivated().await
    };
    let ended = |to: &str, is_rollback: bool| -> Value {
        obj! { "at" => 7, "actorId" => "admin", "profileId" => to, "rollback" => is_rollback }.into()
    };

    world.hold(project.clone().with_activation(activated).0).await;
    assert_eq!(switch("another", "third").await, Value::Undefined, "it did not activate that profile");
    assert_eq!(switch(activated, activated).await, Value::Undefined, "the same profile stays active");
    assert_eq!(switch(activated, replaced).await, ended(replaced, true));
    assert_eq!(switch(activated, "third").await, ended(replaced, true), "it ended before");

    world.hold(project.clone().with_activation(activated).0).await;
    assert_eq!(switch(activated, "third").await, ended("third", false));

    world.hold(project.with_activation(activated).with_bundle("proposed").0).await;
    assert_eq!(switch(activated, replaced).await, Value::Undefined, "it was not adopted");
}
