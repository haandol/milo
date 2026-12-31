use cruntime::Check;
use cstore::{CheckKind, DevelopmentCheck, FactoryCheckVerificationReason, FactoryGoal, Nullable};
use profile_domain::parse_definition;
use yaml_edit::verified_definition;

use crate::excluded;
use crate::recorded::CASES;

fn check(name: &str, command: &[&str]) -> DevelopmentCheck {
    DevelopmentCheck {
        command: command.iter().map(|part| part.to_string()).collect(),
        name: name.into(),
        ..DevelopmentCheck::default()
    }
}

fn checks_of(definition: &str) -> Nullable<Vec<Check>> {
    parse_definition(definition, FactoryGoal::Product).expect("a valid definition").definition.checks
}

#[test]
fn a_proposal_registers_only_the_checks_that_passed() {
    for case in &CASES[..3] {
        let proposed = case.propose().expect("a proposal");
        let parsed = parse_definition(&proposed, FactoryGoal::Product).expect("a valid definition");
        let registered: Vec<Check> = case.passed.iter().map(domain::registered_check).collect();
        let expected = if registered.is_empty() { Nullable::Null } else { Nullable::Value(registered) };
        assert_eq!(parsed.definition.checks, expected, "{}", case.name);
        assert_eq!(parsed.body, "Work on {{ issue.title }} within the approved contracts.", "{}", case.name);
    }
}

#[test]
fn nothing_is_proposed_from_an_invalid_draft() {
    for draft in ["---\nlimits:\n  rounds: many\n---\n", "---\nchecks: [\n---\n", "---\nunclosed: 1\n"] {
        assert_eq!(verified_definition(draft, &[check("test", &["node"])], &[]), None, "{draft:?}");
    }
}

#[test]
fn the_comment_holds_each_excluded_name_on_one_line_of_bounded_length() {
    for (name, written) in [
        (" tab\there\u{7}bell \n x ", "tab here bell   x".to_owned()),
        ("a\u{2028}- injected\u{2029}b", "a - injected b".to_owned()),
        (&"😀".repeat(150), "😀".repeat(100)),
        // The half of a character that is left at the bound is replaced.
        (&("a".repeat(199) + "😀"), "a".repeat(199) + "\u{FFFD}"),
    ] {
        let proposed = verified_definition("Work.\n", &[], &[excluded(name, None)]).expect("a proposal");
        let label = factory::check_exclusion_label(FactoryCheckVerificationReason::Failed);
        assert!(proposed.contains(&format!("\n# - {written}: {label}\nchecks:")), "{proposed}");
    }
}

#[test]
fn each_passed_check_keeps_the_kind_it_declared() {
    let draft = "---\nchecks:\n  - name: unit\n    command: [npm, test]\n    kind: test\n  - name: db\n    \
                 command: [npm, run, db]\n  - name: lint\n    command: [npm, run, lint]\n    kind: lint\n---\nWork.\n";
    let unit = DevelopmentCheck { kind: Some(CheckKind::Test), ..check("unit", &["npm", "test"]) };
    let lint = DevelopmentCheck { kind: Some(CheckKind::Lint), ..check("lint", &["npm", "run", "lint"]) };
    let network = excluded("db", Some(FactoryCheckVerificationReason::Network));
    let proposed = verified_definition(draft, &[unit, lint], &[network]).expect("a proposal");
    let Nullable::Value(checks) = checks_of(&proposed) else { panic!("no checks in\n{proposed}") };
    let kinds: Vec<_> = checks.iter().map(|check| check.kind).collect();
    assert_eq!(kinds, [Some(cruntime::CheckKind::Test), Some(cruntime::CheckKind::Lint)], "{proposed}");

    let undeclared = verified_definition(draft, &[check("db", &["npm", "run", "db"])], &[]).expect("a proposal");
    assert!(!undeclared.contains("kind:"), "{undeclared}");
}

#[test]
fn each_passed_check_keeps_the_time_limit_it_declared() {
    let draft = "---\nchecks:\n  - name: e2e\n    command: [npm, run, e2e]\n    timeoutMs: 300000\n  - name: unit\n    \
                 command: [npm, test]\n---\nWork.\n";
    let e2e = DevelopmentCheck { timeout_ms: Some(300_000.0), ..check("e2e", &["npm", "run", "e2e"]) };
    let proposed = verified_definition(draft, &[e2e, check("unit", &["npm", "test"])], &[]).expect("a proposal");
    let Nullable::Value(checks) = checks_of(&proposed) else { panic!("no checks in\n{proposed}") };
    let limits: Vec<_> = checks.iter().map(|check| check.timeout_ms).collect();
    assert_eq!(limits, [Some(300_000), None], "{proposed}");
}

/// A draft with `depth` maps or lists in each other, the front matter included, in the notation of `open` and `close`.
fn nested(depth: usize, open: &str, close: &str) -> String {
    let inner = depth - 1;
    format!("---\nextra: {}1{}\n---\nWork.\n", open.repeat(inner), close.repeat(inner))
}

fn nested_in_lines(depth: usize) -> String {
    let lines: String = (1..depth).map(|level| format!("\n{}key:", " ".repeat(level))).collect();
    format!("---\nextra:{lines} 1\n---\nWork.\n")
}

#[test]
fn a_deeply_nested_draft_is_edited_or_refused_within_a_small_stack() {
    let is_proposed = |draft: String| {
        let edit = move || verified_definition(&draft, &[], &[]).is_some();
        let thread = std::thread::Builder::new().stack_size(2 << 20).spawn(edit).expect("a thread");
        thread.join().expect("no overflow")
    };
    for (open, close) in [("[", "]"), ("{key: ", "}"), ("[key: ", "]")] {
        assert!(is_proposed(nested(50, open, close)), "{open}");
        assert!(!is_proposed(nested(900, open, close)), "{open}");
    }
    assert!(is_proposed(nested_in_lines(98)));
    assert!(!is_proposed(nested_in_lines(900)));
}

#[test]
fn a_long_command_with_blank_lines_reads_back_unchanged() {
    for gap in ["\n \n", "\n  \n", " \n \n ", "\n\n \n", "\n \n \n", "\n \\\n", "\n \t\n", "\n more"] {
        let script = format!("console.log('a script of more than one line');{gap}console.log('the end');");
        let passed = check("test", &["node", "-e", &script]);
        let proposed = verified_definition("Work.\n", std::slice::from_ref(&passed), &[]);
        let proposed = proposed.unwrap_or_else(|| panic!("nothing is proposed for {script:?}"));
        assert_eq!(checks_of(&proposed), Nullable::Value(vec![domain::registered_check(&passed)]), "{proposed}");
    }
}
