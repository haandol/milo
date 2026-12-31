//! The external dependencies a change brings in.

use cstore::{TierFacts, TierFactsSimilarUnit, TierFactsSimilarUnitStatus};

use crate::facts::{facts_of, facts_under};
use crate::support::texts;

const SECTION: &str = "new external dependencies > ";
const LISTS: &str = "new external dependencies > requirements-style lists and dependency sources > ";
const UNNAMED: &str = "new external dependencies > declarations no manifest name identifies > ";
const CODE: &str = "new external dependencies > external code a change brings in without a declaration file > ";
const FORMATS: &str =
    "new external dependencies > registered declaration formats of R, sbt, .NET, CMake, Ruby and Unity > ";
const UNREGISTERED: &str =
    "new external dependencies > a new dependency in a format outside the registered list > ";

fn facts(section: &str, test: &str) -> Vec<TierFacts> {
    facts_of(&format!("{section}{test}"))
}

/// The facts name exactly the `added` dependencies and the files that may bring in others.
#[track_caller]
fn assert_brings_in(facts: &TierFacts, added: &[&str], unconfirmed: &[&str]) {
    assert_eq!(facts.dependencies.added, texts(added));
    assert_eq!(facts.dependencies.unknown, texts(unconfirmed));
}

#[test]
fn an_entry_added_to_a_manifest_that_is_not_compared_is_unconfirmed() {
    for (test, facts) in facts_under(&format!("{SECTION}reads an entry added to ")) {
        let path = test.strip_suffix(" it cannot compare as an unconfirmed dependency").unwrap();
        assert_brings_in(&facts[0], &[], &[path]);
    }
}

#[test]
fn a_dependency_added_to_a_compared_manifest_and_a_new_package_are_named() {
    let facts = facts(
        SECTION,
        "judges a dependency added to a compared manifest, and a new package path, high whatever the review says",
    );
    assert_brings_in(&facts[0], &["left-pad"], &[]);
    assert_eq!(facts[1].new_paths, texts(&["packages/b"]));
}

#[test]
fn a_manifest_edit_that_only_removes_lines_brings_in_nothing() {
    let facts = facts(SECTION, "reads a manifest edit that only removes lines as no new dependency");
    assert_brings_in(&facts[0], &[], &[]);
}

#[test]
fn an_entry_added_to_a_requirements_list_is_named() {
    let added = [("dev-requirements.txt", "requests"), ("test-requirements.txt", "flask-login")];
    for (test, facts) in facts_under(&format!("{LISTS}reads an entry added to the requirements list ")) {
        let path = test.strip_suffix(" as a new dependency").unwrap();
        match added.iter().find(|(list, _)| *list == path) {
            Some((_, name)) => assert_brings_in(&facts[0], &[name], &[]),
            None => assert!(
                facts[0].dependencies.added.len() == 1 && facts[0].dependencies.unknown.is_empty(),
                "{path}: {:?}",
                facts[0].dependencies
            ),
        }
    }
}

#[test]
fn a_requirements_line_that_names_a_source_is_unconfirmed() {
    let mut lines = 0;
    for (test, facts) in facts_under(&format!("{LISTS}reads ")) {
        let Some(line) = test.strip_suffix(" as an unconfirmed dependency") else { continue };
        let (path, _) = line.split_once(" gaining the line ").unwrap();
        assert_eq!(facts[0].dependencies.unknown, texts(&[path]), "{test}");
        lines += 1;
    }
    assert!(lines > 0);
}

#[test]
fn a_new_pin_and_a_removed_reference_bring_in_nothing() {
    let facts =
        facts(LISTS, "reads a new pin of a listed requirement and a removed reference as no new dependency");
    assert_brings_in(&facts[0], &[], &[]);
    assert_brings_in(&facts[1], &[], &[]);
}

#[test]
fn a_changed_source_or_an_unparsable_compared_manifest_is_unconfirmed() {
    let facts = facts(
        LISTS,
        "reads a changed source of a dependency in a compared manifest, or one it cannot parse, as unconfirmed",
    );
    let (range, sources) = facts.split_last().unwrap();
    let paths: Vec<&str> =
        sources.iter().map(|facts| facts.dependencies.unknown.first().map_or("", String::as_str)).collect();
    let mut expected = vec!["package.json"; 7];
    expected.extend(["composer.json", "go.mod"]);
    assert_eq!(paths, expected);
    // A version range of a registry dependency is compared by name.
    assert_brings_in(range, &[], &[]);
}

#[test]
fn a_manifest_whose_base_version_could_not_be_read_is_unconfirmed() {
    let facts = facts(
        LISTS,
        "reads a manifest whose base version it could not read as unconfirmed, not as declaring nothing",
    );
    assert_brings_in(&facts[0], &[], &["package.json"]);
}

#[test]
fn an_added_submodule_is_unconfirmed_and_a_moved_or_removed_one_is_none() {
    let facts =
        facts(UNNAMED, "reads an added git submodule as an unconfirmed dependency, and a removed one as none");
    let mut added = facts[0].dependencies.clone();
    added.unknown.sort();
    assert!(added.added.is_empty());
    assert_eq!(added.unknown, texts(&[".gitmodules", "vendor/payments-sdk"]));
    assert_eq!(facts[1].dependencies.unknown, texts(&["vendor/payments-sdk"]));
    assert_brings_in(&facts[2], &[], &[]);
    assert_eq!(facts[3].dependencies.unknown, texts(&[".gitmodules"]));
    assert_brings_in(&facts[4], &[], &[]);
}

#[test]
fn a_pip_list_another_list_includes_is_compared_whatever_its_name() {
    let facts = facts(UNNAMED, "compares a pip list another list includes by -r or -c, whatever its name");
    assert_brings_in(&facts[0], &["requests"], &[]);
    assert_brings_in(&facts[1], &["idna"], &[]);
    assert_brings_in(&facts[2], &[], &["deps/shared/core.list"]);
}

#[test]
fn a_changed_gradle_declaration_is_unconfirmed() {
    let facts = facts(
        UNNAMED,
        "reads a changed Gradle script plugin, version catalog or buildSrc declaration as unconfirmed",
    );
    let declarations = [
        "gradle/dependencies.gradle",
        "gradle/extra.deps",
        "catalogs/app.toml",
        "gradle/tools.versions.toml",
        "buildSrc/src/main/kotlin/Deps.kt",
    ];
    for (facts, path) in facts.iter().zip(declarations) {
        assert_brings_in(facts, &[], &[path]);
    }
    // A file a copy task reads with `from file(…)` declares no dependency.
    assert_brings_in(&facts[5], &[], &[]);
}

#[test]
fn external_code_brought_in_without_a_declaration_file_is_unconfirmed() {
    for (test, facts) in facts_under(CODE) {
        if let Some((_, path)) =
            test.rsplit_once(" of ").filter(|_| test.contains(" as an unconfirmed dependency of "))
        {
            assert_brings_in(&facts[0], &[], &[path]);
        } else if let Some(line) = test.strip_prefix("reads a line added to the module mapping ") {
            assert_brings_in(&facts[0], &[], &[line.strip_suffix(" as an unconfirmed dependency").unwrap()]);
        } else if test.ends_with(" as no dependency") {
            assert_brings_in(&facts[0], &[], &[]);
        }
    }
    let new = facts(CODE, "reads a new file that brings in external code as an unconfirmed dependency");
    assert_eq!(new[0].dependencies.unknown, texts(&["src/remote.ts"]));
}

#[test]
fn a_code_file_that_could_not_be_read_is_unconfirmed_when_the_change_adds_lines() {
    let facts =
        facts(CODE, "reads a code file whose versions it could not read as unconfirmed when the change adds lines");
    for facts in &facts[..2] {
        assert_eq!(facts.dependencies.unknown.len(), 1, "{:?}", facts.dependencies);
    }
    assert_brings_in(&facts[2], &[], &[]);
    assert_brings_in(&facts[3], &[], &[]);
}

#[test]
fn a_line_added_to_a_registered_declaration_format_is_unconfirmed() {
    for (test, facts) in facts_under(FORMATS) {
        if let Some((_, path)) = test.rsplit_once(" as an unconfirmed dependency of ") {
            assert_brings_in(&facts[0], &[], &[path]);
        }
    }
    let ruby =
        "reads a Ruby script that changes outside its bundler/inline block, and a plain script, as no dependency";
    for facts in facts(FORMATS, ruby) {
        assert_brings_in(&facts, &[], &[]);
    }
}

#[test]
fn a_format_outside_the_registered_list_leaves_the_facts_without_a_dependency() {
    let reported = facts(UNREGISTERED, "is high when the review reports a new dependency, whatever the facts say");
    assert_brings_in(&reported[0], &[], &[]);
    let unit = "업무 경계 orders".to_owned();
    assert_eq!(
        reported[0].similar.units,
        [TierFactsSimilarUnit { unit, status: TierFactsSimilarUnitStatus::Verified }]
    );
    facts(UNREGISTERED, "is judged by the facts alone when the review reports none or cannot tell");
}
