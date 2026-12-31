use std::io::Write;
use std::sync::LazyLock;

use async_trait::async_trait;
use base::Result;
use connectors::source::{Authority, Credential, Port};
use cstore::{Provider, RemotePull, RemotePullState, SourceConnection, User};
use ctx::Ctx;
use domain::{Code, code_of};
use flate2::{Compression, write::GzEncoder};
use jsjson::{Object, Value, obj, to_value};
use replaytest::ports::{Answer, Bystander, Case, Fixture, Question, Rules, World, replay};
use store::{Kind, atomic};

fn user(id: &str, revision: i64, name: &str) -> Object {
    obj! {
        "id" => id, "projectId" => "installation", "revision" => revision, "createdAt" => 10, "updatedAt" => 10,
        "name" => name, "operator" => false, "enabled" => true,
    }
}

fn pull() -> RemotePull {
    RemotePull::new(RemotePullState::Open)
}

/// One recorded call: `admin` registers a user after reading two branches at once and cancelling a merge, during which
/// someone else renamed `admin`.
fn recorded() -> Vec<u8> {
    let branch = |name: &str, now: i64| {
        obj! { "operation" => "readBranch", "input" => vec![name], "answer" => format!("head of {name}"), "now" => now }
    };
    let cancelled = obj! {
        "operation" => "cancelMerge", "input" => vec![to_value(&pull()).expect("a pull request")],
        "answer" => Value::Null, "authorized" => "ok", "afterAnswer" => 1, "now" => 40,
    };
    let audit = |action: &str| {
        obj! {
            "projectId" => "installation", "actorId" => "admin", "action" => action, "targetId" => "1", "at" => 40,
        }
    };
    let case = obj! {
        "test" => "registration", "call" => "register", "now" => 20,
        "source" => vec![branch("main", 35), branch("develop", 30), cancelled],
        "before" => 0, "after" => 2, "result" => user("1", 1, "Person"), "failure" => Value::Null,
        "audits" => vec![audit("user.renamed"), audit("user.registered")],
    };
    let state = |users: &[usize]| obj! { "users" => users.iter().map(|at| Value::from(*at)).collect::<Value>() };
    let records = [user("admin", 1, "Admin"), user("admin", 2, "Renamed"), user("1", 1, "Person")];
    let recording = obj! {
        "records" => records.iter().map(|record| Value::from(record.to_json())).collect::<Value>(),
        "states" => vec![state(&[0]), state(&[1, 2]), state(&[1, 2])],
        "secrets" => Object::new(),
        "cases" => vec![case],
    };
    let mut gzip = GzEncoder::new(Vec::new(), Compression::fast());
    gzip.write_all(recording.to_json().as_bytes()).expect("a write to memory");
    gzip.finish().expect("a write to memory")
}

static FIXTURE: LazyLock<Fixture> = LazyLock::new(|| {
    let rules = Rules {
        kinds: &[Kind::Users],
        created: &[Kind::Users],
        own_actions: Some(&["user.registered"]),
        configure: |all| all,
        asked: |_, input| input,
    };
    Fixture::read(&recorded(), rules)
});

fn provider() -> (SourceConnection, Credential) {
    (SourceConnection::new(Provider::Github), Credential { token: "token".to_owned(), username: None })
}

async fn read_branch(world: &World, branch: &str) -> Result<Option<String>> {
    let (connection, credential) = provider();
    world.recording.read_branch(&world.ctx, &connection, &credential, branch).await
}

async fn cancel_merge(world: &World, authority: &dyn Authority) -> Result<()> {
    let (connection, credential) = provider();
    world.recording.cancel_merge(&world.ctx, &connection, &credential, &pull(), authority).await
}

async fn granted(_: Ctx) -> Result<()> {
    Ok(())
}

async fn register(_: &Case, world: &World) -> Result<Answer> {
    // In another order than recorded.
    for branch in ["develop", "main"] {
        assert_eq!(read_branch(world, branch).await?, Some(format!("head of {branch}")));
    }
    assert_eq!(world.time.now(), 35, "the time of the latest answer");
    cancel_merge(world, &granted).await?;
    let store = &*world.context.store;
    let user = atomic(store, &world.ctx, |ctx| async move {
        let now = world.context.now();
        let record = user("ours", 0, "Person").with("createdAt", 10);
        let user = records::put::<User>(&ctx, store, record, 0.0).await?;
        store.audit(&ctx, "installation", "admin", "user.registered", "ours", now)?;
        Ok(user)
    });
    Ok(Answer::Record(Kind::Users, user.await?.object().clone()))
}

/// The provider's answer came with a renamed `admin`, but not with the new user, which the service writes itself, and the
/// audit entry of the renaming is not the service's.
#[tokio::test(flavor = "multi_thread")]
async fn a_call_that_does_the_same_again_differs_in_nothing() {
    let differences = replay(&FIXTURE, |_| true, register).await;
    assert_eq!(differences, Vec::<String>::new());
}

#[tokio::test(flavor = "multi_thread")]
async fn what_was_asked_otherwise_or_not_at_all_is_a_difference() {
    let Some(world) = World::start(&FIXTURE, &FIXTURE.cases[0]).await else { return };
    read_branch(&world, "main").await.expect("the recorded answer");
    read_branch(&world, "main").await.expect_err("the answer was given");
    let [again] = world.recording.unexpected().try_into().expect("one difference");
    assert!(
        again.starts_with("readBranch was asked otherwise: [\"main\"]\n recorded and given [\"main\"]"),
        "{again}"
    );
    let [_, develop, merge] = world.recording.differences().try_into().expect("three differences");
    assert_eq!(develop, "readBranch was not asked: [\"develop\"]");
    assert!(merge.starts_with("cancelMerge was not asked: "), "{merge}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refused_authority_fails_the_write_and_is_a_difference() {
    let Some(world) = World::start(&FIXTURE, &FIXTURE.cases[0]).await else { return };
    let refused = |_: Ctx| async { Err(Code::Forbidden.error()) };
    let failure = cancel_merge(&world, &refused).await.expect_err("the write is refused");
    assert_eq!(code_of(&failure), Code::Forbidden);
    let [difference] = world.recording.unexpected().try_into().expect("one difference");
    assert!(difference.starts_with("the authority for cancelMerge was Err("), "{difference}");
    let admin = world.records().await.object(Kind::Users, "admin");
    assert_eq!(admin.text("name"), "Admin", "nothing came with the answer");
}

/// A provider that answers one branch itself.
struct Develop;

#[async_trait]
impl Bystander for Develop {
    async fn asked(&self, question: Question<'_>) -> Option<Result<Value>> {
        assert!(question.is_recorded);
        (question.input.to_json() == r#"["develop"]"#).then(|| Ok("another head".into()))
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_bystander_answers_before_the_recording() {
    let Some(world) = World::start(&FIXTURE, &FIXTURE.cases[0]).await else { return };
    world.recording.watch(std::sync::Arc::new(Develop));
    assert_eq!(read_branch(&world, "develop").await.expect("its answer").as_deref(), Some("another head"));
    assert_eq!(read_branch(&world, "main").await.expect("the recorded answer").as_deref(), Some("head of main"));
}

#[tokio::test(flavor = "multi_thread")]
async fn an_edited_record_keeps_its_revision() {
    let Some(world) = World::start(&FIXTURE, &FIXTURE.cases[0]).await else { return };
    world
        .edit(|_, record| {
            record.set("name", "Edited");
        })
        .await;
    assert_eq!(world.user("admin").await.name, "Edited");
    assert_eq!(world.records().await.object(Kind::Users, "admin"), user("admin", 1, "Edited"));
}
