//! Whether each target's manifest says of its sources what they hold: tests, and examples in the documentation.

use std::fs;
use std::path::{Path, PathBuf};

use crate::graph::{Package, Target};

/// The targets of `package` whose `test` or `doctest` differs from what their sources hold, and its test programs that
/// cargo is told not to run.
pub fn untrue(package: &Package) -> Vec<String> {
    let (own, others): (Vec<_>, Vec<_>) =
        package.targets.iter().partition(|target| target.src_path.starts_with(package.directory.join("src")));
    let unlike =
        own.iter().flat_map(|target| differences(&package.name, target, &sources(&package.directory, target)));
    unlike.chain(others.iter().filter_map(|target| unrun(&package.name, target))).collect()
}

/// A test program with `test = false`: its tests would be skipped without a word.
fn unrun(package: &str, target: &Target) -> Option<String> {
    let is_unrun = target.kind.iter().any(|kind| kind == "test") && !target.test;
    is_unrun.then(|| format!("{package}, {}: `test` is false for a test program", target.name))
}

/// The sources of a target below `src`: a program in `src/bin` is one file, and every other file there belongs to the
/// library, or to the program of a package that has none.
fn sources(package: &Path, target: &Target) -> Vec<String> {
    let programs = package.join("src/bin");
    let mut files = Vec::new();
    if target.src_path.starts_with(&programs) {
        files.push(target.src_path.clone());
    } else {
        rust_files(&package.join("src"), &mut files);
        files.retain(|file| !file.starts_with(&programs));
    }
    files.iter().map(|file| fs::read_to_string(file).expect("a source")).collect()
}

fn rust_files(directory: &Path, files: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(directory).expect("a directory of sources") {
        let path = entry.expect("an entry").path();
        if path.is_dir() {
            rust_files(&path, files);
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            files.push(path);
        }
    }
}

/// What the manifest of `package` says of `target` that is not so of its `sources`.
pub fn differences(package: &str, target: &Target, sources: &[String]) -> Vec<String> {
    let mut found = Vec::new();
    let mut compare = |key: &str, says: bool, holds: bool, what: &str| {
        if says != holds {
            let name = &target.name;
            found.push(format!(
                "{package}, {name}: `{key}` is {says}, and it holds {}{what}",
                if holds { "" } else { "no " }
            ));
        }
    };
    compare("test", target.test, sources.iter().any(|source| holds_tests(source)), "tests");
    compare(
        "doctest",
        target.doctest,
        sources.iter().any(|source| holds_examples(source)),
        "documentation examples",
    );
    found
}

/// Whether an attribute of the source names a test: `#[test]`, `#[tokio::test(…)]`, `#[cfg(test)]`.
fn holds_tests(source: &str) -> bool {
    source.lines().map(str::trim_start).filter(|line| line.starts_with("#[") || line.starts_with("#![")).any(
        |line| {
            line.split(|letter: char| !letter.is_alphanumeric() && letter != '_' && letter != '-')
                .any(|word| word == "test")
        },
    )
}

/// Whether the documentation holds a block that `rustdoc` compiles: one that names no other language and is not ignored.
fn holds_examples(source: &str) -> bool {
    let documentation = source
        .lines()
        .filter_map(|line| line.trim_start().strip_prefix("///").or_else(|| line.trim_start().strip_prefix("//!")));
    let mut inside = false;
    for fence in documentation.filter_map(|line| line.trim_start().strip_prefix("```")) {
        inside = !inside;
        let mut words = fence.split([',', ' ']).filter(|word| !word.is_empty());
        if inside && words.all(|word| ["rust", "should_panic", "no_run", "compile_fail"].contains(&word)) {
            return true;
        }
    }
    false
}

#[test]
fn a_test_program_that_cargo_is_told_not_to_run_is_found() {
    let found = |kind: &str, test| {
        let target = Target {
            name: "it".to_owned(),
            kind: vec![kind.to_owned()],
            src_path: PathBuf::new(),
            test,
            doctest: false,
        };
        unrun("milo-told", &target)
    };
    assert_eq!(found("test", false).as_deref(), Some("milo-told, it: `test` is false for a test program"));
    assert_eq!(found("test", true), None);
    assert_eq!(found("custom-build", false), None);
}

#[test]
fn a_target_that_would_skip_its_tests_or_is_built_for_none_is_found() {
    let target = |test, doctest| Target {
        name: "told".to_owned(),
        kind: vec!["lib".to_owned()],
        src_path: PathBuf::new(),
        test,
        doctest,
    };
    let found =
        |test, doctest, source: &str| differences("milo-told", &target(test, doctest), &[source.to_owned()]);
    for tests in [
        "#[test]\nfn it() {}",
        "    #[tokio::test(start_paused = true)]",
        "#[cfg(test)]\n#[path = \"a_tests.rs\"]\nmod a_tests;",
    ] {
        assert_eq!(found(false, false, tests), ["milo-told, told: `test` is false, and it holds tests"]);
        assert_eq!(found(true, false, tests), [""; 0]);
    }
    for none in ["// #[test] in a comment", "#[cfg(feature = \"test-util\")]", "fn test() {}"] {
        assert_eq!(found(true, false, none), ["milo-told, told: `test` is true, and it holds no tests"]);
    }
    for example in ["/// ```\n/// told::it();\n/// ```", "//! ```rust,no_run\n//! ```"] {
        assert_eq!(
            found(false, false, example),
            ["milo-told, told: `doctest` is false, and it holds documentation examples"]
        );
    }
    for none in ["//! ```ignore\n//! told::it();\n//! ```\n//! Then:\n//! ```text\n//! ```", "// ```\n// ```"] {
        assert_eq!(
            found(false, true, none),
            ["milo-told, told: `doctest` is true, and it holds no documentation examples"]
        );
    }
}
