//! Test code inside files no test path rule names.

use std::sync::LazyLock;

use serde::Deserialize;

use crate::fixtures::read;
use crate::test_regions::{may_hold_tests, test_lines};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Recorded {
    may_hold_tests: Vec<PathCase>,
    test_lines: Vec<FileCase>,
}

#[derive(Deserialize)]
struct PathCase {
    path: String,
    holds: bool,
}

#[derive(Deserialize)]
struct FileCase {
    name: String,
    path: String,
    content: String,
    lines: Vec<String>,
}

static RECORDED: LazyLock<Recorded> = LazyLock::new(|| read(include_str!("../testdata/regions.json")));

#[test]
fn a_file_may_hold_tests_by_its_language() {
    for case in &RECORDED.may_hold_tests {
        assert_eq!(may_hold_tests(&case.path), case.holds, "{}", case.path);
    }
}

#[test]
fn every_recorded_file_has_the_recorded_test_lines() {
    for case in &RECORDED.test_lines {
        assert_eq!(test_lines(&case.path, &case.content), case.lines, "{}", case.name);
    }
}

#[test]
fn the_test_line_of_every_language_is_test_code_and_the_code_it_tests_is_not() {
    let recorded = |name: String| {
        let case = RECORDED.test_lines.iter().find(|case| case.name == name).unwrap_or_else(|| panic!("no {name}"));
        test_lines(&case.path, &case.content)
    };
    let samples: Vec<&str> =
        RECORDED.test_lines.iter().filter_map(|case| case.name.strip_suffix(" source")).collect();
    assert_eq!(samples.len(), 18);
    for path in samples {
        let lines = recorded(format!("{path} source"));
        assert!(!lines.is_empty(), "{path}");
        assert_ne!(recorded(format!("{path} without the test line")), lines, "{path}");
        assert_eq!(recorded(format!("{path} with the tested code edited")), lines, "{path}");
    }
}

const TESTED_CRATE: &str = "pub fn total() -> u32 { 42 }

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn totals() {
        let expected = 42;
        assert_eq!(total(), expected);
    }
}
";

#[test]
fn a_removed_test_module_leaves_no_test_code_and_an_added_test_keeps_the_old() {
    assert!(test_lines("src/lib.rs", "pub fn total() -> u32 { 42 }\n").is_empty());
    let grown = TESTED_CRATE.replacen(
        "    }\n}\n",
        "    }\n\n    #[test]\n    fn rounds() {\n        assert_eq!(total() % 2, 0);\n    }\n}\n",
        1,
    );
    let grown = test_lines("src/lib.rs", &grown);
    for line in test_lines("src/lib.rs", TESTED_CRATE) {
        assert!(grown.contains(&line), "{line} in {grown:?}");
    }
    assert!(grown.contains(&"assert_eq!(total() % 2, 0);"), "{grown:?}");
}

#[test]
fn test_code_stays_whole_across_delimiters_in_strings_characters_and_comments() {
    let source = r###"pub fn total() -> u32 { 42 }
#[cfg(not(test))]
pub fn label() -> &'static str { "total" }
#[cfg(test)]
mod tests {
    // a closing brace in a comment: }
    #[test]
    fn formats() {
        let brace = '}';
        let raw = r#"}}"#;
        assert_eq!(format!("{}", brace), "}");
        assert_eq!(raw.len(), 2);
    }
}
"###;
    let lines = test_lines("src/lib.rs", source);
    assert!(lines.contains(&"assert_eq!(raw.len(), 2);"), "{lines:?}");
    assert!(!lines.contains(&r#"pub fn label() -> &'static str { "total" }"#), "{lines:?}");
}

#[test]
fn a_file_that_is_compiled_for_tests_alone_is_test_code_as_a_whole() {
    let helper = "pub fn assert_total(order: &Order, wanted: u32) {\n    assert_eq!(order.total(), wanted);\n}\n";
    let heads = [
        "#![cfg(test)]\n",
        "//! What the tests share.\n\n#![allow(\n    clippy::unwrap_used\n)]\n#![cfg(all(test, unix))]\n",
    ];
    for head in heads {
        let source = format!("{head}\nuse crate::Order;\n\n{helper}");
        let lines = test_lines("src/order_checks.rs", &source);
        for line in ["use crate::Order;", "assert_eq!(order.total(), wanted);"] {
            assert!(lines.contains(&line), "{line} in {lines:?}");
        }
    }
    for head in ["", "#![cfg(not(test))]\n", "#![cfg_attr(test, allow(dead_code))]\n"] {
        assert!(test_lines("src/order_checks.rs", &format!("{head}{helper}")).is_empty(), "{head}");
    }
}

#[test]
fn an_inline_snapshot_literal_is_test_code_in_any_file() {
    let source = "export const answer = 42
export function checkTotal(value: string) {
  check(value).toMatchInlineSnapshot(`
    \"Total: 42\"
  `)
}
";
    for path in ["src/total.test.tsx", "src/total.ts"] {
        let lines = test_lines(path, source);
        assert!(lines.contains(&r#""Total: 42""#), "{path}: {lines:?}");
    }
}

#[test]
fn a_file_of_an_unmarked_language_holds_no_test_lines() {
    assert!(test_lines("orders/order_test.go", "func TestA(t *testing.T) {}\n").is_empty());
}
