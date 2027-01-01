//! The UI test lane of an evaluation: when it runs, what each side gets, and that it changes nothing of the assessment.

use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use cruntime::{
    RuntimeError, RuntimeWorkInput, RuntimeWorkResult, RuntimeWorkResultUiReport as Report,
    RuntimeWorkResultUiReportResult as TestResult, UI_LOGIN_STEPS_MAX, UI_SCREENS_MAX, UI_TESTS_MAX,
};
use domain::{UiAccountValue, accounts_json};
use fingerprint::fingerprint;
use rt_browser::uitest::SIDE_STEPS;
use rt_process::ExitResult;
use rt_sandbox::hooks::PROXY_SOCKET;
use rt_sandbox::sandbox::{LANGUAGE_TOOLS_ROOT, Tools, dependency_cache_of};
use rt_testkit::browser::PNG;
use serde_json::{Value, json};

use crate::harness::app_server::Turn;
use crate::harness::host::Command;
use crate::harness::json::{assert_matches, plain, typed};
use crate::harness::phases::{probes, stalled, write_probes};
use crate::harness::ui::{PASSWORD, USERNAME, browse, stand, ui_tests, ui_work, write_ui_tests};
use crate::harness::{Action, Clock, Harness, Setup, action, files};

const SIDE_HOOK: &str = "hook:afterCreate";
/// The events of both sides, each prepared before it starts.
const SIDES: [&str; 4] = [SIDE_HOOK, "ui-base", SIDE_HOOK, "ui-candidate"];
const PROBES: [&str; 4] = ["command"; 4];

/// The evaluation of a build that did not change the balance, whose probe therefore fails on both sides.
fn unchanged() -> RuntimeWorkInput {
    let mut work = ui_work();
    work.run.changes.retain(|change| change.path != "ledger/balance.txt");
    work
}

/// The probes with one of the balance that passes on both sides, which proves nothing.
fn unproven() -> Value {
    let mut probes = probes();
    probes[0]["files"][0]["content"] = "exit 0\n".into();
    probes
}

/// The evaluation with its probes and UI tests fixed.
fn fixed(mut work: RuntimeWorkInput, probes: Value) -> RuntimeWorkInput {
    work.evaluation_probes = Some(typed(probes));
    work.evaluation_ui_tests = Some(typed(ui_tests()));
    work
}

fn judges(next: &str) -> Action {
    let verdict = json!({"next": next, "feedback": "Store after."});
    action(|_| verdict)
}

fn report(result: &RuntimeWorkResult) -> &Report {
    result.ui_report.as_ref().expect("the lane is reported")
}

/// The status of each test on the base and on the candidate.
fn statuses(report: &Report) -> Vec<[&str; 2]> {
    let of_both = |result: &TestResult| [result.base.status.as_str(), result.candidate.status.as_str()];
    report.results.iter().map(of_both).collect()
}

/// The commands of the sides, apart from their preparation: the base's and then the candidate's.
fn sides(harness: &Harness) -> Vec<Command> {
    let is_side = |command: &Command| command.dependency_cache && command.hook().is_none();
    harness.host.commands().into_iter().filter(is_side).collect()
}

fn side_events(harness: &Harness) -> Vec<String> {
    let own = |event: &String| event.starts_with("ui-") || event.starts_with("hook:");
    harness.host.events().into_iter().filter(own).collect()
}

/// What an evaluation asked its models, and how it ended. The judge must find the UI test files where the writer left
/// them.
async fn without_the_lane(work: &RuntimeWorkInput) -> (Vec<String>, Vec<String>, Value) {
    let judges = action(|turn| {
        let files = files(&turn.workspace);
        for name in ["balance-after", "notes-kept"] {
            assert!(files.contains(&format!(".milo-evaluation/ui/{name}.json")), "{files:?}");
        }
        json!({"next": "rebuild", "feedback": "Store after."})
    });
    let harness = stand(work, [action(write_ui_tests), judges]);
    let result = plain(&harness.perform(work).await);
    let prompts = harness.host.asked().into_iter().map(|turn| turn.text).collect();
    (prompts, harness.host.events(), result)
}

#[tokio::test]
async fn the_lane_changes_nothing_when_a_preview_or_ui_test_is_missing_or_a_benchmark_is_replayed() {
    let mut neither = unchanged();
    let factory = neither.run.profile.factory.as_mut().unwrap();
    (factory.preview, factory.ui_test) = (None, None);
    let expected = without_the_lane(&neither).await;
    assert_eq!(expected.1, ["model", "command", "command", "command", "command", "model"]);
    assert_eq!(expected.2.get("uiReport"), None);
    let changes: [fn(&mut RuntimeWorkInput); 3] = [
        |work| work.run.profile.factory.as_mut().unwrap().preview = None,
        |work| work.run.profile.factory.as_mut().unwrap().ui_test = None,
        |work| work.run.benchmark = typed(json!({"arm": "current", "caseKey": "case", "id": "benchmark"})),
    ];
    for change in changes {
        let mut work = unchanged();
        change(&mut work);
        assert_eq!(without_the_lane(&work).await, expected);
    }
}

#[tokio::test]
async fn the_assessment_is_the_same_whatever_the_ui_tests_do() {
    /// Writes the UI tests, or instead one of an unknown step.
    fn writes(is_judged: bool, is_malformed: bool) -> Action {
        action(move |turn| {
            let answer = if is_malformed {
                let hovers = r#"{"scenarioId":"balance-after","steps":[{"action":"hover"}]}"#;
                turn.write(".milo-evaluation/ui/broken.json", hovers);
                write_probes(turn)
            } else {
                write_ui_tests(turn)
            };
            if is_judged {
                turn.write(".milo-evaluation/balance-after.sh", "exit 0\n");
            }
            answer
        })
    }
    let both = |base: &str, candidate: &str| json!({"base": {"status": base}, "candidate": {"status": candidate}});
    let cannot_start = ExitResult { code: Some(64), terminated: true, ..ExitResult::default() };
    for is_judged in [false, true] {
        let actions = |is_malformed: bool| {
            [writes(is_judged, is_malformed)].into_iter().chain(is_judged.then(|| judges("accept")))
        };
        let mut off = ui_work();
        off.run.profile.factory.as_mut().unwrap().ui_test = None;
        let expected = stand(&off, actions(false)).perform(&off).await.business_assessment.unwrap();
        assert_eq!(expected.verdict.is_some(), is_judged);

        for (variant, reported) in [
            ("all pass", json!({"results": [both("passed", "passed"), both("passed", "passed")]})),
            ("the candidate fails", json!({"results": [both("passed", "failed"), both("passed", "failed")]})),
            (
                "malformed",
                json!({
                    "status": "skipped", "skipReason": "no_tests", "tests": [],
                    "refused": [{"file": ".milo-evaluation/ui/broken.json", "reason": "malformed"}],
                }),
            ),
            (
                "the base cannot start",
                json!({"sides": {"base": {"ran": false, "reason": "not_ready"}, "candidate": {"ran": true}}}),
            ),
        ] {
            let work = ui_work();
            let harness = Setup::default().build().follow(&work, actions(variant == "malformed"));
            let cannot_start = cannot_start.clone();
            let harness = browse(harness, move |side| match variant {
                "the candidate fails" if side.is_candidate => {
                    side.browser.as_mut().unwrap().fail = vec!["Page.navigate"];
                }
                "the base cannot start" if !side.is_candidate => {
                    (side.browser, side.end) = (None, cannot_start.clone());
                }
                _ => {}
            });
            let result = harness.perform(&work).await;
            assert_eq!(result.business_assessment.as_ref(), Some(&expected), "{variant}");
            assert_eq!((result.interrupted, result.stalled), (None, None));
            assert_matches(report(&result), reported);
        }
    }
}

#[tokio::test]
async fn each_side_has_a_workspace_of_its_own_prepared_by_after_create_alone() {
    let work = ui_work();
    // Where the change rounds keep their workspace and its dependency cache.
    let storage = tempfile::tempdir().unwrap();
    let setup = Setup { workspace_cache: Some(storage.path().into()), ..Setup::default() };
    let harness = browse(setup.build().follow(&work, [action(write_ui_tests)]), |_| {});
    // What a side's workspace holds as its process starts: the hook's file, and the change on the candidate alone.
    let held = Arc::new(Mutex::new(Vec::new()));
    let (note, others) = (held.clone(), harness.host.command_handler());
    harness.host.on_command(move |host, ctx, command, files| {
        if command.dependency_cache && command.hook().is_none() {
            let holds = |path: &str| command.workspace.join(path).exists();
            note.lock().unwrap().push([holds("hook-ran"), holds("before-run"), holds("ledger/extra.md")]);
        }
        others(host, ctx, (command, files))
    });
    let result = harness.perform(&work).await;
    assert_eq!(*held.lock().unwrap(), [[true, false, false], [true, false, true]]);
    let events = harness.host.events();
    assert_eq!(events, ["model"].into_iter().chain(PROBES).chain(SIDES).collect::<Vec<_>>());
    let ran = json!({
        "ran": true, "reason": null, "preparation": {"status": "passed"}, "browser": "HeadlessChrome/stand-in",
    });
    assert_matches(
        report(&result),
        json!({
            "planRevision": 2, "status": "ran", "skipReason": null, "tests": ui_tests(), "refused": [],
            "sides": {"base": ran, "candidate": ran},
        }),
    );
    // The round's hooks tell nothing of the sides.
    assert_eq!(result.hooks, None);

    let commands = harness.host.commands();
    let hooks: Vec<_> = commands.iter().filter(|command| command.hook().is_some()).collect();
    let sides = sides(&harness);
    assert_eq!((hooks.len(), sides.len()), (2, 2));
    assert_ne!(sides[0].workspace, sides[1].workspace);
    let caches: Vec<_> = sides.iter().map(|side| dependency_cache_of(&side.workspace)).collect();
    assert_ne!(caches[0], caches[1]);
    assert!(!caches.iter().any(|cache| cache.starts_with(storage.path())), "{caches:?}");
    let account = UiAccountValue { name: "member".into(), username: USERNAME.into(), password: PASSWORD.into() };
    for (hook, side) in hooks.iter().zip(&sides) {
        assert!(hook.dependency_cache && hook.workspace == side.workspace && !side.workspace.exists());
        // The path of a Unix socket is short: the proxy's is in the task's root, beside the side's directory.
        let above = |path: &Path| path.parent().unwrap().parent().unwrap().to_owned();
        assert_eq!(above(hook.mounted(PROXY_SOCKET).unwrap()), above(&hook.workspace));
        // The accounts go to the side's process through its input alone.
        assert!(side.loopback && side.mounts.is_empty() && side.env.is_empty());
        assert_eq!(side.input, accounts_json(std::slice::from_ref(&account)));
    }

    // The declared sign-in comes before the test's own steps.
    let steps = &report(&result).results[0].candidate.steps;
    let phases: Vec<_> = steps.iter().map(|step| (step.phase.as_str(), step.status.as_str())).collect();
    assert_eq!(phases, [[("login", "passed"); UI_LOGIN_STEPS_MAX].as_slice(), &[("test", "passed"); 2]].concat());
    // Both sides captured the same pages, and each capture is carried once.
    assert_eq!(report(&result).screens.len(), 2);
}

#[tokio::test]
async fn each_side_runs_with_the_declared_tools_and_a_seed_without_a_limit_has_a_minute() {
    let mut timeouts = Vec::new();
    for seconds in [Some(1), None] {
        let mut work = ui_work();
        work.remaining_ms = 1_800_000.0;
        let factory = work.run.profile.factory.as_mut().unwrap();
        factory.tools = typed(json!({"fakepy": "3.13"}));
        factory.ui_test.as_mut().unwrap().seed_seconds = seconds;
        let harness = stand(&work, [action(write_ui_tests)]);
        let result = harness.perform(&work).await;
        assert_eq!(statuses(report(&result)), [["passed"; 2]; 2]);
        let installed = Tools {
            source: harness.root.path().join("language-tools"),
            path: vec![format!("{LANGUAGE_TOOLS_ROOT}/installs/fakepy/3.13/bin")],
        };
        let commands = harness.host.commands();
        let of_a_side: Vec<_> = commands.iter().filter(|command| command.dependency_cache).collect();
        assert_eq!(of_a_side.len(), 4);
        assert!(of_a_side.iter().all(|command| command.tools.as_ref() == Some(&installed)));
        timeouts.push(sides(&harness)[0].timeout);
    }
    assert_eq!(timeouts[1] - timeouts[0], Duration::from_secs(59));
    assert!(SIDE_STEPS == Duration::from_secs(5 * 60) && timeouts[0] > SIDE_STEPS);
}

#[tokio::test]
async fn a_failed_after_create_leaves_only_its_own_side_out() {
    let mut work = ui_work();
    // The candidate alone has the file.
    let hooks = work.run.profile.factory.as_mut().unwrap().hooks.as_mut().unwrap();
    hooks.after_create = Some("test ! -e ledger/extra.md".to_owned());
    let harness = stand(&work, [action(write_ui_tests)]);
    let result = harness.perform(&work).await;
    assert_eq!((result.interrupted, &result.hooks), (None, &None));
    let left_out = json!({
        "base": {"status": "passed"}, "candidate": {"status": "not_run", "reason": "side_not_run", "steps": []},
    });
    assert_matches(
        report(&result),
        json!({
            "sides": {
                "base": {"ran": true, "preparation": {"status": "passed"}},
                "candidate": {
                    "ran": false, "reason": "preparation_failed", "preparation": {"status": "failed"}, "log": "",
                    "browser": null,
                },
            },
            "results": [left_out, left_out],
        }),
    );
    assert_eq!(side_events(&harness), SIDES[..3]);
}

#[tokio::test]
async fn an_evaluation_with_too_little_time_left_for_a_side_skips_it_and_still_answers() {
    /// This leaves 100 seconds: more than the lane keeps for the round, and less than a side needs to start.
    const LATE: f64 = 500_000.0;
    let work = ui_work();
    let clock = Clock::default();
    let time = clock.clone();
    let writes = action(move |turn| {
        time.set(LATE);
        write_ui_tests(turn)
    });
    let harness = Setup { clock: Some(clock), ..Setup::default() }.build().follow(&work, [writes]);
    let harness = browse(harness, |_| {});
    let result = harness.perform(&work).await;
    assert_eq!(result.interrupted, None);
    assert_eq!(result.business_assessment.as_ref().unwrap().receipts.len(), 2);
    assert_matches(
        report(&result),
        json!({
            "status": "skipped", "skipReason": "time_exhausted", "sides": null, "tests": ui_tests(), "results": [],
            "screens": [],
        }),
    );
    assert!(side_events(&harness).is_empty());

    let clock = Clock::default();
    let time = clock.clone();
    let harness = Setup { clock: Some(clock), ..Setup::default() }.build();
    let harness = browse(harness.follow(&work, [action(write_ui_tests)]), move |_| time.set(LATE));
    let result = harness.perform(&work).await;
    assert_eq!(result.interrupted, None);
    assert_matches(
        &report(&result).sides,
        json!({
            "base": {"ran": true}, "candidate": {"ran": false, "reason": "time_exhausted", "preparation": null},
        }),
    );
    assert_eq!(statuses(report(&result)), [["passed", "not_run"]; 2]);
    assert_eq!(side_events(&harness), SIDES[..2]);
}

#[tokio::test]
async fn a_failed_or_unproven_evaluation_skips_the_lane_and_keeps_its_tests() {
    for (work, next, skipped) in [
        (fixed(unchanged(), probes()), "accept", Some("scenario_failed")),
        // An answer outside the schema is no choice.
        (fixed(ui_work(), unproven()), "pass", Some("unproven")),
        (fixed(ui_work(), unproven()), "rebuild", Some("unproven")),
        (fixed(ui_work(), unproven()), "accept", None),
    ] {
        let harness = stand(&work, [judges(next)]);
        let result = harness.perform(&work).await;
        let report = report(&result);
        assert_eq!(plain(&report.tests), ui_tests());
        if let Some(reason) = skipped {
            assert_matches(
                report,
                json!({"status": "skipped", "skipReason": reason, "sides": null, "results": []}),
            );
            assert!(side_events(&harness).is_empty());
        } else {
            assert_matches(report, json!({"status": "ran", "skipReason": null}));
            assert_eq!(side_events(&harness), SIDES);
        }
    }
}

#[tokio::test]
async fn a_stalled_judge_leaves_the_written_tests_in_the_report() {
    let work = unchanged();
    let writes = action(|turn| {
        turn.write(".milo-evaluation/ui/zz-broken.json", "not json");
        write_ui_tests(turn)
    });
    let harness = stand(&work, [writes, action(|_| stalled())]);
    let result = harness.perform(&work).await;
    assert_matches(&result, json!({"stalled": true, "stalledProcess": "evaluating"}));
    assert_eq!(
        plain(report(&result)),
        json!({
            "planRevision": 2, "status": "skipped", "skipReason": "not_run", "sides": null, "tests": ui_tests(),
            "refused": [
                {"file": ".milo-evaluation/ui/zz-broken.json", "scenarioId": null, "reason": "malformed"},
            ],
            "results": [], "screens": [],
        })
    );
    assert!(side_events(&harness).is_empty());
}

#[tokio::test]
async fn fixed_ui_tests_run_without_a_writer() {
    let work = fixed(ui_work(), probes());
    let harness = stand(&work, []);
    let result = harness.perform(&work).await;
    assert_eq!(harness.host.events(), PROBES.into_iter().chain(SIDES).collect::<Vec<_>>());
    let report = report(&result);
    assert_matches(report, json!({"status": "ran", "tests": ui_tests(), "refused": []}));
    assert_eq!(statuses(report), [["passed"; 2]; 2]);
    for (result, test) in report.results.iter().zip(&report.tests) {
        assert_eq!((&result.scenario_id, &result.digest), (&test.scenario_id, &fingerprint(test).unwrap()));
    }
}

#[tokio::test]
async fn the_judge_sees_no_ui_test_and_a_probe_s_file_among_them_stays_the_probe_s() {
    const PROBE: &str = ".milo-evaluation/ui/notes.sh";
    let work = unchanged();
    let writes = action(|turn: &Turn| {
        let mut answer = write_ui_tests(turn);
        std::fs::rename(turn.workspace.join(".milo-evaluation/notes-kept.sh"), turn.workspace.join(PROBE)).unwrap();
        answer["probes"][1]["paths"] = json!([PROBE]);
        answer["probes"][1]["command"] = json!(["sh", PROBE]);
        answer
    });
    let judges = action(|turn| {
        assert_eq!(files(&turn.workspace), [".milo-evaluation/balance-after.sh", PROBE, "PLAN.json"]);
        json!({"next": "rebuild", "feedback": "Store after."})
    });
    let harness = stand(&work, [writes, judges]);
    let result = harness.perform(&work).await;
    assert_eq!(harness.host.asked().len(), 2);
    assert_matches(
        report(&result),
        json!({"tests": ui_tests(), "refused": [{"file": PROBE, "reason": "probe_file"}]}),
    );
    assert_matches(
        &result.business_assessment.unwrap().receipts[1],
        json!({"scenarioId": "notes-kept", "candidate": {"status": "passed"}}),
    );
}

#[tokio::test]
async fn no_value_of_an_account_leaves_the_evaluation() {
    let work = ui_work();
    // The dashboard shows the username, and a test that expects another text reports what it saw.
    let writes = action(|turn| {
        let answer = write_ui_tests(turn);
        let mut test = ui_tests()[0].take();
        test["steps"] = json!([{"action": "expect", "assert": {"kind": "text", "text": "Goodbye"}}]);
        turn.write(".milo-evaluation/ui/balance-after.json", &test.to_string());
        answer
    });
    let harness = browse(Setup::default().build().follow(&work, [writes]), |side| {
        side.end.stdout = format!("created {USERNAME} with password {PASSWORD}\n");
    });
    let result = harness.perform(&work).await;
    for text in [&plain(&result).to_string(), &harness.host.asked()[0].text] {
        assert!(!text.contains(USERNAME) && !text.contains(PASSWORD), "{text}");
    }
    let log = &report(&result).sides.as_ref().unwrap().base.log;
    assert!(log.contains("[account:member.password]") && log.contains("[account:member.username]"), "{log}");
    let failed = &report(&result).results[0].candidate.steps[UI_LOGIN_STEPS_MAX];
    assert!(failed.observed.as_ref().unwrap().contains("Welcome, [account:member.username]"), "{failed:?}");
}

#[tokio::test]
async fn a_side_whose_end_is_not_confirmed_ends_the_round_as_unknown() {
    let work = ui_work();
    let harness = Setup::default().build().follow(&work, [action(write_ui_tests)]);
    let harness = browse(harness, |side| side.end.terminated = !side.is_candidate);
    assert_eq!(harness.fail(&work).await, RuntimeError::OutcomeUnknown);
    assert_eq!(side_events(&harness), SIDES);
}

#[tokio::test]
async fn a_report_carries_each_capture_once_and_no_more_than_the_contract_s_most() {
    let mut work = fixed(ui_work(), probes());
    let shot = |label: &str| json!({"action": "screenshot", "label": label});
    let captures = json!({
        "scenarioId": "notes-kept", "steps": [{"action": "goto", "route": "/"}, shot("a"), shot("b"), shot("c")],
    });
    work.evaluation_ui_tests = Some(vec![typed(captures); UI_TESTS_MAX]);
    let taken = Arc::new(AtomicUsize::new(0));
    let harness = browse(Setup::default().build().follow(&work, []), move |side| {
        // No capture is like another.
        let taken = taken.clone();
        side.browser.as_mut().unwrap().capture =
            Some(Box::new(move |_| [PNG, &taken.fetch_add(1, Ordering::Relaxed).to_be_bytes()].concat()));
    });
    let result = harness.perform(&work).await;
    let report = report(&result);
    assert_eq!(report.screens.len(), UI_SCREENS_MAX);
    let mut captured = 0;
    let steps = plain(&report.results);
    let steps = steps.as_array().unwrap().iter().flat_map(|result| [&result["base"], &result["candidate"]]);
    let steps: Vec<_> = steps.flat_map(|side| side["steps"].as_array().unwrap()).collect();
    let mut omitted = 0;
    for step in &steps {
        assert_eq!(step["status"], "passed");
        let (screen, digest) = (&step["screen"], &step["screen"]["digest"]);
        match screen["status"].as_str() {
            Some("captured") => {
                assert!(report.screens.iter().any(|carried| *digest == *carried.digest), "{screen}");
                captured += 1;
            }
            Some("omitted") => {
                assert!(digest.is_null());
                omitted += 1;
            }
            _ => assert!(screen.is_null(), "{screen}"),
        }
    }
    assert_eq!((captured, omitted), (UI_SCREENS_MAX, 2 * UI_TESTS_MAX * 3 - UI_SCREENS_MAX));
}
