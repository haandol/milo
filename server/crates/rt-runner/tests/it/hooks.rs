//! The workspace hooks of a build around Codex, and what a round keeps of a model's candidate.

use std::path::Path;

use cruntime::{Change, Check, RuntimeWorkInput, RuntimeWorkResult, TOOL_VERSION};
use ctx::Ctx;
use domain::Stage;
use rt_process::ExitResult;
use serde_json::{Value, json};

use crate::harness::app_server::{Reply, Turn, write};
use crate::harness::json::{assert_matches, plain, typed};
use crate::harness::network::{Names, PUBLIC, fetch, fetch_refused};
use crate::harness::work::{
    REQUEST_TITLE, answer_check, candidate, change, change_for, check, check_only, completed, file, next_round,
    one_shot, with_workflow, work, write_answer, writer_and_checker,
};
use crate::harness::{Clock, Harness, Setup, action, directory};

const INSTALL: &str =
    r#"mkdir -p node_modules/dep && printf dep > node_modules/dep/index && ln -s dep node_modules/link"#;

/// Passes only with the dependency `afterCreate` installed and the answer Codex wrote.
fn dependency_check() -> Check {
    check("uses the installed dependency", r#"[ "$(cat node_modules/link/index answer.txt)" = depafter ]"#)
}

/// A build with these hooks.
fn hooked(hooks: Value) -> RuntimeWorkInput {
    let mut work = work(Stage::Change, &[dependency_check()]);
    work.run.profile.factory = typed(json!({"hooks": hooks}));
    work.snapshot.files = vec![file("answer.txt", "before"), file("package-lock.json", "original-lock")];
    work
}

fn all_hooks() -> Value {
    json!({
        "afterCreate": format!("{INSTALL} && printf locked-by-hook > package-lock.json"),
        "beforeRun": "mkdir -p .cache && printf warm > .cache/state",
        "afterRun": "printf done > after-run.txt && printf changed-after-run > answer.txt",
        "beforeRemove": "printf bye > before-remove.txt",
    })
}

/// A request's build whose hooks write only what Git ignores, so its cached workspace stays the start point.
fn cached(after_create: &str) -> RuntimeWorkInput {
    let mut work = with_workflow(hooked(json!({
        "afterCreate": after_create,
        "beforeRun": "mkdir -p .cache && printf warm > .cache/state",
        "afterRun": "printf done > after-run.txt",
        "beforeRemove": "printf bye > before-remove.txt",
    })));
    let ignored = "node_modules/\n.cache/\nafter-run.txt\nbefore-remove.txt\n";
    work.snapshot.files = vec![file(".gitignore", ignored), file("answer.txt", "before")];
    work.run.request_id = Some("request-1".to_owned());
    work
}

/// A harness whose Codex answers a change after `act` worked in the workspace.
fn building(work: &RuntimeWorkInput, setup: Setup, act: impl Fn(&Turn) + Send + Sync + 'static) -> Harness {
    let harness = setup.build().observe(work);
    let answer = change_for(work);
    harness.host.on_turn(move |host, turn| {
        host.event("model");
        act(&turn);
        let reply = Reply { answer: answer.clone(), usage: Some((2, 1)), ..Reply::default() };
        async { Ok(reply) }
    });
    harness
}

fn finishes(turn: &Turn) {
    turn.write("answer.txt", "after");
}

/// Builds the work with a Codex that finishes it.
async fn build(work: &RuntimeWorkInput, workspace_cache: Option<&Path>) -> (RuntimeWorkResult, Vec<String>) {
    let setup = Setup { workspace_cache: workspace_cache.map(Into::into), ..Setup::default() };
    let harness = building(work, setup, finishes);
    (harness.perform(work).await, harness.host.events())
}

/// Each hook of the result with its status.
fn steps(result: &RuntimeWorkResult) -> Vec<(&str, &str)> {
    let hooks = result.hooks.iter().flatten();
    hooks.map(|step| (step.hook.as_str(), step.status.as_str())).collect()
}

const CHECKED: &str = "check:uses the installed dependency";

#[tokio::test]
async fn after_create_runs_only_when_a_request_s_workspace_is_made() {
    let cache = directory();
    let first = cached(INSTALL);
    let (one, events) = build(&first, Some(cache.path())).await;
    assert_eq!(events, ["hook:afterCreate", "hook:beforeRun", "model", CHECKED, "hook:afterRun"]);
    assert_eq!(plain(&one.workspace), json!({"state": "created"}));
    assert_matches(&one.candidate.changes, json!([{"path": "answer.txt", "content": "after"}]));

    // The next round's check passes only because the dependency is still there.
    let next = next_round(&first, &one);
    let (two, events) = build(&next, Some(cache.path())).await;
    assert_eq!(events, ["hook:beforeRun", "model", CHECKED, "hook:afterRun"]);
    assert_eq!(plain(&two.workspace), json!({"state": "reused"}));
    assert_matches(
        &two.candidate,
        json!({"changes": [{"path": "answer.txt", "content": "after"}], "checks": [{"status": "passed"}]}),
    );

    // A workspace that is no longer the start point is removed after beforeRemove and prepared again.
    write(&cache.path().join("workspace"), "answer.txt", "tampered");
    let (three, events) = build(&next, Some(cache.path())).await;
    let again = ["hook:beforeRemove", "hook:afterCreate", "hook:beforeRun", "model", CHECKED, "hook:afterRun"];
    assert_eq!(events, again);
    assert_eq!(plain(&three.workspace), json!({"state": "rebuilt", "reason": "mismatch"}));
    assert_eq!(steps(&three).iter().map(|(hook, _)| format!("hook:{hook}")).collect::<Vec<_>>(), {
        let hooks = again.into_iter().filter(|event| event.starts_with("hook:"));
        hooks.collect::<Vec<_>>()
    });
}

/// Leaves the links of a production build, which no candidate may hold.
fn linking_check() -> Check {
    check("build", "mkdir -p .output && ln -sf ../answer.txt .output/answer && ln -sfn /etc .output/outside")
}

#[tokio::test]
async fn a_build_check_s_links_neither_end_the_round_nor_keep_a_later_step_or_hook_from_running() {
    let after_run = || typed(json!({"hooks": {"afterRun": "printf done > after-run.txt"}}));
    // The checker's check runs after a step that may change nothing, and a further step reads the workspace after it.
    let mut checked = writer_and_checker(work(Stage::Change, &[linking_check()]));
    let workflow = checked.run.profile.workflow.as_mut().unwrap();
    let mut last = workflow.steps[1].clone();
    last.id = "last".to_owned();
    last.inputs.extend(last.outputs.clone());
    workflow.handoffs.push(typed(json!({"from": "checker", "to": "last", "artifacts": last.inputs})));
    workflow.steps.push(last);
    checked.run.profile.factory = after_run();
    let harness = Setup::default().build();
    let harness = harness.follow(&checked, [action(write_answer), action(check_only), action(check_only)]);
    let result = harness.perform(&checked).await;
    let kept = json!({"changes": [{"path": "answer.txt", "content": "after"}], "checks": [{"status": "passed"}]});
    assert_eq!((result.interrupted, steps(&result)), (None, vec![("afterRun", "passed")]));
    assert_matches(&result.candidate, kept.clone());
    assert_eq!(harness.host.events(), ["model", "model", "check:build", "model", "check:build", "hook:afterRun"]);

    // A build without a workflow, and one whose workflow is a single step.
    let mut plain = work(Stage::Change, &[linking_check()]);
    plain.run.profile.factory = after_run();
    for work in [plain.clone(), with_workflow(plain)] {
        let (result, events) = build(&work, None).await;
        assert_eq!((result.interrupted, steps(&result)), (None, vec![("afterRun", "passed")]));
        assert_matches(&result.candidate, kept.clone());
        assert_eq!(events, ["model", "check:build", "hook:afterRun"]);
    }
}

#[tokio::test]
async fn the_workspace_is_made_again_after_a_round_whose_after_create_failed() {
    let cache = directory();
    // The installation fails the first time only, as a flaky registry would.
    let marker = cache.path().join("failed-once");
    let marker = marker.display();
    let first = cached(&format!("if [ ! -e {marker} ]; then touch {marker}; exit 1; fi; {INSTALL}"));
    let (one, events) = build(&first, Some(cache.path())).await;
    assert_eq!((events, steps(&one)), (vec!["hook:afterCreate".to_owned()], vec![("afterCreate", "failed")]));

    let (two, events) = build(&next_round(&first, &one), Some(cache.path())).await;
    assert_eq!(plain(&two.workspace), json!({"state": "rebuilt", "reason": "mismatch"}));
    assert_eq!(events[..2], ["hook:beforeRemove", "hook:afterCreate"]);
    assert_matches(&two.candidate, json!({"kind": "change", "checks": [{"status": "passed"}]}));
}

#[tokio::test]
async fn a_profile_without_hooks_tells_its_use_of_the_cache_too() {
    let cache = directory();
    let mut first = cached(INSTALL);
    first.run.profile.factory = None;
    first.run.profile.checks.clear();
    let (one, _) = build(&first, Some(cache.path())).await;
    assert_eq!(plain(&one.workspace), json!({"state": "created"}));
    // Git would track this file, and the start point has none: the next round makes the workspace again.
    write(&cache.path().join("workspace"), "stray.txt", "x");
    let (two, _) = build(&next_round(&first, &one), Some(cache.path())).await;
    assert_eq!(plain(&two.workspace), json!({"state": "rebuilt", "reason": "mismatch"}));
}

#[tokio::test]
async fn the_four_hooks_run_in_order_around_codex_and_their_files_stay_out_of_the_candidate() {
    for work in [hooked(all_hooks()), with_workflow(hooked(all_hooks()))] {
        let (result, events) = build(&work, None).await;
        let around = ["hook:afterCreate", "hook:beforeRun", "model", CHECKED, "hook:afterRun", "hook:beforeRemove"];
        assert_eq!(events, around);
        assert_eq!(result.interrupted, None);
        // Neither the dependency the check used, its symlink, the hook's lockfile nor what afterRun wrote is a change.
        assert_matches(
            &result.candidate,
            json!({
                "kind": "change", "changes": [{"path": "answer.txt", "content": "after"}],
                "checks": [{"name": "uses the installed dependency", "status": "passed", "exitCode": 0}],
            }),
        );
        let passed = ["afterCreate", "beforeRun", "afterRun", "beforeRemove"].map(|hook| (hook, "passed"));
        assert_eq!(steps(&result), passed);
        assert!(result.hooks.iter().flatten().all(|step| step.duration_ms >= 0));
        assert_eq!(
            plain(&result.usage),
            json!({"inputTokens": 2, "outputTokens": 1, "totalTokens": 3, "turns": 1})
        );
    }
}

#[tokio::test]
async fn a_hook_s_change_of_a_tracked_file_counts_once_codex_changes_the_file() {
    let work = hooked(all_hooks());
    let harness = building(&work, Setup::default(), |turn| {
        finishes(turn);
        turn.write("package-lock.json", "locked-by-codex");
    });
    let changes = harness.perform(&work).await.candidate.changes.unwrap();
    let change = |change: Change| (change.path, change.content.unwrap());
    let expected = [("answer.txt", "after"), ("package-lock.json", "locked-by-codex")];
    let expected = expected.map(|(path, content)| (path.to_owned(), content.to_owned()));
    assert_eq!(changes.into_iter().map(change).collect::<Vec<_>>(), expected);
}

#[tokio::test]
async fn a_failed_after_create_ends_the_round_without_codex_and_keeps_earlier_changes() {
    let mut work = with_workflow(hooked(json!({
        "afterCreate": "printf partial > partial.txt; echo install failed; exit 3",
        "beforeRun": "true # before run",
        "beforeRemove": "true # before remove",
    })));
    work.run.changes = typed(json!([{"path": "answer.txt", "content": "previous round", "encoding": "utf8"}]));
    let (result, events) = build(&work, None).await;
    assert_eq!(events, ["hook:afterCreate", "hook:beforeRemove"]);
    assert_eq!(result.interrupted, None);
    assert_matches(
        &result,
        json!({
            "candidate": {
                "kind": "change", "changes": [{"path": "answer.txt", "content": "previous round"}], "checks": [],
            },
            "hooks": [
                {"hook": "afterCreate", "status": "failed", "output": "install failed\n"},
                {"hook": "beforeRemove", "status": "passed"},
            ],
            "usage": {"inputTokens": 0, "outputTokens": 0, "totalTokens": 0, "turns": 0},
        }),
    );
    assert!(result.candidate.summary.unwrap().contains("afterCreate"));
}

#[tokio::test]
async fn a_before_run_past_the_hooks_time_limit_ends_the_round_without_codex() {
    let work = with_workflow(hooked(json!({"beforeRun": "while :; do sleep 1; done", "timeoutMs": 300})));
    let (result, events) = build(&work, None).await;
    assert_eq!((events, steps(&result)), (vec!["hook:beforeRun".to_owned()], vec![("beforeRun", "timed_out")]));
    assert_matches(&result.candidate, json!({"kind": "change", "changes": [], "checks": []}));
    assert!(result.candidate.summary.unwrap().contains("timed out"));
}

#[tokio::test]
async fn a_failed_after_run_or_before_remove_is_recorded_and_changes_no_result() {
    let mut hooks = all_hooks();
    hooks["afterRun"] = "echo cleanup failed >&2; exit 1".into();
    hooks["beforeRemove"] = "exit 2".into();
    let (result, _) = build(&with_workflow(hooked(hooks)), None).await;
    assert_eq!(result.interrupted, None);
    assert_matches(
        &result.candidate,
        json!({"checks": [{"status": "passed"}], "changes": [{"path": "answer.txt"}]}),
    );
    assert_eq!(steps(&result)[2..], [("afterRun", "failed"), ("beforeRemove", "failed")]);
    assert_eq!(result.hooks.unwrap()[2].output, "cleanup failed\n");
}

#[tokio::test]
async fn the_hooks_a_round_has_no_time_for_are_recorded_as_not_run() {
    let declared = json!({"afterRun": "printf done > after-run.txt", "beforeRemove": "true"});
    for work in [hooked(declared.clone()), with_workflow(hooked(declared))] {
        for is_cancelled in [false, true] {
            let clock = Clock::default();
            let (ctx, cancel) = Ctx::background().with_cancel();
            let (time, past) = (clock.clone(), work.remaining_ms + 1.0);
            let harness = building(&work, Setup { clock: Some(clock), ..Setup::default() }, move |turn| {
                finishes(turn);
                if is_cancelled { cancel.cancel() } else { time.set(past) }
            });
            let result = harness.perform_in(&ctx, &work).await;
            assert_eq!(harness.host.events(), ["model"]);
            let not_run =
                |hook| json!({"hook": hook, "status": "timed_out", "durationMs": 0, "output": "", "notRun": true});
            let expected = json!({"interrupted": true, "hooks": [not_run("afterRun"), not_run("beforeRemove")]});
            assert_matches(&result, expected);
        }
    }
}

#[tokio::test]
async fn hooks_reach_only_public_names_and_checks_read_what_they_fetched_without_a_network() {
    let mut work = hooked(json!({
        "afterCreate": fetch("http://registry.example.test/pkg", "fetched.txt"),
        "beforeRun": fetch_refused(),
    }));
    let read =
        check("reads what the hook fetched", r#"[ "$(cat fetched.txt answer.txt)" = "200 registry-okafter" ]"#);
    work.run.profile.checks = vec![read];
    let work = with_workflow(work);

    let names = Names::new().await;
    let setup = Setup { network: Some(names.clone()), ..Setup::default() };
    let harness = building(&work, setup, finishes);
    let result = harness.perform(&work).await;
    assert_matches(
        &result,
        json!({
            "hooks": [
                {"hook": "afterCreate", "status": "passed", "output": "200\n"},
                {"hook": "beforeRun", "status": "passed", "output": "403\n403\n403\n"},
            ],
            // The download itself is not a change.
            "candidate": {"checks": [{"status": "passed"}], "changes": [{"path": "answer.txt"}]},
        }),
    );
    assert_eq!(names.dialled(), [PUBLIC]);
    // A hook and a check have a loopback of their own, and nothing else.
    assert!(harness.host.commands().iter().all(|command| command.loopback));
}

#[tokio::test]
async fn changes_are_read_from_the_tree_and_checks_run_whatever_the_model_claims() {
    let work = work(Stage::Change, &[answer_check()]);
    let harness = Setup::default().build();
    harness.host.on_turn(|_, turn| {
        assert!(turn.text.contains(REQUEST_TITLE));
        finishes(&turn);
        let mut answer = change("Verified candidate.");
        answer["changes"] = json!([{"path": "invented.txt", "content": "fake", "encoding": "utf8"}]);
        answer["checks"] = json!([{
            "name": "model says passed", "command": [], "status": "passed", "exitCode": 0, "durationMs": 0,
            "summary": "fake",
        }]);
        async { Ok(Reply { answer, ..Reply::default() }) }
    });
    let result = harness.perform(&work).await;
    assert_matches(
        &result.candidate,
        json!({
            "kind": "change", "changes": [{"path": "answer.txt", "content": "after"}],
            "checks": [{"name": "actual answer", "status": "passed", "exitCode": 0}],
        }),
    );
    assert_eq!(harness.host.commands().len(), 1);
    let written = plain(&result).to_string();
    assert!(!written.contains("invented.txt") && !written.contains("model says passed"), "{written}");
}

#[tokio::test]
async fn a_check_that_rewrites_the_source_it_verifies_invalidates_the_round() {
    let work = work(Stage::Change, &[answer_check()]);
    let harness = building(&work, Setup::default(), |_| {});
    harness.host.on_command(|_, _, command, _| {
        write(&command.workspace, "answer.txt", "mutated by check");
        async { Ok(completed("")) }
    });
    assert_matches(
        &harness.perform(&work).await,
        json!({"interrupted": true, "candidate": {"changes": [], "checks": []}}),
    );
}

#[tokio::test]
async fn a_valid_candidate_is_kept_when_the_round_ends_or_its_validation_fails_after_the_model() {
    for kind in [Stage::Baseline, Stage::Ontology] {
        let work = work(kind, &[]);
        let (ctx, cancel) = Ctx::background().with_cancel();
        let harness = Setup::default().build();
        harness.host.on_codex(move |_, _, _| {
            if kind == Stage::Baseline {
                cancel.cancel();
            }
            let answer = one_shot(&candidate(kind), 5, 7);
            async { Ok(answer) }
        });
        // The ontology's validator refuses the candidate.
        harness.host.on_command(|_, _, _, _| async {
            Ok(ExitResult { code: Some(1), terminated: true, ..ExitResult::default() })
        });
        assert_matches(
            &harness.perform_in(&ctx, &work).await,
            json!({
                "interrupted": true, "candidate": {"kind": kind, "toolVersion": TOOL_VERSION},
                "usage": {"inputTokens": 5, "outputTokens": 7},
            }),
        );
    }
}
