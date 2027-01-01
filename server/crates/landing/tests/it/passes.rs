//! What the recorded calls cannot hold: an admission that is refused, a restart between recording a write and sending it,
//! a failure before anything was sent, a head that moved while a pass judged it, and a step that follows a round already
//! counted. Each test starts from the records of a recorded call and changes what it needs.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use base::Result;
use cstore::{CiCheckStatus, PullState, Run, RunKind, User};
use ctx::Ctx;
use domain::{Code, DEFAULT_TOKEN_LIMIT, Failure, fail};
use jsjson::{Object, Raw, Value, obj};
use pull_tasks::{PullTask, PullTaskQueue};
use records::required;
use replaytest::ports::{Call, Case, World};
use store::Kind;
use storetest::Document;

use crate::support::{FIXTURE, Services, no_failure_text, read, recorded_pull};

/// The recorded pass that opens the repair round of a head whose CI failed after its re-run.
fn repair_pass() -> &'static Case {
    FIXTURE.find("traces a CI repair round in the repair run's trace", "consider")
}

/// The recorded pass that sends the head's single re-run of its failed check `test`.
pub fn rerun_pass() -> &'static Case {
    FIXTURE.find("repairs required CI that still fails after its re-run, from the verified head", "consider")
}

/// The call over a provider that answers nothing.
fn unanswered(case: &Case) -> Case {
    Case { source: Vec::new(), ..case.clone() }
}

/// Changes the record of the kind with the id.
async fn edit(world: &World, kind: Kind, id: &str, change: impl Fn(&mut Object)) {
    let edit = |edited, record: &mut Object| {
        if edited == kind && record.text("id") == id {
            change(record);
        }
    };
    world.edit(edit).await;
}

/// Changes the pull request the provider last showed.
fn change_remote(pull: &mut Object, change: impl FnOnce(&mut Object)) {
    change(pull.object_mut("remote").expect("the pull request's remote"));
}

fn assert_asked_as_recorded(world: &World) {
    assert_eq!(world.recording.unexpected(), Vec::<String>::new());
}

/// Refuses a number of admissions with a code, as a stopping controller or a used-up allowance does, writing nothing, and
/// leaves the later ones to the queue.
struct Refusing {
    queue: Arc<dyn PullTaskQueue>,
    code: Code,
    refusals: usize,
    asked: Arc<AtomicUsize>,
}

#[async_trait]
impl PullTaskQueue for Refusing {
    async fn enqueue_pull_task(&self, ctx: &Ctx, actor: &User, project_id: &str, task: PullTask) -> Result<Raw> {
        if self.asked.fetch_add(1, Ordering::SeqCst) < self.refusals {
            return fail(self.code);
        }
        self.queue.enqueue_pull_task(ctx, actor, project_id, task).await
    }
}

/// A CI repair whose admission was refused, by a stopping controller or a control guard, writes nothing and is asked for
/// again on a later pass, and only one round opens for the head.
#[tokio::test]
async fn a_refused_repair_round_is_asked_for_again_and_opens_once() {
    let recorded = repair_pass();
    let case = &Case { source: [&*recorded.source, &*recorded.source].concat(), ..recorded.clone() };
    let Some(world) = World::start(&FIXTURE, case).await else { return };
    let asked = Arc::new(AtomicUsize::new(0));
    let services = Services::with_queue(&world, case, |queue| {
        Arc::new(Refusing { queue, code: Code::NotReady, refusals: 1, asked: asked.clone() })
    });
    let before = world.records().await;

    let refused = services.consider(case).await.expect_err("a refused admission");
    assert_eq!(refused.find::<Failure>().map(|failure| failure.code), Some(Code::NotReady));
    assert_eq!(world.records().await, before);

    for _ in 0..3 {
        services.consider(case).await.expect("a later pass");
    }
    let pull = recorded_pull(case).value;
    let rounds = services.runs(RunKind::PullRepair).await;
    let [round] = &*rounds else { panic!("{} repair rounds", rounds.len()) };
    let task = round.pull_task.as_ref().expect("the round's task");
    assert_eq!((&task.pull_id, &task.head_sha), (&pull.id, &pull.remote.head_sha));
    assert_eq!(services.pull(&pull.id).await.value.ci_repairs, Some(vec![pull.remote.head_sha]));
    assert_eq!(asked.load(Ordering::SeqCst), 2, "the refused admission and one more");
}

/// An admission that finds the allowance used up meanwhile leaves the failure to people and opens no round.
#[tokio::test]
async fn an_allowance_used_up_at_admission_leaves_the_failure_to_people() {
    let case = repair_pass();
    let Some(world) = World::start(&FIXTURE, case).await else { return };
    let services = Services::with_queue(&world, case, |queue| {
        Arc::new(Refusing { queue, code: Code::BudgetExhausted, refusals: usize::MAX, asked: Arc::default() })
    });
    services.consider(case).await.expect("the pass");

    assert_eq!(services.runs(RunKind::PullRepair).await, []);
    let pull = services.pull(&recorded_pull(case).value.id).await.value;
    let mark = pull.ci_repair.get().expect("why the failure is left");
    assert_eq!((&mark.head_sha, mark.state), (&pull.remote.head_sha, PullState::Exhausted));
    assert_eq!(pull.ci_repairs.unwrap_or_default(), Vec::<String>::new());
}

/// The tokens the request's work recorded count for its CI repairs too: at the request's token limit no repair round opens
/// although its rounds and active time are left; while tokens are left one does.
#[tokio::test]
async fn a_request_at_its_token_limit_opens_no_repair_round() {
    let case = repair_pass();
    let delivered = recorded_pull(case).value.run_id;
    for (used, rounds) in [(DEFAULT_TOKEN_LIMIT as f64, 0), (1_000.0, 1)] {
        let Some(world) = World::start(&FIXTURE, case).await else { return };
        let usage = obj! { "inputTokens" => used - 1.0, "outputTokens" => 1, "totalTokens" => used };
        edit(&world, Kind::Runs, &delivered, |run| {
            run.set("usage", usage.clone());
        })
        .await;
        let services = Services::of(&world, case);
        services.consider(case).await.expect("the pass");
        assert_eq!(services.runs(RunKind::PullRepair).await.len(), rounds, "after {used} tokens");
    }
}

/// The single CI re-run is recorded before it is sent. After a restart that lost everything past that write the next pass
/// sends no second one, and since the head still shows the replaced execution the unclear re-run counts as none and the
/// head gets its repair round.
#[tokio::test]
async fn a_recorded_rerun_is_never_sent_again_after_a_restart() {
    let case = &unanswered(rerun_pass());
    let Some(world) = World::start(&FIXTURE, case).await else { return };
    let pull = recorded_pull(case).value;
    let (head, remote) = (&pull.remote.head_sha, &pull.remote);
    let is_failed = |check: &&cstore::CiCheck| check.head_sha == *head && check.status == CiCheckStatus::Failed;
    let failed: Vec<_> = remote.checks.iter().filter(is_failed).collect();
    let names: Vec<&str> = failed.iter().map(|check| &*check.name).collect();
    let replaced: Object =
        failed.iter().map(|check| (&*check.name, Value::or_null(check.execution.get()))).collect();
    let rerun = obj! { "headSha" => head, "names" => &*names, "replaced" => replaced, "rerun" => Value::Null };
    edit(&world, Kind::Pulls, &pull.id, |pull| {
        pull.set("ciReruns", vec![Value::from(head)]).set("ciRerun", rerun.clone());
    })
    .await;
    // The provider is only asked for the failure text of the repair.
    world.recording.expect(no_failure_text(remote, &names));

    let services = Services::of(&world, case);
    services.consider(case).await.expect("the pass");
    assert_asked_as_recorded(&world);
    assert_eq!(services.pull(&pull.id).await.object().member("ciRerun"), &Value::from(rerun));
    let rounds = services.runs(RunKind::PullRepair).await;
    let heads: Vec<_> = rounds.iter().flat_map(|round| &round.pull_task).map(|task| &task.head_sha).collect();
    assert_eq!(heads, [head]);
}

/// The credential is read before the re-run is recorded: a failed read records no re-run that was not sent and sends
/// nothing.
#[tokio::test]
async fn a_failed_credential_read_records_no_rerun() {
    let case = &unanswered(rerun_pass());
    let Some(world) = World::start(&FIXTURE, case).await else { return };
    world.table.remove_secrets().await;
    let before = world.records().await;
    Services::of(&world, case).consider(case).await.expect_err("a pass without the credential");
    assert_asked_as_recorded(&world);
    assert_eq!(world.records().await, before);
}

/// A head that moved while a pass judged the earlier one is not the head judged: nothing is recorded for it.
#[tokio::test]
async fn nothing_is_recorded_for_a_head_that_moved_meanwhile() {
    let case =
        FIXTURE.find("leaves a binary conflict to people and reconsiders a round that did not finish", "consider");
    let Some(world) = World::start(&FIXTURE, case).await else { return };
    let id = &recorded_pull(case).value.id;
    edit(&world, Kind::Pulls, id, |pull| {
        change_remote(pull, |remote| {
            remote.set("headSha", "a-person-pushed-meanwhile");
        });
    })
    .await;
    let before = world.records().await.object(Kind::Pulls, id);
    Services::of(&world, case).call(case).await.expect("the pass");
    assert_eq!(world.records().await.object(Kind::Pulls, id), before);
}

/// A later step that follows a round its earlier step already counted counts nothing again: the run keeps its one round, is
/// written once with the round's attempt, and the attempt has the number the round was counted as.
#[tokio::test]
async fn a_followed_round_is_not_counted_again() {
    let is_repair = |case: &&Case| {
        let kind = case.args.object("run").map(|run| run.text("kind"));
        case.call == "execute" && case.failure.is_none() && kind.as_deref() == Some("pull_repair")
    };
    let case = FIXTURE.cases.iter().find(is_repair).expect("a recorded CI repair round");
    let Some(world) = World::start(&FIXTURE, case).await else { return };
    let run: Run = read(case.args.member("run"));
    edit(&world, Kind::Runs, &run.id, |run| {
        run.set("rounds", 1);
    })
    .await;
    let counted = world.records().await.object(Kind::Runs, &run.id);

    Services::of(&world, case).execute(&run).await.expect("the round");
    let after = required::<Run>(&world.ctx, &*world.context.store, &run.id).await.expect("the run");
    assert_eq!(
        (Some(after.value.revision), after.value.rounds),
        (counted.number("revision").map(|r| r + 1.0), 1.0)
    );
    let recorded: Run = read(&FIXTURE.records(case.after).object(Kind::Runs, &run.id).into());
    assert_eq!(after.value.attempts, recorded.attempts);
}

/// Landing is off for a draft and for a bootstrap change, which people land: a pass reads nothing from the provider and
/// writes nothing.
#[tokio::test]
async fn landing_is_off_for_a_draft_or_a_bootstrap_change() {
    let case =
        &unanswered(FIXTURE.find("integrates a moved target without overlap as a new Milo head", "consider"));
    let pull = recorded_pull(case).value;
    type Change = fn(&mut Object);
    let draft: Change = |pull| {
        change_remote(pull, |remote| {
            remote.set("draft", true);
        });
    };
    let bootstrap: Change = |run| {
        run.object_mut("profile").expect("the run's profile").set("checks", Vec::<Value>::new());
    };
    for (kind, id, change) in [(Kind::Pulls, &pull.id, draft), (Kind::Runs, &pull.run_id, bootstrap)] {
        let Some(world) = World::start(&FIXTURE, case).await else { return };
        edit(&world, kind, id, change).await;
        let before = world.records().await;
        Services::of(&world, case).consider(case).await.expect("the pass");
        assert_asked_as_recorded(&world);
        assert_eq!(world.records().await, before);
    }
}

/// A profile that turned landing off gets no integration, no re-run and no CI repair round, whatever the pull request needs:
/// a pass asks the provider nothing and writes nothing.
#[tokio::test]
async fn landing_turned_off_in_the_profile_integrates_reruns_and_repairs_nothing() {
    let integration = FIXTURE.find("integrates a moved target without overlap as a new Milo head", "consider");
    for (recorded, retries) in [(integration, 1), (rerun_pass(), 1), (repair_pass(), 0)] {
        let case = &unanswered(recorded);
        let Some(world) = World::start(&FIXTURE, case).await else { return };
        let profile = case.args.object("project").expect("the project").text("profileId");
        edit(&world, Kind::Profiles, &profile, |profile| {
            let landing = obj! { "enabled" => false, "ciRetries" => retries };
            profile.set("factory", obj! { "landing" => landing });
        })
        .await;
        let before = world.records().await;
        Services::of(&world, case).consider(case).await.expect("the pass");
        assert_asked_as_recorded(&world);
        assert_eq!(world.records().await, before, "{}", recorded.test);
    }
}

/// A repaired head whose required CI fails again gets one repair round of its own, started from that head, while the request
/// has rounds left. Once they are used up the failure is left to people and no round opens.
#[tokio::test]
async fn a_repaired_head_that_fails_again_gets_the_next_round_within_the_limit() {
    let case = repair_pass();
    let repaired = FIXTURE.find("traces a CI repair round in the repair run's trace", "repaired");
    let earlier = recorded_pull(case).value;
    // The profile allows 3 rounds, and the first repair was one.
    for (used_by_the_change, opens) in [(1, true), (2, false)] {
        let Some(world) = World::start(&FIXTURE, repaired).await else { return };
        let services = Services::of(&world, repaired);
        services.call(repaired).await.expect("the first repair's publication");
        edit(&world, Kind::Runs, &earlier.run_id, |run| {
            run.set("rounds", used_by_the_change);
        })
        .await;
        edit(&world, Kind::Pulls, &earlier.id, |pull| {
            change_remote(pull, |remote| {
                let checks = remote.get_mut("checks").and_then(Value::as_array_mut).into_iter().flatten();
                checks.filter_map(Value::as_object_mut).for_each(|check| {
                    check.set("status", "failed");
                });
            });
        })
        .await;
        let remote = services.pull(&earlier.id).await.value.remote;
        assert_ne!(remote.head_sha, earlier.remote.head_sha);
        if opens {
            world.recording.expect(no_failure_text(&remote, &["test"]));
        }

        for _ in 0..2 {
            services.consider(case).await.expect("the pass");
        }
        assert_asked_as_recorded(&world);
        let rounds = services.runs(RunKind::PullRepair).await;
        let is_of_new_head =
            |round: &&Run| round.pull_task.as_ref().is_some_and(|task| task.head_sha == remote.head_sha);
        let of_new_head = rounds.iter().filter(is_of_new_head).count();
        let mark = services.pull(&earlier.id).await.value.ci_repair;
        let mark = mark.get().map(|mark| (&*mark.head_sha, mark.state));
        if opens {
            assert_eq!((rounds.len(), of_new_head, mark), (2, 1, None));
        } else {
            let exhausted = Some((&*remote.head_sha, PullState::Exhausted));
            assert_eq!((rounds.len(), of_new_head, mark), (1, 0, exhausted));
        }
    }
}

/// While a conflict-resolution round of the pull request is queued or running, a later pass opens no other one and reads
/// nothing from the provider.
#[tokio::test]
async fn a_running_conflict_round_opens_no_other() {
    let test = "resolves overlapping changes in a counted round and integrates only a clean, checked result";
    let case = FIXTURE.find(test, "consider");
    let Some(world) = World::start(&FIXTURE, case).await else { return };
    let services = Services::of(&world, case);
    services.consider(case).await.expect("the first pass");
    assert_eq!(services.runs(RunKind::PullLand).await.len(), 1);
    let before = world.records().await;
    services.consider(case).await.expect("the second pass");
    assert_asked_as_recorded(&world);
    assert_eq!(world.records().await, before);
}

/// A head Milo does not record may be its own CI repair commit whose answer was lost: while that commit's outcome is read
/// back, the failing CI is shown as waiting for it, and no repair round opens for the head.
#[tokio::test]
async fn an_unclear_milo_commit_is_not_taken_for_a_persons_head() {
    let case = &unanswered(repair_pass());
    let Some(world) = World::start(&FIXTURE, case).await else { return };
    let pull = recorded_pull(case).value;
    edit(&world, Kind::Pulls, &pull.id, |pull| {
        pull.set("publishedHeadSha", "an-earlier-milo-head");
    })
    .await;
    let receipt = obj! {
        "id" => "unclear-repair",
        "projectId" => &pull.project_id,
        "revision" => 1,
        "createdAt" => 1,
        "updatedAt" => 1,
        "key" => format!("repair:{}:an-earlier-milo-head:base", pull.id),
        "kind" => "ci_repair",
        "actorId" => "admin",
        "targetId" => &pull.id,
        "state" => "unknown",
        "fingerprint" => "f",
        "result" => Value::Null,
        "transmissionStarted" => true,
    };
    let receipt = Document::new(Kind::Operations, "unclear-repair", &pull.project_id, 1, receipt.to_json());
    world.table.write(&[receipt]).await;

    let services = Services::of(&world, case);
    services.consider(case).await.expect("the pass");
    assert_asked_as_recorded(&world);
    let after = services.pull(&pull.id).await.value;
    assert_eq!(after.ci_repair.get().map(|mark| mark.state), Some(PullState::OutcomeUnknown));
    assert_eq!(services.runs(RunKind::PullRepair).await, []);
}

/// A required GitHub check that ended skipped or neutral on the head satisfies it, as GitHub branch protection judges it:
/// the pass sends no re-run, records no flaky CI and opens no CI repair round for it. A check that ended in any other
/// conclusion still fails, so the head gets its single re-run.
#[tokio::test]
async fn a_skipped_or_neutral_required_check_is_never_rerun_or_repaired() {
    let recorded = rerun_pass();
    let pull = recorded_pull(recorded).value;
    let head = &pull.remote.head_sha;
    for (conclusion, is_passing) in
        [("skipped", true), ("neutral", true), ("cancelled", false), ("timed_out", false)]
    {
        let status = forge::check_run_status(&"completed".into(), &conclusion.into());
        assert_eq!(status == CiCheckStatus::Passed, is_passing, "{conclusion}");
        // A passing head needs nothing from the provider.
        let source: Vec<Call> = if is_passing { Vec::new() } else { recorded.source.clone() };
        let case = &Case { source, ..recorded.clone() };
        let Some(world) = World::start(&FIXTURE, case).await else { return };
        edit(&world, Kind::Pulls, &pull.id, |pull| {
            change_remote(pull, |remote| {
                let checks = remote.get_mut("checks").and_then(Value::as_array_mut).into_iter().flatten();
                let checks = checks.filter_map(Value::as_object_mut);
                let mut checks =
                    checks.filter(|check| check.text("name") == "test" && check.text("headSha") == *head);
                checks.next().expect("the head's check `test`").set("status", status.as_str());
            });
        })
        .await;

        let services = Services::of(&world, case);
        services.consider(case).await.expect("the pass");
        assert_asked_as_recorded(&world);
        let after = services.pull(&pull.id).await.value;
        let reruns = after.ci_reruns.unwrap_or_default();
        if is_passing {
            assert_eq!((reruns, after.ci_rerun.get()), (vec![], None), "{conclusion}");
            assert_eq!((after.ci_flaky, after.ci_repair.get()), (None, None), "{conclusion}");
        } else {
            assert_eq!(reruns, std::slice::from_ref(head), "{conclusion}");
        }
        assert_eq!(services.runs(RunKind::PullRepair).await, [], "{conclusion}");
    }
}
