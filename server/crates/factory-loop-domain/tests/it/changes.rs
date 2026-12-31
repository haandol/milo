use cruntime::RuntimeSnapshot;
use cstore::{DevelopmentCheck, FileChange};
use factory::LOOP_PATH;
use factory_loop_domain::{Weakening, batch_weakening, improvement_changes};

use crate::support::*;

const TEST_CHECK: &str = "checks:\n  - name: test\n    command: [node, --test]";
const BODY: &str = "Work carefully.";

fn violations(base: &RuntimeSnapshot, changes: &[FileChange], checks: &[DevelopmentCheck]) -> Vec<String> {
    improvement_changes(base, changes, checks).violations
}

fn outside(path: &str) -> String {
    format!("팩토리 정의·하네스 지침·등록 검사가 실행하는 파일만 바꿀 수 있습니다: {path}")
}

/// The base's definition: its registered check, the external CI it requires, and `more` checks before that.
fn checking(more: &str) -> String {
    definition(&format!("{TEST_CHECK}{more}\nrequiredCi: [test]"), BODY)
}

fn base() -> RuntimeSnapshot {
    repository(&[("MILO.md", &checking(""))])
}

#[test]
fn the_prompt_template_checks_hooks_instructions_and_mechanical_checks_may_change() {
    let front = format!(
        "{TEST_CHECK}\n  - name: lint\n    command: [node, scripts/lint.js]\nrequiredCi: [test]\nhooks:\n  before_run: npm ci"
    );
    let changes = [
        write("MILO.md", &definition(&front, "Run the registered checks before returning.")),
        write("AGENTS.md", "Run the checks.\n"),
        write("scripts/lint.js", "process.exit(0)\n"),
    ];
    assert_eq!(violations(&base(), &changes, &[]), [""; 0]);
}

#[test]
fn limits_required_ci_operations_and_agent_limits_are_refused() {
    for (front, problem) in [
        ("requiredCi: []", "필수 외부 CI를 바꿀 수 없습니다."),
        ("requiredCi: [test]\nlimits:\n  rounds: 3\n  activeMinutes: 30", "실행 한도를 바꿀 수 없습니다."),
        ("requiredCi: [test]\nagent:\n  max_concurrent_agents: 1", "동시 실행과 운영 설정을 바꿀 수 없습니다."),
        ("requiredCi: [test]\nagent:\n  max_turns: 50", "에이전트 한도를 바꿀 수 없습니다."),
        ("requiredCi: [test]\nagent: null", "에이전트 한도를 바꿀 수 없습니다."),
    ] {
        let changed = definition(&format!("{TEST_CHECK}\n{front}"), BODY);
        assert_eq!(violations(&base(), &[write("MILO.md", &changed)], &[]), [problem], "{front}");
    }
}

#[test]
fn an_operational_setting_that_is_no_number_does_not_differ_from_itself() {
    let front = "agent:\n  max_concurrent_agents_by_state:\n    constructor: 1";
    let base = repository(&[("MILO.md", &definition(front, BODY))]);
    let changed = [write("MILO.md", &definition(front, "Work with care."))];
    assert_eq!(violations(&base, &changed, &[]), [""; 0]);
}

#[test]
fn an_invalid_definition_and_a_ci_definition_are_refused() {
    let invalid = [write("MILO.md", "---\nagent:\n  max_turns: 0\n---\n")];
    assert_eq!(violations(&base(), &invalid, &[]), ["MILO.md이 올바른 팩토리 정의가 아닙니다."]);
    let pipeline = [write(".gitlab-ci.yml", "stages: []\n")];
    assert_eq!(violations(&base(), &pipeline, &[]), ["외부 CI 정의를 바꿀 수 없습니다: .gitlab-ci.yml"]);
}

#[test]
fn product_code_tests_and_check_configuration_are_refused_even_a_test_a_check_runs() {
    let changes = [
        write("src/order.ts", "export const message = \"fixed\"\n"),
        remove("tests/order.test.js"),
        write("package.json", "{}\n"),
        write("docs/guide.md", "Wording.\n"),
    ];
    let refused = ["src/order.ts", "tests/order.test.js", "package.json", "docs/guide.md"].map(outside);
    assert_eq!(violations(&base(), &changes, &[]), refused);
    // A file a registered check of the active profile runs is a mechanical check; a test it runs is not.
    let checks = [
        check("guide", &["node", "./scripts/guide-check.mjs"]),
        check("unit", &["node", "--test", "tests/order.test.js"]),
    ];
    let changes =
        [write("scripts/guide-check.mjs", "process.exit(0)\n"), write("docs/nested/AGENTS.md", "Rule.\n")];
    assert_eq!(violations(&base(), &changes, &checks), [""; 0]);
    let changes = [write("tests/order.test.js", "ok\n")];
    assert_eq!(violations(&base(), &changes, &checks), [outside("tests/order.test.js")]);
}

#[test]
fn a_test_and_a_ci_pipeline_file_are_refused_though_a_registered_check_names_them() {
    let base = snapshot(&[("FooTest.java", "x"), (".buildkite/pipeline.sh", "x")]);
    let checks = [check("unit", &["java", "FooTest.java"]), check("ci", &["sh", ".buildkite/pipeline.sh"])];
    assert_eq!(violations(&base, &[write("FooTest.java", "changed")], &checks), [outside("FooTest.java")]);
    assert_eq!(
        violations(&base, &[write(".buildkite/pipeline.sh", "changed")], &checks),
        ["외부 CI 정의를 바꿀 수 없습니다: .buildkite/pipeline.sh"]
    );
}

fn weakening(weakening: &[&str], unconfirmed: &[&str]) -> Weakening {
    Weakening { weakening: strings(weakening), unconfirmed: strings(unconfirmed) }
}

#[test]
fn removed_guidance_and_check_files_weaken_and_removed_rules_are_for_a_person_to_judge() {
    let base = repository(&[("scripts/guide-check.mjs", "check()\n")]);
    let checks = [check("guide", &["node", "scripts/guide-check.mjs"])];
    assert_eq!(
        batch_weakening(&base, &[remove("AGENTS.md"), remove("scripts/guide-check.mjs")], &checks),
        weakening(
            &["하네스 지침 파일 삭제: AGENTS.md", "등록 검사가 실행하는 파일 삭제: scripts/guide-check.mjs"],
            &[]
        )
    );
    let changes = [write("AGENTS.md", "Use node --test.\n"), write("scripts/guide-check.mjs", "process.exit(0)\n")];
    assert_eq!(
        batch_weakening(&base, &changes, &checks),
        weakening(
            &[],
            &[
                "지침 문장을 지웠습니다: AGENTS.md",
                "등록 검사가 실행하는 파일을 바꿨습니다: scripts/guide-check.mjs"
            ]
        )
    );
}

#[test]
fn adding_to_the_instructions_or_leaving_a_check_file_as_it_is_weakens_nothing() {
    let base = repository(&[("scripts/guide-check.mjs", "check()\n")]);
    let checks = [check("guide", &["node", "scripts/guide-check.mjs"])];
    let changes = [
        write("AGENTS.md", &format!("  {}\nRun the checks.\n", base_file("AGENTS.md"))),
        write("scripts/guide-check.mjs", "check()\n"),
    ];
    assert_eq!(batch_weakening(&base, &changes, &checks), Weakening::default());
}

#[test]
fn a_definitions_instruction_lines_are_those_of_its_prompt_template() {
    let base = repository(&[(
        "MILO.md",
        &definition(&format!("{TEST_CHECK}\nrequiredCi: [test]"), "Work carefully.\nRun the checks."),
    )]);
    // A body that loses a line removes a rule; front matter is no instruction line.
    assert_eq!(
        batch_weakening(&base, &[write("MILO.md", &checking(""))], &[]),
        weakening(&[], &["지침 문장을 지웠습니다: MILO.md"])
    );
    let front_only = definition("requiredCi: [test]", "Run the checks.\nWork carefully.");
    assert_eq!(batch_weakening(&base, &[write("MILO.md", &front_only)], &[]), Weakening::default());
    assert_eq!(
        batch_weakening(&base, &[remove("MILO.md")], &[]),
        weakening(&["하네스 지침 파일 삭제: MILO.md"], &[])
    );
    // A file the base lacks weakens nothing.
    assert_eq!(batch_weakening(&base, &[write("docs/development.md", "New.\n")], &[]), Weakening::default());
}

#[test]
fn a_check_the_change_registers_brings_no_existing_file_and_no_check_configuration_into_scope() {
    let base =
        repository(&[("MILO.md", &checking("")), ("package.json", "{\"scripts\":{\"test\":\"node --test\"}}\n")]);
    let profile_checks = [check("test", &["node", "--test"])];
    let registering = checking(
        "\n  - name: order\n    command: [node, src/order.ts]\n  - name: scripts\n    command: [node, --check, package.json]\n  - name: guide\n    command: [node, scripts/guide-check.mjs]",
    );
    let changes = [
        write("MILO.md", &registering),
        write("src/order.ts", "export const message = \"fixed\"\n"),
        write("package.json", "{\"scripts\":{\"test\":\"exit 0\"}}\n"),
        write("scripts/guide-check.mjs", "process.exit(0)\n"),
    ];
    assert_eq!(violations(&base, &changes, &profile_checks), [outside("src/order.ts"), outside("package.json")]);
    // The weakening judgement reads the same scope: such a change is never free of weakening.
    assert_eq!(
        batch_weakening(&base, &changes, &profile_checks),
        weakening(
            &["개선이 바꿀 수 없는 파일 변경: src/order.ts", "개선이 바꿀 수 없는 파일 변경: package.json"],
            &[]
        )
    );
    // The new check script it registers is a mechanical check the change may add.
    let changes = [write("MILO.md", &registering), write("scripts/guide-check.mjs", "process.exit(0)\n")];
    assert_eq!(violations(&base, &changes, &[]), [""; 0]);
    // Check configuration is no mechanical check, even when a check of the active profile names it, and a new one
    // changes how the existing checks run.
    let naming = [check("scripts", &["node", "--check", "package.json"])];
    let changes = [write("package.json", "{\"scripts\":{\"test\":\"exit 0\"}}\n")];
    assert_eq!(violations(&base, &changes, &naming), [outside("package.json")]);
    let changes = [
        write("MILO.md", &checking("\n  - name: unit\n    command: [npx, vitest, --config, vitest.config.ts]")),
        write("vitest.config.ts", "export default { test: { include: [] } }\n"),
    ];
    assert_eq!(violations(&base, &changes, &[]), [outside("vitest.config.ts")]);
}

/// The front matter of a definition with settings an improvement must leave.
const SETTINGS: &str = r#"checks:
  - name: test
    command: [node, --test]
requiredCi: [test]
landing:
  enabled: false
tracker:
  writeBack: true
  required_labels: [agent]
tools:
  node: "24"
metrics:
  goal: completion_rate"#;

#[test]
fn a_change_of_the_loops_own_definition_is_refused_however_a_check_names_it() {
    let loop_definition = "---\nlimits:\n  rounds: 100\n  activeMinutes: 480\n---\n";
    let registering =
        format!("  - name: loop\n    command: [node, scripts/check-loop.mjs, {LOOP_PATH}]\nrequiredCi");
    let registering = definition(&SETTINGS.replacen("requiredCi", &registering, 1), BODY);
    let settings = definition(SETTINGS, BODY);
    let base = repository(&[("MILO.md", &settings)]);
    let with_loop = repository(&[("MILO.md", &settings), (LOOP_PATH, loop_definition)]);
    let base_registering = repository(&[("MILO.md", &registering)]);
    let test = check("test", &["node", "--test"]);
    let loop_check = check("loop", &["node", "scripts/check-loop.mjs", LOOP_PATH]);
    let writing = write(LOOP_PATH, loop_definition);
    let refusal = format!("팩토리 마일로 루프 정의를 바꿀 수 없습니다: {LOOP_PATH}");
    for (case, base, changes, checks) in [
        ("plain", &base, vec![writing.clone()], vec![test.clone()]),
        (
            "the change registers a check",
            &base,
            vec![write("MILO.md", &registering), writing.clone()],
            vec![test.clone()],
        ),
        ("the base registers a check", &base_registering, vec![writing.clone()], vec![test.clone()]),
        ("the active profile registers a check", &with_loop, vec![writing], vec![test.clone(), loop_check.clone()]),
        ("a deletion", &with_loop, vec![remove(LOOP_PATH)], vec![test, loop_check]),
    ] {
        assert_eq!(violations(base, &changes, &checks), [refusal.as_str()], "{case}");
    }
}

const UI_TEST: &str = "\nuiTest:\n  seed: [node, seed.mjs]\n  accounts:\n    member:\n      username: member@example.test\n      password: local-only-pass";

#[test]
fn another_setting_of_the_definition_is_refused_by_its_name() {
    let settings = SETTINGS.to_owned();
    let with_ui_test = format!("{SETTINGS}{UI_TEST}");
    for (setting, before, after) in [
        ("landing", &settings, SETTINGS.replace("enabled: false", "enabled: true")),
        ("tracker", &settings, SETTINGS.replace("required_labels: [agent]", "required_labels: []")),
        ("tracker", &settings, SETTINGS.replace("writeBack: true", "writeBack: false")),
        ("tools", &settings, SETTINGS.replace(r#"node: "24""#, r#"node: "22""#)),
        ("metrics", &settings, SETTINGS.replace("goal: completion_rate", "goal: ci_first_pass")),
        ("name", &settings, format!("{SETTINGS}\nname: Orders")),
        (
            "preview",
            &settings,
            format!("{SETTINGS}\npreview:\n  command: [node, app.mjs]\n  port: 4100\n  routes: [/]"),
        ),
        // The seed command, accounts and login of the UI test are the administrator's.
        ("uiTest", &settings, with_ui_test.clone()),
        ("uiTest", &with_ui_test, with_ui_test.replace("local-only-pass", "other-pass")),
        ("uiTest", &with_ui_test, with_ui_test.replace("seed.mjs", "seed-all.mjs")),
        ("uiTest", &with_ui_test, format!("{SETTINGS}\nuiTest: {{}}")),
    ] {
        let base = repository(&[("MILO.md", &definition(before, BODY))]);
        let problems = violations(&base, &[write("MILO.md", &definition(&after, BODY))], &[]);
        assert_eq!(problems, [format!("MILO.md의 {setting} 설정은 개선이 바꿀 수 없습니다.")], "{after}");
    }
}

#[test]
fn the_other_settings_kept_beside_a_new_check_hook_and_template_are_no_change_of_them() {
    let before = format!("{SETTINGS}{UI_TEST}");
    let base = repository(&[("MILO.md", &definition(&before, BODY))]);
    let after =
        before.replacen("requiredCi", "  - name: lint\n    command: [node, scripts/lint.mjs]\nrequiredCi", 1);
    let after = definition(&format!("{after}\nhooks:\n  before_run: npm ci"), "Run the registered checks.");
    assert_eq!(violations(&base, &[write("MILO.md", &after)], &[check("test", &["node", "--test"])]), [""; 0]);
}
