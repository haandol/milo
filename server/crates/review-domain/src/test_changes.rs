//! How a change alters the assertions of a test and the test code inside other files.

use std::collections::HashMap;
use std::sync::LazyLock;

use cstore::DiffFile;
use js::Regexp;

use crate::check_changes::{added_lines, removed_lines};
use crate::source::{Source, is_text};
use crate::test_regions::{may_hold_tests, test_lines};

/// The assertion lines of the common test frameworks: Jest and Vitest matchers, xUnit and NUnit `Assert.*`, XCTest and
/// Swift Testing, GoogleTest, testify `require.*`, Kotest and FluentAssertions `should*`, minitest `refute*`, Go's
/// `t.Error`/`t.Fatal` and every `assert*` and `expect*` form.
static ASSERTION: LazyLock<Regexp> = LazyLock::new(|| {
    Regexp::new(
        r"\b(expect\w*|assert\w*|Assert\w*|should\w*|Should\w*|refute\w*|toBe\w*|toEqual|toStrictEqual|toMatch\w*|toThrow\w*|toHaveBeenCalled\w*|toContain\w*|XCTAssert\w*|XCTFail|XCTUnwrap|EXPECT_[A-Z_]+|ASSERT_[A-Z_]+|require\.[A-Z]\w*|t\.(Error|Fatal|Fail)\w*)\b|#(expect|require)\b",
        "",
    )
});

/// How a change alters test code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TestCodeChange {
    /// The file with its test code is gone.
    Deleted,
    /// Fewer assertion lines remain.
    Assertions,
    /// Another line of test code is deleted or rewritten. An assertion of a framework [`ASSERTION`] does not know may be
    /// among them.
    Changed,
    /// The test code only grows.
    Added,
}

/// How a unified diff alters a file that is test code as a whole.
pub(crate) fn diff_change(patch: &str) -> TestCodeChange {
    if assertions(removed_lines(patch)) > assertions(added_lines(patch)) {
        TestCodeChange::Assertions
    } else if removed_lines(patch).next().is_some() {
        TestCodeChange::Changed
    } else {
        TestCodeChange::Added
    }
}

/// How many of the lines assert something.
pub(crate) fn assertions<'t>(lines: impl IntoIterator<Item = &'t str>) -> usize {
    lines.into_iter().filter(|line| ASSERTION.test(line)).count()
}

/// How a change alters the test code inside a file no test path names (see [`test_lines`]), comparing the base version
/// with the head version line for line; None when it does not, or there is no test code. A version that could not be read
/// may hold test code, so a change that deletes lines from it, or whose diff could not be read either, counts as changed.
pub(crate) fn test_code_change(file: &DiffFile, base: &Source<'_>, head: &Source<'_>) -> Option<TestCodeChange> {
    let from = file.previous_path.as_ref().unwrap_or(&file.path);
    if !may_hold_tests(from) && !may_hold_tests(&file.path) {
        return None;
    }
    base.file(from).filter(|held| is_text(held))?;
    let Some(before) = base.text(from) else {
        let patch = file.patch.as_deref().unwrap_or_default();
        let may_change = patch.is_empty() || removed_lines(patch).next().is_some();
        return may_change.then_some(TestCodeChange::Changed);
    };
    let was = test_lines(from, &before);
    let after = head.text(&file.path);
    if head.has(&file.path) && after.is_none() {
        return (!was.is_empty()).then_some(TestCodeChange::Changed);
    }
    let after = after.unwrap_or_default();
    let now = test_lines(&file.path, &after);
    if was.is_empty() {
        return (!now.is_empty()).then_some(TestCodeChange::Added);
    }
    if !head.has(&file.path) {
        return Some(TestCodeChange::Deleted);
    }
    if assertions(now.iter().copied()) < assertions(was.iter().copied()) {
        Some(TestCodeChange::Assertions)
    } else if !holds_all(&now, &was) {
        Some(TestCodeChange::Changed)
    } else {
        (now.len() > was.len()).then_some(TestCodeChange::Added)
    }
}

/// Whether the file with the text `after` still has each line of test code it has with the text `before`.
pub(crate) fn keeps_tests(path: &str, before: &str, after: &str) -> bool {
    holds_all(&test_lines(path, after), &test_lines(path, before))
}

/// Whether `lines` holds each wanted line as often as it is wanted.
fn holds_all(lines: &[&str], wanted: &[&str]) -> bool {
    let mut remaining: HashMap<&str, usize> = HashMap::new();
    for line in lines {
        *remaining.entry(line).or_default() += 1;
    }
    wanted.iter().all(|line| match remaining.get_mut(line) {
        Some(count) if *count > 0 => {
            *count -= 1;
            true
        }
        _ => false,
    })
}
