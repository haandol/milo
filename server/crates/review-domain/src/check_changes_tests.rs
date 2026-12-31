//! What a change takes away from a repository's checks, and the assertion lines of its tests.

use std::collections::{BTreeSet, HashSet};
use std::sync::LazyLock;

use cstore::DiffFile;
use serde::Deserialize;

use crate::check_changes::*;
use crate::fixtures::{Parses, read};
use crate::test_changes::{TestCodeChange, assertions, diff_change};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Recorded {
    assertions: Vec<AssertionCase>,
    scripts: Vec<ScriptCase>,
    jobs: Vec<JobCase>,
    named: Vec<NameCase>,
    declared: Vec<DeclaredCase>,
    removed: Vec<RemovedCase>,
    gates: Vec<GateCase>,
    definition_removals: Vec<DefinitionCase>,
    #[serde(flatten)]
    parses: Parses,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AssertionCase {
    patch: String,
    added: usize,
    deleted: usize,
    deleted_lines: usize,
}

#[derive(Deserialize)]
struct ScriptCase {
    content: Option<String>,
    text: Option<String>,
    names: Option<Vec<String>>,
}

#[derive(Deserialize)]
struct JobCase {
    path: String,
    content: String,
    jobs: Option<BTreeSet<String>>,
}

#[derive(Deserialize)]
struct NameCase {
    value: String,
    name: String,
    names: bool,
}

#[derive(Deserialize)]
struct DeclaredCase {
    jobs: HashSet<String>,
    name: String,
    declares: bool,
}

#[derive(Deserialize)]
struct RemovedCase {
    file: DiffFile,
    before: Option<String>,
    after: Option<String>,
    required: Vec<String>,
    removed: Vec<String>,
}

#[derive(Deserialize)]
struct GateCase {
    text: String,
    gates: Option<Vec<String>>,
}

#[derive(Deserialize)]
struct DefinitionCase {
    before: Option<String>,
    after: Option<String>,
    kept: bool,
    removed: Vec<String>,
}

static RECORDED: LazyLock<Recorded> = LazyLock::new(|| read(include_str!("../testdata/check-changes.json")));

#[test]
fn assertion_lines_and_deleted_lines_are_counted_outside_the_file_headers() {
    for case in &RECORDED.assertions {
        let counted = (
            assertions(added_lines(&case.patch)),
            assertions(removed_lines(&case.patch)),
            removed_lines(&case.patch).count(),
        );
        assert_eq!(counted, (case.added, case.deleted, case.deleted_lines), "{}", case.patch);
    }
}

#[test]
fn a_test_diff_loses_assertions_only_when_it_deletes_more_than_it_adds() {
    let cases = [
        ("-expect(a).toBe(1)\n+expect(a).toBe(2)", TestCodeChange::Changed),
        ("-expect(a).toBe(1)\n+const a = 2", TestCodeChange::Assertions),
        ("-const a = 1", TestCodeChange::Changed),
        ("--- a/x.test.ts\n+++ b/x.test.ts\n+expect(a).toBe(2)", TestCodeChange::Added),
    ];
    for (patch, change) in cases {
        assert_eq!(diff_change(patch), change, "{patch}");
    }
}

#[test]
fn package_scripts_are_read_as_recorded() {
    for case in &RECORDED.scripts {
        let content = case.content.as_deref();
        assert_eq!(scripts_text(content), case.text, "{content:?}");
        assert_eq!(package_scripts(content), case.names, "{content:?}");
    }
}

#[test]
fn pipeline_jobs_are_read_as_recorded() {
    for case in &RECORDED.jobs {
        let jobs = RECORDED.parses.with_readers(|readers| pipeline_jobs(&case.path, &case.content, readers));
        assert_eq!(jobs.map(BTreeSet::from_iter), case.jobs, "{}: {}", case.path, case.content);
    }
}

#[test]
fn a_required_check_is_found_as_a_whole_word_and_by_its_bare_name() {
    for case in &RECORDED.named {
        assert_eq!(names(&case.value, &case.name), case.names, "{:?} in {:?}", case.name, case.value);
    }
    for case in &RECORDED.declared {
        assert_eq!(declares(&case.jobs, &case.name), case.declares, "{:?} in {:?}", case.name, case.jobs);
    }
}

#[test]
fn a_name_is_found_wherever_no_word_character_touches_it() {
    let cases = [
        ("test-test test", "test", true),
        ("a.b", "a.b", true),
        ("aXb", "a.b", false),
        ("검사test검사", "test", true),
        ("latest test-free", "test", false),
        ("a b", "", false),
        ("a  b", "", true),
        ("", "", true),
    ];
    for (text, name, found) in cases {
        assert_eq!(names(text, name), found, "{name:?} in {text:?}");
    }
}

#[test]
fn a_change_removes_required_ci_as_recorded() {
    for case in &RECORDED.removed {
        let (before, after) = (case.before.as_deref(), case.after.as_deref());
        let removed = RECORDED
            .parses
            .with_readers(|readers| removed_required_ci(&case.file, before, after, &case.required, readers));
        assert_eq!(removed, case.removed, "{}: {before:?} to {after:?}", case.file.path);
    }
}

#[test]
fn a_change_removes_the_gates_of_a_factory_definition_as_recorded() {
    for case in &RECORDED.gates {
        let gates = RECORDED.parses.with_readers(|readers| definition_gates(&case.text, readers));
        assert_eq!(gates, case.gates, "{}", case.text);
    }
    for case in &RECORDED.definition_removals {
        let (before, after) = (case.before.as_deref(), case.after.as_deref());
        let removed =
            RECORDED.parses.with_readers(|readers| removed_definition_gates(before, after, case.kept, readers));
        assert_eq!(removed, case.removed, "{before:?} to {after:?}, kept: {}", case.kept);
    }
}
