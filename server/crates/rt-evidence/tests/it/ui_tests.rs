use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use cruntime::{
    Action, By, RuntimeWorkResultUiReportRefusedReason as Reason, UiStep, UiTarget, UiTest, UiValue, UiValueField,
};
use domain::EVALUATION_DIRECTORY;
use jsjson::to_value;
use rt_evidence::evaluationfiles::{
    UI_TEST_DIRECTORY, UiRefusal, UiTestScope, WrittenUiTests, read_probes, read_ui_tests, remove_ui_tests,
};

use crate::fixture::{declare, evaluator, link, strings};

fn ui_path(name: &str) -> String {
    format!("{UI_TEST_DIRECTORY}/{name}")
}

fn goto(route: &str) -> UiStep {
    UiStep { route: Some(route.into()), ..UiStep::new(Action::Goto) }
}

fn screenshot(label: impl Into<String>) -> UiStep {
    UiStep { label: Some(label.into()), ..UiStep::new(Action::Screenshot) }
}

/// A step that fills a field with a value of the account.
fn fill(account: &str) -> UiStep {
    UiStep {
        target: Some(UiTarget { name: Some("Email".into()), ..UiTarget::new(By::Name) }),
        value: Some(UiValue {
            account: Some(account.into()),
            field: Some(UiValueField::Username),
            ..UiValue::new(cruntime::From::Account)
        }),
        ..UiStep::new(Action::Fill)
    }
}

fn test_of(scenario: &str, account: Option<&str>, steps: Vec<UiStep>) -> UiTest {
    UiTest { scenario_id: scenario.into(), account: account.map(Into::into), steps }
}

/// The smallest test of a scenario.
fn visit(scenario: &str) -> UiTest {
    test_of(scenario, None, vec![goto("/accounts")])
}

fn text(test: &UiTest) -> String {
    jsjson::encode(test).unwrap()
}

/// Reads the UI tests of two planned scenarios and one declared account.
fn read(root: &Path, login: bool, probe_files: &[&str]) -> WrittenUiTests {
    let scenarios = strings(&["balance-after", "notes-kept"]);
    let accounts = strings(&["member"]);
    let scope = UiTestScope { scenarios: &scenarios, accounts: &accounts, login };
    read_ui_tests(root, scope, &strings(probe_files))
}

/// Reads the UI tests of the scenarios, without an account.
fn read_of(root: &Path, scenarios: &[&str]) -> WrittenUiTests {
    read_ui_tests(root, UiTestScope { scenarios: &strings(scenarios), accounts: &[], login: false }, &[])
}

fn scenarios_of(written: &WrittenUiTests) -> Vec<&str> {
    written.tests.iter().map(|test| test.scenario_id.as_str()).collect()
}

fn refusal(name: &str, scenario: Option<&str>, reason: Reason) -> UiRefusal {
    UiRefusal { file: ui_path(name), scenario_id: scenario.map(Into::into), reason }
}

fn refused_directory() -> WrittenUiTests {
    let refusal = UiRefusal { file: UI_TEST_DIRECTORY.into(), scenario_id: None, reason: Reason::UnsafePath };
    WrittenUiTests { tests: Vec::new(), refused: vec![refusal] }
}

#[test]
fn the_ui_test_directory_is_inside_the_evaluation_directory() {
    assert_eq!(UI_TEST_DIRECTORY, format!("{EVALUATION_DIRECTORY}ui"));
}

/// An account placeholder is kept as it was written: the runner puts the account's value in only as the step runs.
#[test]
fn the_written_ui_tests_are_read_in_file_name_order() {
    let steps = vec![goto("/settings"), fill("member"), screenshot("settings")];
    let balance = test_of("balance-after", Some("member"), steps);
    let root = evaluator([
        (ui_path("b-notes.json"), text(&visit("notes-kept"))),
        (ui_path("a-balance.json"), text(&balance)),
    ]);
    let want = WrittenUiTests { tests: vec![balance, visit("notes-kept")], refused: Vec::new() };
    assert_eq!(read(root.path(), true, &[]), want);
}

/// The files hold tests of the scenarios in `tests` alone; every other file is refused as `refused` says.
#[track_caller]
fn assert_read(
    files: &[(&str, String)],
    login: bool,
    probe_files: &[&str],
    tests: &[&str],
    refused: &[(&str, Option<&str>, Reason)],
) {
    let root = evaluator(files.iter().map(|(name, content)| (ui_path(name), content)));
    let written = read(root.path(), login, probe_files);
    assert_eq!(scenarios_of(&written), tests);
    let refused: Vec<UiRefusal> =
        refused.iter().map(|(name, scenario, reason)| refusal(name, *scenario, *reason)).collect();
    assert_eq!(written.refused, refused);
}

#[test]
fn only_a_regular_file_with_a_ui_test_name_is_read() {
    let balance = text(&visit("balance-after"));
    assert_read(
        &[
            ("Upper.json", balance.clone()),
            ("notes.txt", balance.clone()),
            (".hidden.json", balance.clone()),
            ("ok.json", text(&visit("notes-kept"))),
        ],
        false,
        &[],
        &["notes-kept"],
        &[
            (".hidden.json", None, Reason::UnsafePath),
            ("Upper.json", None, Reason::UnsafePath),
            ("notes.txt", None, Reason::UnsafePath),
        ],
    );
    let directory = [("nested.json/a.json", balance.clone())];
    assert_read(&directory, false, &[], &[], &[("nested.json", None, Reason::UnsafePath)]);
    let longest = format!("{}.json", "a".repeat(64));
    let too_long = format!("{}.json", "a".repeat(65));
    assert_read(
        &[(&longest, balance.clone()), (&too_long, balance)],
        false,
        &[],
        &["balance-after"],
        &[(&too_long, None, Reason::UnsafePath)],
    );
}

#[test]
fn a_probes_file_and_a_directory_of_probe_files_are_not_ui_tests() {
    assert_read(
        &[
            ("probe.json", "not a UI test".into()),
            ("lib/shared.cjs", "shared".into()),
            ("ok.json", text(&visit("balance-after"))),
        ],
        false,
        &[&ui_path("probe.json"), &ui_path("lib/shared.cjs"), ".milo-evaluation/balance.cjs"],
        &["balance-after"],
        &[("lib", None, Reason::ProbeFile), ("probe.json", None, Reason::ProbeFile)],
    );
}

#[test]
fn a_file_that_is_no_contract_ui_test_is_malformed() {
    let presses = |count: usize| {
        let press = UiStep { key: Some(cruntime::UiStepKey::Tab), ..UiStep::new(Action::Press) };
        text(&test_of("balance-after", None, vec![press; count]))
    };
    assert_read(
        &[
            ("a.json", "{".into()),
            ("b.json", r#"{"scenarioId":"balance-after","steps":[{"action":"evaluate","script":"1"}]}"#.into()),
            ("c.json", presses(31)),
            ("d.json", presses(30)),
        ],
        false,
        &[],
        &["balance-after"],
        &[
            ("a.json", None, Reason::Malformed),
            ("b.json", None, Reason::Malformed),
            ("c.json", None, Reason::Malformed),
        ],
    );
}

#[test]
fn a_test_is_the_only_one_of_a_planned_scenario() {
    let unplanned = [("a.json", text(&visit("unplanned")))];
    assert_read(&unplanned, false, &[], &[], &[("a.json", Some("unplanned"), Reason::UnknownScenario)]);
    let twice = [("a.json", text(&visit("balance-after"))), ("b.json", text(&visit("balance-after")))];
    let refused = [("b.json", Some("balance-after"), Reason::Duplicate)];
    assert_read(&twice, false, &[], &["balance-after"], &refused);
}

#[test]
fn a_test_names_only_declared_accounts_and_signs_in_only_when_it_can() {
    let filling = |account: &str| text(&test_of("notes-kept", None, vec![fill(account)]));
    let signed_in = |account: &str| text(&test_of("balance-after", Some(account), vec![goto("/accounts")]));
    assert_read(
        &[("a.json", signed_in("guest")), ("b.json", filling("guest"))],
        true,
        &[],
        &[],
        &[
            ("a.json", Some("balance-after"), Reason::UnknownAccount),
            ("b.json", Some("notes-kept"), Reason::UnknownAccount),
        ],
    );
    // A placeholder needs no sign-in.
    assert_read(
        &[("a.json", signed_in("member")), ("b.json", filling("member"))],
        false,
        &[],
        &["notes-kept"],
        &[("a.json", Some("balance-after"), Reason::NoLogin)],
    );
}

#[test]
fn a_test_takes_at_most_three_screenshots() {
    let shots = |scenario: &str, count: usize| {
        let steps = (0..count).map(|shot| screenshot(format!("shot {shot}"))).collect();
        text(&test_of(scenario, None, steps))
    };
    assert_read(
        &[("a.json", shots("balance-after", 4)), ("b.json", shots("notes-kept", 3))],
        false,
        &[],
        &["notes-kept"],
        &[("a.json", Some("balance-after"), Reason::TooManyScreenshots)],
    );
}

/// A symbolic link is never followed, whatever it names.
#[test]
fn a_linked_ui_test_or_directory_is_refused() {
    let elsewhere = evaluator([("ui/a.json", text(&visit("balance-after")))]);

    let root = evaluator([(ui_path("ok.json"), text(&visit("notes-kept")))]);
    link(root.path(), &ui_path("linked.json"), elsewhere.path().join("ui/a.json"));
    let written = read(root.path(), false, &[]);
    assert_eq!(scenarios_of(&written), ["notes-kept"]);
    assert_eq!(written.refused, [refusal("linked.json", None, Reason::UnsafePath)]);

    let linked = evaluator([(".milo-evaluation/probe.cjs", "probe")]);
    link(linked.path(), UI_TEST_DIRECTORY, elsewhere.path().join("ui"));
    assert_eq!(read(linked.path(), false, &[]), refused_directory());

    let inside = evaluator([(".milo-evaluation/other/a.json", text(&visit("balance-after")))]);
    link(inside.path(), UI_TEST_DIRECTORY, "other");
    assert_eq!(read(inside.path(), false, &[]), refused_directory());

    let evaluation = tempfile::tempdir().unwrap();
    link(evaluation.path(), ".milo-evaluation", elsewhere.path());
    assert_eq!(read(evaluation.path(), false, &[]), refused_directory());

    let file = evaluator([(UI_TEST_DIRECTORY, text(&visit("balance-after")))]);
    assert_eq!(read(file.path(), false, &[]), refused_directory());
}

#[test]
fn a_missing_directory_holds_no_ui_tests_and_an_unopened_workspace_is_refused() {
    for path in ["PLAN.json", ".milo-evaluation/probe.cjs"] {
        assert_eq!(read(evaluator([(path, "")]).path(), true, &[]), WrittenUiTests::default(), "{path}");
    }
    let root = tempfile::tempdir().unwrap();
    assert_eq!(read(&root.path().join("missing"), true, &[]), refused_directory());
}

/// A file past a limit is refused and a later file that fits is still read.
#[test]
fn the_ui_test_files_are_limited_alone_and_together() {
    let six = ["s0", "s1", "s2", "s3", "s4", "s5"];
    let root = evaluator(six.map(|scenario| (ui_path(&format!("{scenario}.json")), text(&visit(scenario)))));
    let written = read_of(root.path(), &six);
    assert_eq!(scenarios_of(&written), six[..5]);
    assert_eq!(written.refused, [refusal("s5.json", None, Reason::OverLimit)]);

    let sizes = [("s0", 50_000), ("s1", 50_001), ("s2", 40_000), ("s3", 20_000), ("s4", 10_000)];
    let root = evaluator(sizes.map(|(scenario, size)| {
        (ui_path(&format!("{scenario}.json")), format!("{:size$}", text(&visit(scenario))))
    }));
    let written = read_of(root.path(), &six);
    assert_eq!(scenarios_of(&written), ["s0", "s2", "s4"]);
    let over = |name| refusal(name, None, Reason::OverLimit);
    assert_eq!(written.refused, [over("s1.json"), over("s3.json")]);
}

/// At most twenty are kept, each path at most 100 UTF-16 code units and free of control characters, whatever names the
/// writer chose.
#[test]
fn the_refusals_stay_within_the_contract() {
    let mut names: Vec<String> = (0..25).map(|index| format!("bad-{index:02}.txt")).collect();
    names.push(format!("\u{1}ctl\u{7f}{}", "😀".repeat(61)));
    let root = evaluator(names.iter().map(|name| (ui_path(name), "x")));
    let written = read(root.path(), true, &[]);
    assert_eq!((written.tests.len(), written.refused.len()), (0, 20));
    let first = &written.refused[0].file;
    assert!(first.starts_with(&ui_path("\u{fffd}ctl\u{fffd}😀")), "{first}");
    assert!((99..=100).contains(&first.encode_utf16().count()), "{first}");
    assert_eq!(written.refused[19], refusal("bad-18.txt", None, Reason::UnsafePath));
}

/// The declared probes read the same with and without UI test files, and a probe's file under the UI test directory
/// stays a probe file after the UI tests are removed.
#[test]
fn ui_test_files_leave_the_probes_as_they_are() {
    let fixture = ui_path("fixture.json");
    let probe_files = [".milo-evaluation/balance.cjs", &fixture];
    let probes = [(probe_files[0].to_owned(), "balance".to_owned()), (fixture.clone(), r#"{"amount": 25}"#.into())];
    let declared = [declare("balance-after", &probe_files)];
    let read_declared = |root: &Path| read_probes(root, &declared, &strings(&["balance-after"])).unwrap();
    let without = read_declared(evaluator(probes.clone()).path());

    let ui_tests =
        [(ui_path("balance.json"), text(&visit("balance-after"))), (ui_path("broken.json"), "{".to_owned())];
    let root = evaluator(probes.into_iter().chain(ui_tests));
    assert_eq!(read_declared(root.path()), without);
    let written = read(root.path(), false, &probe_files);
    assert_eq!(scenarios_of(&written), ["balance-after"]);
    let refused =
        [refusal("broken.json", None, Reason::Malformed), refusal("fixture.json", None, Reason::ProbeFile)];
    assert_eq!(written.refused, refused);

    remove_ui_tests(root.path(), &strings(&probe_files)).unwrap();
    assert_eq!(read_declared(root.path()), without);
}

/// Everything under the root by its path: a file's content, a link's target after `-> `, nothing for a directory.
fn everything(root: &Path) -> BTreeMap<String, String> {
    fn visit(root: &Path, directory: &Path, found: &mut BTreeMap<String, String>) {
        for entry in fs::read_dir(directory).unwrap() {
            let path = entry.unwrap().path();
            let name = path.strip_prefix(root).unwrap().to_str().unwrap().to_owned();
            if path.is_symlink() {
                found.insert(name, format!("-> {}", path.read_link().unwrap().display()));
            } else if path.is_dir() {
                found.insert(name + "/", String::new());
                visit(root, &path, found);
            } else {
                found.insert(name, fs::read_to_string(&path).unwrap());
            }
        }
    }
    let mut found = BTreeMap::new();
    visit(root, root, &mut found);
    found
}

#[track_caller]
fn assert_holds(root: &Path, files: &[(&str, &str)]) {
    let files = files.iter().map(|(path, content)| ((*path).to_owned(), (*content).to_owned())).collect();
    assert_eq!(everything(root), files);
}

const BALANCE_ONLY: [(&str, &str); 2] = [(".milo-evaluation/", ""), (".milo-evaluation/balance.cjs", "balance")];

#[test]
fn removal_keeps_the_probe_files_and_everything_outside_the_directory() {
    let outside = evaluator([("outside.json", "outside")]);
    let root = evaluator([
        ("PLAN.json", "{}"),
        (".milo-evaluation/balance.cjs", "balance"),
        (".milo-evaluation/ui/a.json", "a"),
        (".milo-evaluation/ui/Upper.txt", "upper"),
        (".milo-evaluation/ui/fixture.json", "fixture"),
        (".milo-evaluation/ui/lib/shared.cjs", "shared"),
    ]);
    link(root.path(), ".milo-evaluation/ui/link.json", outside.path().join("outside.json"));
    let keep = strings(&[".milo-evaluation/balance.cjs", ".milo-evaluation/ui/fixture.json"]);
    remove_ui_tests(root.path(), &keep).unwrap();
    assert_holds(
        root.path(),
        &[
            ("PLAN.json", "{}"),
            (".milo-evaluation/", ""),
            (".milo-evaluation/balance.cjs", "balance"),
            (".milo-evaluation/ui/", ""),
            (".milo-evaluation/ui/fixture.json", "fixture"),
            (".milo-evaluation/ui/lib/", ""),
            (".milo-evaluation/ui/lib/shared.cjs", "shared"),
        ],
    );
    assert_holds(outside.path(), &[("outside.json", "outside")]);
}

#[test]
fn removal_takes_an_emptied_directory_and_only_the_link_of_a_linked_one() {
    let emptied = evaluator([
        (".milo-evaluation/balance.cjs", "balance"),
        (".milo-evaluation/ui/a.json", "a"),
        (".milo-evaluation/ui/b.json", "b"),
    ]);
    remove_ui_tests(emptied.path(), &[]).unwrap();
    assert_holds(emptied.path(), &BALANCE_ONLY);

    let elsewhere = evaluator([("ui/a.json", "a")]);
    let linked = evaluator([(".milo-evaluation/balance.cjs", "balance")]);
    let target = elsewhere.path().join("ui");
    link(linked.path(), UI_TEST_DIRECTORY, &target);
    let keep = strings(&[".milo-evaluation/ui/a.json"]);
    remove_ui_tests(linked.path(), &keep).unwrap();
    assert!(linked.path().join(UI_TEST_DIRECTORY).is_symlink(), "a link that holds a kept file stays");
    remove_ui_tests(linked.path(), &[]).unwrap();
    assert_holds(linked.path(), &BALANCE_ONLY);
    assert_holds(elsewhere.path(), &[("ui/", ""), ("ui/a.json", "a")]);
}

#[test]
fn removal_reaches_nothing_when_there_is_no_ui_test_directory() {
    let none = evaluator([("PLAN.json", "{}")]);
    remove_ui_tests(none.path(), &[]).unwrap();
    assert_holds(none.path(), &[("PLAN.json", "{}")]);

    // What a linked evaluation directory names is not the workspace's.
    let elsewhere = evaluator([("ui/a.json", "a")]);
    let linked = tempfile::tempdir().unwrap();
    link(linked.path(), ".milo-evaluation", elsewhere.path());
    remove_ui_tests(linked.path(), &[]).unwrap();
    assert!(linked.path().join(".milo-evaluation").is_symlink());
    assert_holds(elsewhere.path(), &[("ui/", ""), ("ui/a.json", "a")]);

    let file = evaluator([(UI_TEST_DIRECTORY, "a file")]);
    remove_ui_tests(file.path(), &[]).unwrap();
    assert_holds(file.path(), &[(".milo-evaluation/", ""), (UI_TEST_DIRECTORY, "a file")]);

    assert!(remove_ui_tests(&none.path().join("missing"), &[]).is_err());
}

/// Whatever a writer puts in a UI test file, it is taken or refused, and what is taken is a contract UI test.
#[test]
fn reading_any_ui_test_file_takes_or_refuses_it() {
    let seeds: [&[u8]; 4] = [
        br#"{"scenarioId":"balance-after","steps":[{"action":"goto","route":"/accounts"}]}"#,
        br#"{"scenarioId":"balance-after","account":"member","steps":[{"action":"screenshot","label":"x"}]}"#,
        b"{\"scenarioId\":\"balance-after\xff\",\"steps\":[]}",
        b"[",
    ];
    let mut random = fastrand::Rng::with_seed(7);
    let root = evaluator([(ui_path("a.json"), "")]);
    for round in 0..2_000 {
        let mut content = seeds[round % seeds.len()].to_vec();
        for _ in 0..random.usize(0..4).min(round / seeds.len()) {
            mutate(&mut content, &mut random);
        }
        fs::write(root.path().join(ui_path("a.json")), &content).unwrap();
        let written = read(root.path(), true, &[]);
        assert_eq!(written.tests.len() + written.refused.len(), 1, "{}", content.escape_ascii());
        for test in &written.tests {
            cruntime::check("uiTest", &to_value(test).unwrap()).unwrap();
        }
    }
}

/// Changes, removes, repeats or inserts something at a random place.
fn mutate(content: &mut Vec<u8>, random: &mut fastrand::Rng) {
    let at = random.usize(0..=content.len());
    let end = random.usize(at..=content.len());
    match random.u8(0..4) {
        0 => content.insert(at, random.u8(..)),
        1 => drop(content.drain(at..end)),
        2 => content.extend_from_within(at..end),
        _ => {
            let tokens: [&[u8]; 6] = [b"null", b"{}", b"[]", b"1e999", b"\"\\ud800\"", b"\"key\":"];
            content.splice(at..end, tokens[random.usize(0..tokens.len())].iter().copied());
        }
    }
}
