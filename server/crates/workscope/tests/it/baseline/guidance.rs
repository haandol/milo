use cstore::{BaselineChangeArtifact, DevelopmentCheck};
use workscope::baseline::{reviewed_document, undocumented_checks};

use super::{GuidanceAnswer, RECORDING};

fn check() -> DevelopmentCheck {
    let command = ["/opt/tools/vitest", "run", "tests/a b.test.ts"].map(String::from).into();
    DevelopmentCheck { name: "unit".into(), command, ..Default::default() }
}

#[test]
fn a_check_is_documented_by_its_registered_or_file_name() {
    for guide in [
        "Run `/opt/tools/vitest run tests/a b.test.ts` before review.",
        "Run `/opt/tools/vitest run 'tests/a b.test.ts'` before review.",
        "Run `vitest run tests/a b.test.ts` before review.",
        "Run `vitest run 'tests/a b.test.ts'` before review.",
    ] {
        assert_eq!(undocumented_checks(&[check()], &[Some(guide)]), [], "{guide}");
    }
    // The arguments must still match, and a missing guide documents nothing.
    for guide in
        [Some("Run `vitest run` before review."), Some("Run `/usr/bin/vitest-run tests/a b.test.ts`."), None]
    {
        assert_eq!(undocumented_checks(&[check()], &[guide]), [check()], "{guide:?}");
    }
    let running = cruntime::Check { name: "unit".into(), command: check().command, ..Default::default() };
    assert_eq!(undocumented_checks(std::slice::from_ref(&running), &[None]), [running]);
}

#[test]
fn a_quoted_argument_reads_as_a_shell_writes_it_and_any_guide_documents_an_empty_command() {
    let undocumented = |name: &str| -> Vec<DevelopmentCheck> { RECORDING.answer("undocumentedChecks", name) };
    let quoted = undocumented("checks/quoted shell");
    assert!(!quoted.iter().any(|check| check.name == "quote" || check.name == "empty"), "{quoted:?}");
    assert_eq!(undocumented("checks/no document").len(), 5);
}

#[test]
fn the_guides_after_a_candidates_changes_document_every_check() {
    let guidance = |name: &str| -> GuidanceAnswer { RECORDING.answer("guidance", name) };
    assert_eq!(guidance("guidance/fixture").undocumented, []);

    let omitted = guidance("guidance/omitted check").undocumented;
    let command = vec!["node".into(), "--test".into()];
    assert_eq!(omitted, [DevelopmentCheck { name: "test".into(), command, ..Default::default() }]);

    // A check may be proposed in the development guide, and each change is marked by what it is for.
    let proposed = guidance("guidance/development guide");
    assert_eq!(proposed.undocumented, []);
    assert_eq!(proposed.artifacts, [BaselineChangeArtifact::InitInstructions, BaselineChangeArtifact::Preparation]);
}

#[test]
fn the_reviewed_documents_are_the_harness_decision_and_factory_definition_files() {
    for path in [
        "AGENTS.md",
        "DESIGN.md",
        "docs/development.md",
        ".codex/config.toml",
        "docs/adr/.mapping.json",
        "docs/adr/orders/0001-order.md",
        "docs/adr/orders/decision-log.md",
        "MILO.md",
        ".milo/factory/MILO.md",
        "sub/AGENTS.md",
        "AGENTS.override.md",
        "services/api/AGENTS.override.md",
        ".codex/prompts/review.md",
        ".agents/skills/release/SKILL.md",
    ] {
        assert!(reviewed_document(path), "{path}");
    }
    for path in [
        "src/order.ts",
        "docs/guide.md",
        "README.md",
        "docs/adr",
        "sub/MILO.md",
        "package.json",
        ".milo",
        ".codex",
        "docs/AGENTS.md.bak",
        "MY_AGENTS.md",
    ] {
        assert!(!reviewed_document(path), "{path}");
    }
}
