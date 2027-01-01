//! Flaky required CI: a required check whose failure Milo re-ran on a head, and that a later read of the same head shows
//! passed, is recorded flaky on that head, and no CI repair round opens for it there. A new head starts without records.
//!
//! Each test starts from the recorded pass that sends the head's single re-run of its failed check `test` (execution
//! `run-1`), and reads the pull request back as the provider shows it.

use cstore::{CiCheck, CiCheckStatus, Nullable, Pull, PullState, RunKind};
use delivery::{FLAKY_LEFT, is_left_flaky, observe_flaky};
use jsjson::{Object, Value, arr, obj, to_value};
use replaytest::ports::{Call, Case, World};
use store::Kind;

use crate::passes::rerun_pass;
use crate::support::{FIXTURE, Services, no_failure_text, recorded_pull};

const EARLIER_HEAD: &str = "an-earlier-head";

fn is_the_pull(case: &Case, kind: Kind, record: &Object) -> bool {
    kind == Kind::Pulls && record.text("id") == recorded_pull(case).value.id
}

/// Records the provider showing the head's check `test` as `status` in the execution.
async fn read(services: &Services<'_>, case: &Case, status: CiCheckStatus, execution: &str) {
    let recorded = recorded_pull(case).value;
    let mut remote = services.pull(&recorded.id).await.value.remote;
    remote.checks = vec![CiCheck {
        name: "test".to_owned(),
        head_sha: remote.head_sha.clone(),
        trusted: true,
        enforced: true,
        execution: Nullable::Value(execution.to_owned()),
        ..CiCheck::new(status)
    }];
    let answer = to_value(&remote).expect("a pull request's JSON");
    let input = arr![&remote.remote_id];
    services.world.recording.expect(Call { operation: "pull".to_owned(), input, answer, ..Call::default() });
    let actor = services.world.user(&case.args.text("actor")).await;
    let ctx = &services.world.ctx;
    services.delivery.refresh(ctx, &actor, &recorded.project_id, &recorded.id).await.expect("the read");
}

/// One landing pass over the pull request as the store holds it, which asks the provider nothing unanswered.
async fn pass(services: &Services<'_>, case: &Case) {
    services.consider(case).await.expect("the pass");
    assert_eq!(services.world.recording.unexpected(), Vec::<String>::new());
}

async fn expect_failures(services: &Services<'_>, case: &Case, names: &[&str]) {
    let remote = services.pull(&recorded_pull(case).value.id).await.value.remote;
    services.world.recording.expect(no_failure_text(&remote, names));
}

/// The flaky CI records as stored.
async fn flaky(services: &Services<'_>, case: &Case) -> Value {
    let pull = services.pull(&recorded_pull(case).value.id).await;
    Value::or_null(Some(pull.object().member("ciFlaky")).filter(|records| !records.is_undefined()))
}

fn flaky_record(head: &str, at: i64) -> Object {
    obj! { "name" => "test", "headSha" => head, "first" => "failed", "rerun" => "passed", "at" => at }
}

/// The head and the names of the failed checks of each repair round.
async fn repair_rounds(services: &Services<'_>) -> Vec<(String, Vec<String>)> {
    let rounds = services.runs(RunKind::PullRepair).await;
    let tasks = rounds.into_iter().filter_map(|round| round.pull_task);
    let names =
        |failures: Option<Vec<cstore::CiFailure>>| failures.into_iter().flatten().map(|failure| failure.name);
    tasks.map(|task| (task.head_sha, names(task.failures).collect())).collect()
}

/// It is recorded once, with the check, the head, both results and when. It opens no repair round, also once it fails again
/// there, when it is left to people until it passes on the head again.
#[tokio::test]
async fn a_failure_that_passes_on_its_rerun_is_flaky_and_gets_no_repair_round() {
    let case = rerun_pass();
    let Some(world) = World::start(&FIXTURE, case).await else { return };
    let services = Services::of(&world, case);
    let recorded = recorded_pull(case).value;
    let (id, head) = (&recorded.id, &recorded.remote.head_sha);
    pass(&services, case).await;
    assert_eq!(services.pull(id).await.value.ci_reruns, Some(vec![head.clone()]));
    assert_eq!(flaky(&services, case).await, Value::Null, "before any result of the re-run");

    // The re-run passes in a new execution.
    let recorded_flaky = arr![flaky_record(head, world.time.now())];
    read(&services, case, CiCheckStatus::Passed, "run-2").await;
    assert_eq!(flaky(&services, case).await, recorded_flaky);
    assert_eq!(services.flaky_added(), [1]);
    pass(&services, case).await;
    assert_eq!(repair_rounds(&services).await, []);

    // Reading the same result again records and counts nothing again.
    let before = world.records().await;
    read(&services, case, CiCheckStatus::Passed, "run-2").await;
    assert_eq!(world.records().await, before);
    assert_eq!(services.flaky_added(), [1]);

    // A person re-runs it and it fails on the same head: still flaky there, so no repair round; people decide.
    read(&services, case, CiCheckStatus::Failed, "run-3").await;
    pass(&services, case).await;
    pass(&services, case).await;
    assert_eq!(repair_rounds(&services).await, []);
    assert_eq!(flaky(&services, case).await, recorded_flaky);
    let pull = services.pull(id).await.value;
    let mark = pull.ci_repair.get().expect("why the failure is left");
    assert_eq!((&mark.head_sha, mark.state, &*mark.reason), (head, PullState::Unresolved, FLAKY_LEFT));

    // It passes on the head again: nothing is left to people.
    read(&services, case, CiCheckStatus::Passed, "run-4").await;
    pass(&services, case).await;
    assert_eq!(services.pull(id).await.value.ci_repair.get(), None);
    assert_eq!(services.flaky_added(), [1]);
}

/// A result read before Milo's re-run is never the first result: a check that passed and failed once a person re-ran it is
/// re-run like any other failure, and is flaky once that re-run passes.
#[tokio::test]
async fn a_check_that_passed_at_first_is_flaky_once_milos_rerun_passes() {
    let case = rerun_pass();
    let Some(world) = World::start(&FIXTURE, case).await else { return };
    let services = Services::of(&world, case);
    let recorded = recorded_pull(case).value;
    let head = &recorded.remote.head_sha;
    read(&services, case, CiCheckStatus::Passed, "run-0").await;
    pass(&services, case).await;
    assert_eq!(services.pull(&recorded.id).await.value.ci_reruns, None);

    read(&services, case, CiCheckStatus::Failed, "run-1").await;
    pass(&services, case).await;
    assert_eq!(services.pull(&recorded.id).await.value.ci_reruns, Some(vec![head.clone()]));
    assert_eq!(flaky(&services, case).await, Value::Null, "before any result of Milo's re-run");

    let recorded_flaky = arr![flaky_record(head, world.time.now())];
    read(&services, case, CiCheckStatus::Passed, "run-2").await;
    pass(&services, case).await;
    assert_eq!(flaky(&services, case).await, recorded_flaky);
    assert_eq!(services.flaky_added(), [1]);
    assert_eq!(repair_rounds(&services).await, []);
}

/// Milo sends no re-run there, so the failure gets its repair round at once, and passing once a person re-ran it does not
/// make the check flaky.
#[tokio::test]
async fn a_profile_without_reruns_records_no_flaky_check() {
    let case = &Case { source: Vec::new(), ..rerun_pass().clone() };
    let Some(world) = World::start(&FIXTURE, case).await else { return };
    let profile = case.args.object("project").expect("the project").text("profileId");
    world
        .edit(|kind, record| {
            if kind == Kind::Profiles && record.text("id") == profile {
                record.set("factory", obj! { "landing" => obj! { "ciRetries" => 0 } });
            }
        })
        .await;
    let services = Services::of(&world, case);
    expect_failures(&services, case, &["test"]).await;
    pass(&services, case).await;
    let recorded = recorded_pull(case).value;
    assert_eq!(services.pull(&recorded.id).await.value.ci_reruns, None);
    assert_eq!(repair_rounds(&services).await, [(recorded.remote.head_sha, vec!["test".to_owned()])]);

    read(&services, case, CiCheckStatus::Passed, "run-2").await;
    assert_eq!(flaky(&services, case).await, Value::Null);
    assert_eq!(services.flaky_added(), []);
}

/// Whatever a read of that execution shows.
#[tokio::test]
async fn the_replaced_execution_is_not_the_reruns_result() {
    let case = rerun_pass();
    let Some(world) = World::start(&FIXTURE, case).await else { return };
    let services = Services::of(&world, case);
    pass(&services, case).await;
    read(&services, case, CiCheckStatus::Passed, "run-1").await;
    assert_eq!(flaky(&services, case).await, Value::Null);
}

#[tokio::test]
async fn a_failure_that_fails_again_on_its_rerun_opens_the_repair_round() {
    let case = rerun_pass();
    let Some(world) = World::start(&FIXTURE, case).await else { return };
    let services = Services::of(&world, case);
    pass(&services, case).await;
    read(&services, case, CiCheckStatus::Failed, "run-2").await;
    expect_failures(&services, case, &["test"]).await;
    pass(&services, case).await;
    assert_eq!(flaky(&services, case).await, Value::Null);
    let head = recorded_pull(case).value.remote.head_sha;
    assert_eq!(repair_rounds(&services).await, [(head, vec!["test".to_owned()])]);
    assert_eq!(services.flaky_added(), []);
}

/// A check flaky on an earlier head is not trusted on a new one: failing there, it gets the new head's single re-run first.
/// Passing on that re-run it is flaky on the new head too; failing again it gets its repair round.
#[tokio::test]
async fn a_fresh_head_is_rerun_first_and_judged_on_its_own() {
    let case = rerun_pass();
    let head = recorded_pull(case).value.remote.head_sha;
    let earlier = flaky_record(EARLIER_HEAD, 1);
    for passes in [true, false] {
        let Some(world) = World::start(&FIXTURE, case).await else { return };
        let rerun = obj! {
            "headSha" => EARLIER_HEAD,
            "names" => arr!["test"],
            "replaced" => obj! { "test" => "run-0" },
            "rerun" => arr!["test"],
        };
        world
            .edit(|kind, record| {
                if is_the_pull(case, kind, record) {
                    record
                        .set("ciReruns", arr![EARLIER_HEAD])
                        .set("ciRerun", &rerun)
                        .set("ciFlaky", arr![&earlier]);
                }
            })
            .await;
        let services = Services::of(&world, case);
        pass(&services, case).await;
        let reruns = services.pull(&recorded_pull(case).value.id).await.value.ci_reruns;
        assert_eq!(reruns, Some(vec![EARLIER_HEAD.to_owned(), head.clone()]));
        assert_eq!(repair_rounds(&services).await, [], "before the new head's re-run");

        let at = world.time.now();
        if passes {
            read(&services, case, CiCheckStatus::Passed, "run-2").await;
            assert_eq!(flaky(&services, case).await, arr![&earlier, flaky_record(&head, at)]);
        } else {
            read(&services, case, CiCheckStatus::Failed, "run-2").await;
            expect_failures(&services, case, &["test"]).await;
            pass(&services, case).await;
            assert_eq!(flaky(&services, case).await, arr![&earlier]);
            assert_eq!(repair_rounds(&services).await, [(head.clone(), vec!["test".to_owned()])]);
        }
    }
}

/// A check flaky on the head is neither a reason for a repair round nor its input: another required check that still fails
/// after the re-run gets the round alone, and meanwhile the flaky one is not left to people.
#[tokio::test]
async fn a_flaky_check_is_left_out_of_another_checks_repair_round() {
    let case = &Case { source: Vec::new(), ..rerun_pass().clone() };
    let Some(world) = World::start(&FIXTURE, case).await else { return };
    let head = recorded_pull(case).value.remote.head_sha;
    let profile = case.args.object("project").expect("the project").text("profileId");
    let failed = |name: &str, execution: &str| {
        obj! {
            "name" => name,
            "headSha" => &head,
            "baseSha" => Value::Null,
            "status" => "failed",
            "trusted" => true,
            "enforced" => true,
            "execution" => execution,
        }
    };
    let rerun = obj! {
        "headSha" => &head,
        "names" => arr!["test", "lint"],
        "replaced" => obj! { "test" => "run-1", "lint" => "lint-1" },
        "rerun" => arr!["test", "lint"],
    };
    let left = obj! { "headSha" => &head, "state" => "unresolved", "reason" => FLAKY_LEFT };
    world
        .edit(|kind, record| {
            if kind == Kind::Profiles && record.text("id") == profile {
                record.set("requiredCi", arr!["test", "lint"]);
            } else if is_the_pull(case, kind, record) {
                let remote = record.object_mut("remote").expect("the pull request's remote");
                remote.set("checks", arr![failed("test", "run-3"), failed("lint", "lint-2")]);
                record
                    .set("ciReruns", arr![&head])
                    .set("ciRerun", &rerun)
                    .set("ciFlaky", arr![flaky_record(&head, 1)])
                    .set("ciRepair", &left);
            }
        })
        .await;
    let services = Services::of(&world, case);
    expect_failures(&services, case, &["lint"]).await;
    pass(&services, case).await;
    assert!(!is_left_flaky(&services.pull(&recorded_pull(case).value.id).await.value));
    assert_eq!(repair_rounds(&services).await, [(head, vec!["lint".to_owned()])]);
}

/// A repair round that changed nothing left the head's failure to people before a person's re-run showed it flaky.
#[tokio::test]
async fn a_flaky_failure_is_left_to_people_as_flaky_whatever_left_the_head_to_them_before() {
    let case = &Case { source: Vec::new(), ..rerun_pass().clone() };
    let Some(world) = World::start(&FIXTURE, case).await else { return };
    let recorded = recorded_pull(case).value;
    let head = &recorded.remote.head_sha;
    let rerun = obj! {
        "headSha" => head,
        "names" => arr!["test"],
        "replaced" => obj! { "test" => "run-1" },
        "rerun" => arr!["test"],
    };
    let left = obj! { "headSha" => head, "state" => "unresolved", "reason" => "The repair changed nothing." };
    world
        .edit(|kind, record| {
            if is_the_pull(case, kind, record) {
                record
                    .set("ciReruns", arr![head])
                    .set("ciRerun", &rerun)
                    .set("ciFlaky", arr![flaky_record(head, 1)])
                    .set("ciRepair", &left);
            }
        })
        .await;
    let services = Services::of(&world, case);
    read(&services, case, CiCheckStatus::Failed, "run-4").await;
    pass(&services, case).await;
    assert!(is_left_flaky(&services.pull(&recorded.id).await.value));
    assert_eq!(repair_rounds(&services).await, []);
}

/// A round that crossed its isolation leaves the head to people for a manual review, whatever its CI does then.
#[tokio::test]
async fn a_crossed_isolation_replaces_the_flaky_reason_and_stays_once_the_check_passes() {
    let is_crossed = |case: &&Case| {
        case.call == "consider"
            && case.test.contains("a CI repair round that ends without a result")
            && case.test.contains("stops a round whose runner saw its isolation crossed")
    };
    let recorded = FIXTURE.cases.iter().find(is_crossed).expect("the recorded pass after the round");
    let case = &Case { source: Vec::new(), ..recorded.clone() };
    let Some(world) = World::start(&FIXTURE, case).await else { return };
    let Pull { id, remote, .. } = recorded_pull(case).value;
    let head = &remote.head_sha;
    let left = obj! { "headSha" => head, "state" => "unresolved", "reason" => FLAKY_LEFT };
    world
        .edit(|kind, record| {
            if is_the_pull(case, kind, record) {
                record.set("ciFlaky", arr![flaky_record(head, 1)]).set("ciRepair", &left);
            }
        })
        .await;
    let services = Services::of(&world, case);
    pass(&services, case).await;
    let crossed = services.pull(&id).await.value.ci_repair;
    let reason = &crossed.get().expect("why the head is left").reason;
    assert_ne!(reason, FLAKY_LEFT);

    read(&services, case, CiCheckStatus::Passed, "run-9").await;
    pass(&services, case).await;
    assert_eq!(services.pull(&id).await.value.ci_repair, crossed);
}

/// Another check, which the repository does not require, fails all along.
#[tokio::test]
async fn a_failure_paused_behind_a_held_request_is_withdrawn_once_the_check_passes() {
    let case = &Case { source: Vec::new(), ..rerun_pass().clone() };
    let Some(world) = World::start(&FIXTURE, case).await else { return };
    let recorded = recorded_pull(case).value;
    let show = async |status: CiCheckStatus| {
        let check = |name: &str, status| CiCheck {
            name: name.to_owned(),
            head_sha: recorded.remote.head_sha.clone(),
            ..CiCheck::new(status)
        };
        let checks = [check("test", status), check("optional", CiCheckStatus::Failed)];
        let checks = &to_value(&checks).expect("the checks");
        world
            .edit(|kind, record| {
                if kind == Kind::Requests {
                    record.set("hold", obj! { "reason" => "inactive", "since" => 1 });
                } else if is_the_pull(case, kind, record) {
                    record.object_mut("remote").expect("the pull request's remote").set("checks", checks);
                }
            })
            .await;
    };
    let services = Services::of(&world, case);
    show(CiCheckStatus::Failed).await;
    pass(&services, case).await;
    let paused = services.pull(&recorded.id).await.value.ci_repair;
    assert_eq!(paused.get().map(|left| left.state), Some(PullState::Paused));

    show(CiCheckStatus::Passed).await;
    pass(&services, case).await;
    assert_eq!(services.pull(&recorded.id).await.value.ci_repair.get(), None);
}

/// Another app reports a failure under the name of a required check that passed, while another required check still runs, so
/// that GitHub shows the checks without a base.
#[tokio::test]
async fn a_required_check_that_passed_is_not_failed_by_a_namesake() {
    let case = &Case { source: Vec::new(), ..rerun_pass().clone() };
    let Some(world) = World::start(&FIXTURE, case).await else { return };
    let recorded = recorded_pull(case).value;
    let head_sha = &recorded.remote.head_sha;
    let check = |name: &str, status, trusted| CiCheck {
        name: name.to_owned(),
        head_sha: head_sha.clone(),
        trusted,
        enforced: trusted,
        ..CiCheck::new(status)
    };
    let checks = [
        check("test", CiCheckStatus::Passed, true),
        check("test", CiCheckStatus::Failed, false),
        check("lint", CiCheckStatus::Pending, true),
    ];
    let profile = case.args.object("project").expect("the project").text("profileId");
    world
        .edit(|kind, record| {
            if kind == Kind::Profiles && record.text("id") == profile {
                record.set("requiredCi", arr!["test", "lint"]);
            } else if is_the_pull(case, kind, record) {
                let remote = record.object_mut("remote").expect("the pull request's remote");
                remote.set("checks", to_value(&checks).expect("the checks"));
            }
        })
        .await;
    let services = Services::of(&world, case);
    pass(&services, case).await;
    let pull = services.pull(&recorded.id).await.value;
    assert_eq!((pull.ci_reruns, pull.ci_repair.get()), (None, None));
    assert_eq!(repair_rounds(&services).await, []);
}

/// A check the head's re-run did not cover, or a re-run of another head, records nothing.
#[test]
fn only_the_checks_of_the_heads_rerun_can_be_flaky() {
    let passed = |name: &str, execution: &str| {
        obj! { "name" => name, "headSha" => "head", "status" => "passed", "execution" => execution }
    };
    let record = |rerun_head: &str| {
        let checks = arr![passed("test", "run-2"), passed("lint", "lint-2")];
        let rerun = obj! {
            "headSha" => rerun_head,
            "names" => arr!["test"],
            "replaced" => obj! { "test" => "run-1" },
            "rerun" => arr!["test"],
        };
        obj! { "remote" => obj! { "headSha" => "head", "checks" => checks }, "ciRerun" => rerun }
    };
    let mut pull = record("head");
    assert_eq!(observe_flaky(&mut pull, 5), 1);
    assert_eq!(pull.member("ciFlaky"), &arr![flaky_record("head", 5)]);
    assert_eq!(observe_flaky(&mut pull, 6), 0, "a second read of the same result");
    assert_eq!(pull.member("ciFlaky"), &arr![flaky_record("head", 5)]);

    let mut other = record("another-head");
    assert_eq!(observe_flaky(&mut other, 5), 0);
    assert!(!other.has("ciFlaky"));
}
