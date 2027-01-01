//! The allowance of a request — its tokens and its rounds — and what a round keeps of what its work printed.

use cstore::{Run, RunKind, RunStatus};
use domain::{DEFAULT_LIMITS, STALL_MS, repair_evidence};
use jsjson::{Object, Value, arr, obj};
use ports::StepOutcome;
use store::{Credential, atomic};

use crate::work::{Work, limited_to};

/// The recorded answer of the runner's execution at `index`, changed by `edit`.
fn answered(work: &Work, index: usize, edit: impl FnOnce(&mut Object)) -> Value {
    let mut answer = work.runner.results()[index].as_object().expect("the recorded answer").clone();
    edit(&mut answer);
    answer.into()
}

/// A build that reaches the token limit is the last model work: no evaluation starts, and its change is published as a draft,
/// since no evaluation passed it.
#[tokio::test(flavor = "multi_thread")]
async fn a_build_that_reaches_the_token_limit_keeps_its_change_without_an_evaluation() {
    // The plan used 2 tokens.
    let cases = [(998, RunStatus::Failed, 2), (990, RunStatus::Completed, 3)];
    for (tokens, status, started) in cases {
        let Some(work) = Work::change(limited_to(&[("tokens", 1_000.0)])).await else { return };
        let build = answered(&work, 1, |answer| {
            answer.set("usage", obj! { "inputTokens" => tokens - 1, "outputTokens" => 1 });
        });
        let results = work.runner.results();
        work.runner.set_results(vec![results[0].clone(), build, results[2].clone()]);
        let run = work.conducted_to_its_end("conductor").await;
        assert_eq!((run.status, work.runner.started()), (status, started), "{tokens} tokens");
        assert_eq!(run.stage == "budget_exhausted", status == RunStatus::Failed, "{}", run.stage);
        assert_eq!(work.publisher.published(), 1);
        assert!(!run.changes.is_empty());
    }
}

/// The step in progress ends with its result; the work then goes on from there once the use is a day old.
#[tokio::test(flavor = "multi_thread")]
async fn no_build_or_evaluation_starts_once_the_installation_reached_its_daily_cap() {
    for (index, started, rounds) in [(0, 1, 0.0), (1, 2, 1.0)] {
        let Some(work) = Work::change(|_| ()).await else { return };
        let used = |tokens: i64| obj! { "inputTokens" => tokens, "outputTokens" => 0 };
        let runs = records::listed::<Run>(&work.world.ctx, &*work.world.store, None).await.unwrap();
        let other = runs.into_iter().find(|run| run.value.kind == RunKind::Baseline).expect("an earlier run");
        let used_before = other.object().clone().with("usage", used(399_999_000));
        work.put::<Run>(used_before.with("updatedAt", work.world.time.now()), other.value.revision).await;
        let mut results = work.runner.results();
        results[index] = answered(&work, index, |answer| {
            answer.set("usage", used(1_000));
        });
        work.runner.set_results(results);
        let outcome = work.advance("conductor", 20_000).await;
        assert!(matches!(outcome, StepOutcome::Wait { .. }), "{outcome:?}");
        let run = work.run().await;
        assert_eq!((run.status, &*run.stage), (RunStatus::Queued, "retry_waiting"));
        assert_eq!((run.reason.as_deref(), run.rounds), (Some("budget_exhausted"), rounds));
        assert_eq!(work.runner.started(), started);

        work.world.time.set(work.world.time.now() + 24 * 60 * 60_000 + 1);
        assert_eq!(work.conducted_to_its_end("conductor").await.status, RunStatus::Completed);
        assert_eq!(work.runner.started(), 3);
    }
}

/// It produced nothing a token limit can count.
#[tokio::test(flavor = "multi_thread")]
async fn a_build_interrupted_without_usage_leaves_the_work_resumable() {
    let Some(work) = Work::change(|_| ()).await else { return };
    let interrupted = answered(&work, 1, |answer| {
        let candidate = answer.object_mut("candidate").expect("the build's candidate");
        candidate.set("changes", arr![]);
        candidate.set("checks", arr![]);
        answer.set("interrupted", true);
        answer.set("usage", Value::Null);
    });
    let mut results = work.runner.results();
    results.insert(1, interrupted);
    work.runner.set_results(results);
    let stopped = work.conducted_to_its_end("conductor").await;
    assert_eq!((stopped.status, work.publisher.published()), (RunStatus::Failed, 0));

    let (runs, ctx) = (&work.runs, &work.world.ctx);
    let resumed = runs.resume(ctx, &stopped.actor_id, &stopped.project_id, &stopped.id, stopped.revision).await;
    resumed.expect("the resumed work");
    assert_eq!(work.pass().await.status, RunStatus::Completed);
    assert_eq!(work.publisher.published(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_change_keeps_every_round_up_to_its_round_limit_and_starts_no_other() {
    let limit = DEFAULT_LIMITS.rounds as usize;
    assert_eq!(limit, 20);
    let Some(work) = Work::change(limited_to(&[("rounds", 20.0)])).await else { return };
    // Each round fails in its own way: a failure that repeats stops the work earlier.
    let failed = |code: usize| {
        let check = obj! {
            "name" => "test", "command" => arr!["node", "--test"], "status" => "failed",
            "exitCode" => code as i64, "durationMs" => 1, "summary" => format!("Failed with {code}."),
        };
        answered(&work, 1, |answer| {
            answer.object_mut("candidate").expect("the build's candidate").set("checks", arr![check]);
        })
    };
    let plan = work.runner.results().swap_remove(0);
    work.runner.set_results([plan].into_iter().chain((1..=limit + 1).map(failed)).collect());
    let run = work.conducted_to_its_end("conductor").await;
    assert_eq!((run.status, run.attempts.len()), (RunStatus::Failed, limit));
    assert_eq!(work.runner.started(), 1 + limit);
}

/// What a probe prints is repository output: a credential of the project in it is neither recorded nor given to the next
/// build as evidence.
#[tokio::test(flavor = "multi_thread")]
async fn a_probes_output_loses_the_projects_credentials() {
    const CREDENTIAL: &str = "fixture-provider-credential-4821";
    let Some(work) = Work::change(limited_to(&[("rounds", 1.0)])).await else { return };
    let (ctx, store, project_id) = (&work.world.ctx, &*work.world.store, &work.run().await.project_id);
    let credential = Credential { token: CREDENTIAL.to_owned(), ..Credential::default() };
    let saving = atomic(store, ctx, |ctx| {
        let credential = credential.clone();
        async move { store.save_secret(&ctx, project_id, "fixture-credential", &credential).await }
    });
    saving.await.unwrap();
    let evaluation = answered(&work, 2, |answer| {
        let assessment = answer.object_mut("businessAssessment").expect("the evaluation's assessment");
        let receipts = assessment.array("receipts").expect("the probes' receipts");
        let output = format!("refused with {CREDENTIAL}");
        let candidate = obj! { "status" => "failed", "exitCode" => 1, "output" => output };
        let receipt = receipts[0].as_object().expect("a receipt").clone().with("candidate", candidate);
        assessment.set("receipts", arr![receipt]);
    });
    let mut results = work.runner.results();
    results[2] = evaluation;
    work.runner.set_results(results);

    assert_eq!(work.conducted_to_its_end("conductor").await.status, RunStatus::Failed);
    let stored = work.stored().await;
    let attempts = stored.object().array("attempts").expect("the rounds");
    let evidence = repair_evidence(attempts.last().expect("a round"), STALL_MS as f64);
    for text in [stored.object().to_json(), evidence.to_json()] {
        assert!(text.contains("refused with ") && !text.contains(CREDENTIAL), "{text}");
    }
}
