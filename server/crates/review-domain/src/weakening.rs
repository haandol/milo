//! How a change weakens the tests and checks that would catch its mistakes.

use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::LazyLock;

use cstore::{DevelopmentCheck, DiffFile, EChangeEncoding, Evidence, FileChange, TierFactsWeakening};
use domain::{FACTORY_PATH, is_check_configuration_path, is_test_path};
use js::Regexp;
use workscope::scope::valid_evidence;

use crate::check_changes::{Readers, package_scripts, removed_definition_gates, removed_required_ci, scripts_text};
use crate::review_facts::FactInput;
use crate::source::{Source, decoded, previous_path};
use crate::test_changes::{TestCodeChange, diff_change, keeps_tests, test_code_change};
use crate::test_regions::may_hold_tests;

/// The signals that a change weakens its own tests and checks, by file.
///
/// Test code inside a file no test path names counts as a test: Rust and Zig unit tests, doctests, in-source and marked
/// test functions, inline snapshots.
pub(crate) fn weakening(
    input: &FactInput<'_>,
    base: &Source<'_>,
    head: &Source<'_>,
    readers: Readers<'_>,
) -> TierFactsWeakening {
    let repaired: HashSet<&str> = input.repaired.iter().map(|change| change.path.as_str()).collect();
    let mut taken_back = taken_back(input, head);
    let (mut deleted_tests, mut removed_assertions, mut changed_assertions) = (Vec::new(), Vec::new(), Vec::new());
    let (mut removed_checks, mut repaired_checks) = (Vec::new(), Vec::new());
    for file in &input.remote.files {
        // A test moved out of the test paths no longer runs as one: it counts as deleted.
        let moved_out = previous_path(file).filter(|path| is_test_path(path) && !is_test_path(&file.path));
        let in_source =
            if is_test_path(&file.path) || moved_out.is_some() { None } else { test_code_change(file, base, head) };
        let is_repaired = repaired.contains(file.path.as_str()) && repairs_checks(file, in_source, base, head);
        if taken_back.remove(file.path.as_str()) || is_repaired {
            repaired_checks.push(file.path.clone());
        }
        let change = if is_test_path(&file.path) { test_file_change(file, base, head) } else { in_source };
        if let Some(moved) = moved_out {
            deleted_tests.push(moved.to_owned());
        }
        match change {
            Some(TestCodeChange::Deleted) => deleted_tests.push(file.path.clone()),
            Some(TestCodeChange::Assertions) => removed_assertions.push(file.path.clone()),
            Some(TestCodeChange::Changed) => changed_assertions.push(file.path.clone()),
            Some(TestCodeChange::Added) | None => {}
        }
        removed_checks.extend(checks_removed(file, input, base, head, readers));
    }
    repaired_checks.extend(taken_back.into_iter().map(str::to_owned));
    TierFactsWeakening {
        deleted_tests,
        removed_assertions,
        changed_assertions: Some(changed_assertions),
        removed_checks,
        repaired_checks: Some(repaired_checks),
        evidence_matched: Some(is_held(input.weakening_evidence, base, head)),
    }
}

/// How a file a test path names changes, by its diff. Any deleted or rewritten line is presumed weakening until reviewed,
/// whatever its assertion syntax: Milo cannot tell an assertion of every framework from other code.
fn test_file_change(file: &DiffFile, base: &Source<'_>, head: &Source<'_>) -> Option<TestCodeChange> {
    let held = base.has(&file.path);
    if held && !head.has(&file.path) {
        return Some(TestCodeChange::Deleted);
    }
    let patch = file.patch.as_deref().unwrap_or_default();
    if patch.is_empty() {
        return held.then_some(TestCodeChange::Changed);
    }
    Some(diff_change(patch))
}

fn is_package_manifest(path: &str) -> bool {
    static PACKAGE_MANIFEST: LazyLock<Regexp> = LazyLock::new(|| Regexp::new(r"(^|\/)package\.json$", ""));
    PACKAGE_MANIFEST.test(path)
}

/// Whether a file a CI repair round changed is a CI definition, a check script or a test, which no review clears; a
/// package manifest counts when its scripts changed or cannot be read.
fn repairs_checks(
    file: &DiffFile,
    in_source: Option<TestCodeChange>,
    base: &Source<'_>,
    head: &Source<'_>,
) -> bool {
    if is_test_path(&file.path) || in_source.is_some() {
        return true;
    }
    if !is_package_manifest(&file.path) {
        return is_check_configuration_path(&file.path);
    }
    let scripts = |source: &Source<'_>| scripts_text(source.text(&file.path).as_deref());
    let same = scripts(base).zip(scripts(head)).is_some_and(|(before, after)| before == after);
    is_check_configuration_path(&file.path) && !same
}

/// The files in which a CI repair round took back what the request itself had added to the tests and check configurations,
/// such as the test that failed. The difference between the target and the head does not tell: it no longer shows the test
/// or configuration at all, or shows a file whose test code is as the target's.
///
/// A pull request that no longer shows what a round only changed is as the target again: the target took the same change, or
/// a later round restored it.
fn taken_back<'a>(input: &FactInput<'a>, head: &Source<'_>) -> BTreeSet<&'a str> {
    let shown: HashSet<&str> = input.remote.files.iter().map(|file| file.path.as_str()).collect();
    let requested = input.delivered.iter().filter_map(|change| Some((change.path.as_str(), text_of(change)?)));
    let requested: HashMap<&str, _> = requested.collect();
    let is_taken_back = |change: &&FileChange| {
        let path = change.path.as_str();
        let requested = requested.get(path);
        if is_test_path(path) || (is_check_configuration_path(path) && !is_package_manifest(path)) {
            let is_removed = change.content.is_none() && !head.has(path);
            return !shown.contains(path) && (requested.is_some() || is_removed);
        }
        requested.filter(|_| may_hold_tests(path)).is_some_and(|requested| {
            let keeps = |text: Option<Cow<'_, str>>| keeps_tests(path, requested, &text.unwrap_or_default());
            !keeps(text_of(change)) && !keeps(head.text(path))
        })
    };
    input.repaired.iter().filter(is_taken_back).map(|change| change.path.as_str()).collect()
}

/// The text a change leaves in its file; None when it deletes the file.
fn text_of(change: &FileChange) -> Option<Cow<'_, str>> {
    change.content.as_deref().map(|content| decoded(content, change.encoding == EChangeEncoding::Base64))
}

/// The checks a changed file no longer states: scripts a registered check runs, gates of the factory definition and
/// required CI jobs, or the whole file when it is a deleted check configuration.
fn checks_removed(
    file: &DiffFile,
    input: &FactInput<'_>,
    base: &Source<'_>,
    head: &Source<'_>,
    readers: Readers<'_>,
) -> Vec<String> {
    let path = file.path.as_str();
    let (before, after) = (base.text(path), head.text(path));
    let (before, after) = (before.as_deref(), after.as_deref());
    if is_package_manifest(path) {
        return removed_scripts(path, before, after, input.checks);
    }
    let mut removed = Vec::new();
    if path == FACTORY_PATH {
        removed.extend(removed_definition_gates(before, after, head.has(path), readers));
    }
    if is_check_configuration_path(path) {
        if base.has(path) && !head.has(path) {
            removed.push(path.to_owned());
        } else {
            removed.extend(removed_required_ci(file, before, after, input.required_ci, readers));
        }
    }
    removed
}

/// The scripts of a package manifest that a registered check runs and the head no longer declares.
fn removed_scripts(
    path: &str,
    before: Option<&str>,
    after: Option<&str>,
    checks: &[DevelopmentCheck],
) -> Vec<String> {
    let Some((before, after)) = package_scripts(before).zip(package_scripts(after)) else { return Vec::new() };
    let runs = |script: &String| checks.iter().any(|check| check.command.iter().skip(1).any(|word| word == script));
    before
        .iter()
        .filter(|script| !after.contains(script) && runs(script))
        .map(|script| format!("{path} scripts.{script}"))
        .collect()
}

/// Whether there is evidence and the fixed base or head holds each piece of it.
fn is_held(evidence: &[Evidence], base: &Source<'_>, head: &Source<'_>) -> bool {
    !evidence.is_empty()
        && evidence.iter().all(|item| {
            let cited = std::slice::from_ref(item);
            valid_evidence(cited, head.snapshot) || valid_evidence(cited, base.snapshot)
        })
}
