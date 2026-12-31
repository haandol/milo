use std::collections::BTreeMap;
use std::sync::Arc;

use base::Result;
use connectors::source::{Credential, Port, Target};
use cstore::{Provider, SourceConnection, User};
use ctx::Ctx;
use domain::Code;
use futures::FutureExt;
use jsjson::{Object, Value, obj};
use replaytest::{Answer, Case, Fixture, KINDS, RecordedSource, Records, SourceCall, Time, World, failure, replay};
use store::{Kind, atomic};

const TOKEN: &str = "provider-token";

fn user(id: &str, name: &str) -> Object {
    obj! {
        "id" => id, "projectId" => "installation", "revision" => 1, "createdAt" => 10, "updatedAt" => 10,
        "name" => name, "operator" => false, "enabled" => true,
    }
}

/// One recorded call: `admin` registers a user after the provider was asked about the repository.
fn recorded() -> Fixture {
    let probe = obj! {
        "operation" => "probe",
        "connection" => obj! {
            "provider" => "github", "origin" => "https://api.github.com", "repository" => "team/app", "branch" => "main",
        },
        "credential" => obj! { "token" => TOKEN }, "input" => Vec::<Value>::new(),
        "answer" => obj! { "repository" => "team/app", "branchSha" => "abc" }, "failure" => Value::Null, "now" => 30,
    };
    let case = obj! {
        "test" => "registration", "service" => "users", "call" => "register",
        "args" => obj! { "actor" => obj! { "id" => "admin" }, "name" => "Person" },
        "now" => 20, "origins" => vec!["https://api.github.com"], "concurrency" => 2,
        "source" => vec![probe],
        "hooks" => vec![obj! { "hook" => "onRegistered", "args" => obj! { "id" => "1" } }],
        "secrets" => vec![obj! {
            "projectId" => "project", "id" => "credential", "credential" => obj! { "token" => TOKEN },
        }],
        "sensitive" => vec!["sensitive-value"],
        "before" => 0, "after" => 1,
        "audits" => vec![obj! {
            "projectId" => "installation", "actorId" => "admin", "action" => "user.registered", "targetId" => "1",
            "at" => 30,
        }],
        "result" => user("1", "Person"), "failure" => Value::Null,
    };
    let case: Case = jsjson::from_value(case.into()).expect("a case");
    let state = |users: &[usize]| BTreeMap::from([("users".to_owned(), users.to_vec())]);
    let records = vec![user("admin", "Admin").to_json(), user("1", "Person").to_json()];
    Fixture::new(records, vec![state(&[0]), state(&[0, 1])], vec![case])
}

fn connection() -> SourceConnection {
    SourceConnection {
        origin: "https://api.github.com".to_owned(),
        repository: "team/app".to_owned(),
        branch: "main".to_owned(),
        ..SourceConnection::new(Provider::Github)
    }
}

/// Makes the recorded call, or one with the mistake that its arguments name.
async fn register(case: &Case, world: &World) -> Result<Answer> {
    let mistake = &*case.args.text("mistake");
    let made = |name: &str| mistake == name;
    if !made("asks nothing") {
        let token = world.store.secret(&world.ctx, "project", "credential").await?.token;
        let token = if made("another credential") { "other".to_owned() } else { token };
        let mut connection = connection();
        if made("another branch") {
            connection.branch = "develop".to_owned();
        }
        let source = world.context.source.as_ref().expect("the source");
        source.probe(&world.ctx, Target::from(&connection), &Credential { token, username: None }).await?;
    }
    if made("fails") {
        Err(Code::Conflict.error())?;
    }
    let name = if made("another name") { "Somebody" } else { "Person" };
    let actor_id = &case.actor_id();
    let store = &*world.context.store;
    let user = atomic(store, &world.ctx, |ctx| async move {
        let now = world.context.now();
        let record = user("ours", name).with("revision", 0).with("createdAt", 10);
        let user = records::put::<User>(&ctx, store, record, 0.0).await?;
        if mistake != "no audit entry" {
            store.audit(&ctx, "installation", actor_id, "user.registered", "ours", now)?;
        }
        Ok(user)
    });
    let user = user.await?;
    if !made("no hook") {
        world.hooks.note("onRegistered", "ours");
    }
    let answer = user.object().clone();
    Ok(Answer::given(if made("another answer") { answer.with("name", "") } else { answer }))
}

/// The differences found for each variant of the recorded call, in their order. A variant is a mistake the call makes, and
/// what else was recorded. None skips the test.
async fn found<const N: usize>(variants: [(&str, &dyn Fn(&mut Case)); N]) -> Option<[Vec<String>; N]> {
    storetest::Table::create().await?;
    let mut fixture = recorded();
    let case = fixture.cases.remove(0);
    fixture.cases.extend(variants.iter().enumerate().map(|(at, (mistake, recording))| {
        let mut case = case.clone();
        case.test = format!("variant {at}");
        case.args.set("mistake", *mistake);
        recording(&mut case);
        case
    }));
    let differences = replay(&fixture, |_| true, |all| all, register).await;
    Some(std::array::from_fn(|at| {
        let beginning = format!("variant {at} / register: ");
        differences.iter().filter_map(|text| text.strip_prefix(&beginning)).map(str::to_owned).collect()
    }))
}

fn as_recorded(_: &mut Case) {}

#[tokio::test(flavor = "multi_thread")]
async fn each_part_of_the_outcome_is_compared() {
    let expected: [(&str, &[&str]); 9] = [
        ("none", &[]),
        ("asks nothing", &["source: 0 calls made of [\"probe\"]", "audit entries:\n got installation admin"]),
        ("another credential", &["source call 1 probe: with another credential"]),
        ("another branch", &["source call 1 probe: https://api.github.com team/app develop github, recorded"]),
        ("another name", &["users 1:\n got", "answer:\n got"]),
        ("another answer", &["answer:\n got"]),
        ("no hook", &["hooks:\n got \nwant onRegistered 1"]),
        ("no audit entry", &["audit entries:\n got \nwant installation admin user.registered 1 30"]),
        (
            "fails",
            &["users 1 was not written", "outcome:\n got conflict\nwant an answer", "hooks:", "audit entries:"],
        ),
    ];
    let Some(found) = found(expected.map(|(mistake, _)| (mistake, &as_recorded as _))).await else { return };
    for ((mistake, wanted), differences) in expected.iter().zip(found) {
        assert_eq!(differences.len(), wanted.len(), "{mistake}: {differences:?}");
        for (difference, wanted) in differences.iter().zip(*wanted) {
            assert!(difference.starts_with(wanted), "{mistake}: {difference}");
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_recorded_failure_is_met_by_its_code() {
    let failed = |code: &'static str| {
        move |case: &mut Case| {
            case.failure = Some(code.to_owned());
            case.after = case.before;
            case.hooks.clear();
            case.audits = Some(Vec::new());
        }
    };
    let variants = ["conflict", "thrown", "forbidden"].map(failed);
    let [conflict, thrown, forbidden] = &variants;
    let found = found([("fails", conflict), ("fails", thrown), ("fails", forbidden)]).await;
    let Some([conflict, thrown, forbidden]) = found else { return };
    assert_eq!((conflict, thrown), (Vec::new(), Vec::new()));
    assert_eq!(forbidden, ["outcome:\n got conflict\nwant forbidden"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn audit_entries_are_not_compared_when_a_hook_of_the_call_wrote() {
    let hooked = |case: &mut Case| case.audits = None;
    let Some([differences]) = found([("no audit entry", &hooked)]).await else { return };
    assert_eq!(differences, Vec::<String>::new());
}

#[tokio::test(flavor = "multi_thread")]
#[should_panic(expected = "no recorded call is selected")]
async fn a_replay_of_no_call_fails() {
    let _ = replay(&recorded(), |case| case.call == "unknown", |all| all, register).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_provider_fails_as_recorded_and_refuses_what_was_not_asked() {
    let fixture = recorded();
    let mut case = fixture.find("registr", "register", 0).clone();
    let Some(world) = World::start(&fixture, &case, |all| all).await else { return };
    let (connection, credential) = (connection(), Credential { token: TOKEN.to_owned(), username: None });
    let probe = async |world: &World| world.source.probe(&world.ctx, Target::from(&connection), &credential).await;
    let answer = probe(&world).await.expect("the recorded answer");
    assert_eq!((answer.branch_sha.as_str(), world.time.now(), world.source.made()), ("abc", 30, 1));
    assert_eq!(world.source.differences(), Vec::<String>::new());

    let extra = probe(&world).await.expect_err("an extra call");
    assert_eq!(failure(&extra), "thrown: an unexpected source call");
    assert!(world.source.branch_pulls(&world.ctx, &connection, &credential, "main").await.is_err());
    assert_eq!(
        world.source.differences(),
        ["source: an extra probe call", "source: an unrecorded branchPulls call"]
    );

    case.source[0].failure = Some("provider_denied".to_owned());
    let world = World::start(&fixture, &case, |all| all).await.unwrap();
    assert_eq!(failure(&probe(&world).await.expect_err("the recorded failure")), "provider_denied");

    case.source[0].operation = "snapshot".to_owned();
    let world = World::start(&fixture, &case, |all| all).await.unwrap();
    probe(&world).await.expect_err("another call");
    assert_eq!(world.source.differences(), ["source call 1: probe, recorded snapshot"]);
}

#[tokio::test]
async fn reads_side_by_side_are_answered_in_any_order_and_each_recorded_one_once() {
    let read = |operation: &str, name: &str| SourceCall {
        operation: operation.to_owned(),
        connection: Object::new(),
        credential: store::Credential { token: TOKEN.to_owned(), ..store::Credential::default() },
        input: vec![name.into()],
        answer: format!("head of {name}").into(),
        failure: None,
        now: 30,
    };
    let calls = vec![read("readBranch", "a"), read("readBranch", "b"), read("findPull", "a")];
    let source = RecordedSource::in_any_order(calls, Time::new(30));
    let (ctx, connection) = (Ctx::background(), connection());
    let credential = Credential { token: TOKEN.to_owned(), username: None };
    for name in ["b", "a"] {
        let head = source.read_branch(&ctx, &connection, &credential, name).await.expect("the recorded answer");
        assert_eq!(head, Some(format!("head of {name}")));
    }
    assert_eq!(source.differences(), [r#"source: 2 calls made of ["readBranch", "readBranch", "findPull"]"#]);

    source.read_branch(&ctx, &connection, &credential, "a").await.expect_err("a read that is made twice");
    source.read_branch(&ctx, &connection, &credential, "b").await.expect_err("a read that is made twice");
    assert_eq!(
        source.differences(),
        ["source call 3: readBranch, recorded findPull", "source: an extra readBranch call"]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_race_runs_once_while_the_provider_answers() {
    let fixture = recorded();
    let mut case = fixture.cases[0].clone();
    case.source.push(case.source[0].clone());
    let Some(world) = World::start(&fixture, &case, |all| all).await else { return };
    let world = Arc::new(world);
    let racing = world.clone();
    let race = move || async move { racing.hooks.note("race", &racing.time.now().to_string()) }.boxed();
    world.source.during("probe", race);
    let (connection, credential) = (connection(), Credential { token: TOKEN.to_owned(), username: None });
    for _ in 0..2 {
        world.source.probe(&world.ctx, Target::from(&connection), &credential).await.expect("the recorded answer");
    }
    assert_eq!(world.hooks.all(), ["race 30"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_world_holds_what_the_call_started_from() {
    let fixture = recorded();
    let Some(world) = World::start(&fixture, &fixture.cases[0], |all| all).await else { return };
    let records: Records = world.records(&KINDS).await;
    assert_eq!(records, fixture.records(0));
    assert_eq!(records.object(Kind::Users, "admin").text("name"), "Admin");
    assert_eq!(fixture.record(1).text("name"), "Person");
    assert_eq!(world.context.now(), 20);
    assert_eq!(world.context.origins, ["https://api.github.com"]);
    let redacted = world.store.redact(&world.ctx, "project", "a sensitive-value").await.expect("the redacted text");
    assert_eq!(redacted, "a [redacted]");
    assert_eq!(world.audits().await, Vec::<String>::new());
}
