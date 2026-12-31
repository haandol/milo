//! Test code inside files no test path rule names.
//!
//! These are the languages whose tests conventionally live beside the code they test (Rust unit and documentation tests,
//! Zig and D test blocks, Python and Elixir doctests, Vitest in-source tests, OCaml inline tests, Haskell doctests), test
//! functions or suites any language marks with an attribute, an annotation or a test call, and inline snapshot literals. A
//! region is found by its marker and extends over the block the marker opens. When the block cannot be delimited the
//! region runs on rather than stopping early, so test code is over- rather than under-counted.

use std::sync::LazyLock;

use js::Regexp;

use crate::block::{Block, Syntax, block_end};
use crate::text::{is_space, lines, trim};

/// How far the region a marker opens extends.
#[derive(Clone, Copy)]
enum Extent {
    /// The braced block after the marker, or the statement the marker ends at a `;` before any brace.
    Brace,
    /// The parenthesised call the marker opens: its `(` is the last one of the match.
    Call,
    /// The marker line and every following line indented deeper than it, or blank.
    Indent,
    /// The marker line and the following lines up to a blank line: a doctest's input and expected output.
    Doctest,
    /// The marker line and the following lines up to the next top-level declaration.
    TopLevel,
    /// A fenced code block of documentation comments, from its opening to its closing fence.
    Fence,
    /// The whole file, when the marker stands before every item of it.
    File,
}

struct Marker {
    pattern: Regexp,
    extent: Extent,
    /// A further condition on the line, for markers a pattern alone cannot state.
    accepts: fn(&str) -> bool,
}

impl Marker {
    fn new(pattern: &str, extent: Extent) -> Marker {
        Marker { pattern: Regexp::new(pattern, ""), extent, accepts: |_| true }
    }

    fn accepting(self, accepts: fn(&str) -> bool) -> Marker {
        Marker { accepts, ..self }
    }
}

/// Languages that mark test code alike.
struct Family {
    extensions: Regexp,
    markers: Vec<Marker>,
    syntax: Syntax,
}

impl Family {
    fn new(extensions: &str, syntax: Syntax, markers: Vec<Marker>) -> Family {
        Family { extensions: Regexp::new(extensions, ""), markers, syntax }
    }
}

/// `#[cfg(test)]` and `#[cfg(all(test, …))]`/`#[cfg(any(test, …))]`, never `#[cfg(not(test))]`; `#![…]` alike.
fn is_test_configuration(line: &str) -> bool {
    static OPENS: LazyLock<Regexp> = LazyLock::new(|| Regexp::new(r"^\s*#!?\[\s*cfg\s*\(", ""));
    static NAMES_TEST: LazyLock<Regexp> = LazyLock::new(|| Regexp::new(r"[(,\s]test\b", ""));
    static NOT_TEST: LazyLock<Regexp> = LazyLock::new(|| Regexp::new(r"not\s*\(\s*test\b", ""));

    OPENS.test(line) && NAMES_TEST.test(line) && !NOT_TEST.test(line)
}

const JVM_TEST_ANNOTATION: &str =
    r"^\s*@([\w]+\.)*(Test|ParameterizedTest|RepeatedTest|TestFactory|TestTemplate|Property|Example|Theory)\b";
const TEST_SUITE_CLASS: &str = r"\b(extends|:)\s*([\w]+\.)*(TestCase|XCTestCase|Specification|(Any)?(Fun|Flat|Word|Free|Prop|Feature|Ref|String|Should|Describe|Behavior|Expect|Annotation)(Spec|Suite)|ScalaCheckSuite)\b";
const DOCUMENTATION_FENCE: &str = r"^\s*\/\/[/!]\s*```";

static FAMILIES: LazyLock<Vec<Family>> = LazyLock::new(|| {
    let plain = Syntax::default();
    let quoted = Syntax { quoted_strings: true, ..plain };
    vec![
        Family::new(
            r"\.rs$",
            Syntax { raw_strings: true, ..plain },
            vec![
                Marker::new(r"^\s*#\[", Extent::Brace).accepting(is_test_configuration),
                Marker::new(r"^\s*#!\[", Extent::File).accepting(is_test_configuration),
                Marker::new(
                    r"^\s*#\[\s*([\w]+::)*(test|bench|rstest|test_case|test_log::test|quickcheck|proptest|wasm_bindgen_test|sqlx::test)\b",
                    Extent::Brace,
                ),
                Marker::new(r"^\s*(proptest|quickcheck)!\s*\{", Extent::Brace),
                Marker::new(DOCUMENTATION_FENCE, Extent::Fence),
            ],
        ),
        Family::new(r"\.zig$", plain, vec![Marker::new(r#"^\s*test\b\s*("[^"]*"|\w+)?\s*\{"#, Extent::Brace)]),
        Family::new(r"\.d$", plain, vec![Marker::new(r"^\s*unittest\b", Extent::Brace)]),
        Family::new(
            r"\.pyi?$",
            plain,
            vec![
                Marker::new(r"^\s*(async\s+)?def\s+test\w*\s*\(", Extent::Indent),
                Marker::new(
                    r"^\s*class\s+(Test\w*|\w+\s*\(\s*([\w]+\.)*(TestCase|IsolatedAsyncioTestCase)\b)",
                    Extent::Indent,
                ),
                Marker::new(r"^\s*>>>", Extent::Doctest),
            ],
        ),
        Family::new(
            r"\.(m?[jt]sx?|c[jt]s|mts|vue|svelte)$",
            quoted,
            vec![
                Marker::new(r"\bif\s*\(\s*import\.meta\.vitest\s*\)", Extent::Brace),
                Marker::new(
                    r#"(^|[^\w.$])(describe|it|test|suite|bench)(\.(only|skip|todo|concurrent|sequential|fails|each|skipIf|runIf)\b(\([^)]*\))?)*\s*\(\s*['"`]"#,
                    Extent::Call,
                ),
                Marker::new(r"\bto(MatchInlineSnapshot|ThrowErrorMatchingInlineSnapshot)\s*\(", Extent::Call),
            ],
        ),
        Family::new(
            r"\.(java|kt|kts|scala)$",
            plain,
            vec![Marker::new(JVM_TEST_ANNOTATION, Extent::Brace), Marker::new(TEST_SUITE_CLASS, Extent::Brace)],
        ),
        Family::new(
            r"\.groovy$",
            quoted,
            vec![Marker::new(JVM_TEST_ANNOTATION, Extent::Brace), Marker::new(TEST_SUITE_CLASS, Extent::Brace)],
        ),
        Family::new(
            r"\.(cs|vb)$",
            plain,
            vec![Marker::new(
                r"^\s*\[\s*([\w]+\.)*(Fact|Theory|Test|TestMethod|DataTestMethod|TestCase|TestCaseSource|TestFixture|TestClass)\b",
                Extent::Brace,
            )],
        ),
        Family::new(
            r"\.swift$",
            plain,
            vec![Marker::new(r"^\s*@(Test|Suite)\b", Extent::Brace), Marker::new(TEST_SUITE_CLASS, Extent::Brace)],
        ),
        Family::new(
            r"\.(c|cc|cpp|cxx|c\+\+|h|hh|hpp|hxx|m|mm)$",
            plain,
            vec![
                Marker::new(
                    r"^\s*(TEST|TEST_F|TEST_P|TYPED_TEST|TYPED_TEST_P|TEST_CASE|TEST_CASE_METHOD|TEST_CASE_FIXTURE|TEST_CASE_TEMPLATE|SCENARIO|DOCTEST_TEST_CASE|BOOST_AUTO_TEST_CASE|BOOST_FIXTURE_TEST_CASE|BOOST_AUTO_TEST_SUITE)\s*\(",
                    Extent::Brace,
                ),
                Marker::new(r"^\s*-\s*\(void\)\s*test\w*", Extent::Brace),
            ],
        ),
        Family::new(r"\.exs?$", plain, vec![Marker::new(r"^\s*iex(\(\d+\))?>", Extent::Doctest)]),
        Family::new(
            r"\.mli?$",
            plain,
            vec![Marker::new(r"^let%(test|test_unit|expect_test|test_module)\b", Extent::TopLevel)],
        ),
        Family::new(r"\.l?hs$", plain, vec![Marker::new(r"^\s*--\s*(>>>|prop>)", Extent::Doctest)]),
        Family::new(
            r"\.(clj|cljs|cljc|rkt|scm|lisp|el)$",
            Syntax { lisp: true, ..plain },
            vec![Marker::new(r"\((deftest|with-test|module\+\s+test|ert-deftest)\b", Extent::Call)],
        ),
    ]
});

/// Whether a file is in a language whose test code can be found inside it by markers.
pub(crate) fn may_hold_tests(path: &str) -> bool {
    FAMILIES.iter().any(|family| family.extensions.test(path))
}

/// The lines of test code in a file, trimmed and without blank lines, in file order; none for a language no tests are
/// found in by markers. Attribute, annotation and decorator lines directly above a marked test belong to it.
pub(crate) fn test_lines<'t>(path: &str, content: &'t str) -> Vec<&'t str> {
    let families = FAMILIES.iter().filter(|family| family.extensions.test(path));
    let mut text = Marked::new(lines(content));
    for family in families {
        for marker in &family.markers {
            text.mark(marker, family.syntax);
        }
    }
    let test_code = text.lines.iter().zip(&text.marked).filter(|(_, marked)| **marked);
    test_code.map(|(line, _)| trim(line)).filter(|line| !line.is_empty()).collect()
}

/// The lines of a file, and which of them are test code.
struct Marked<'t> {
    lines: Vec<&'t str>,
    marked: Vec<bool>,
}

impl<'t> Marked<'t> {
    fn new(lines: Vec<&'t str>) -> Marked<'t> {
        Marked { marked: vec![false; lines.len()], lines }
    }

    /// Marks every region the marker opens.
    fn mark(&mut self, marker: &Marker, syntax: Syntax) {
        let mut unread = 0..self.lines.len();
        while let Some(index) = unread.next() {
            let line = self.lines[index];
            let Some(found) = marker.pattern.exec(line).filter(|_| (marker.accepts)(line)) else { continue };
            match marker.extent {
                Extent::Brace => {
                    let end = block_end(&self.lines, index, found.start(), Block::Braces, syntax);
                    self.with_attributes(index, end);
                }
                Extent::Call => {
                    let called = found.text(0).rfind('(').map_or(found.end(), |paren| found.start() + paren + 1);
                    let end = block_end(&self.lines, index, called, Block::Call, syntax);
                    self.with_attributes(index, end);
                }
                Extent::Indent => self.with_attributes(index, self.indented_end(index)),
                Extent::TopLevel => self.with_attributes(index, self.declaration_end(index)),
                Extent::Doctest => {
                    let end = self.doctest_end(index);
                    self.marked[index..=end].fill(true);
                }
                Extent::Fence => {
                    let end = self.fence_end(index);
                    if is_rust_fence(line) {
                        self.marked[index..=end].fill(true);
                    }
                    unread = end + 1..self.lines.len();
                }
                Extent::File => {
                    if !self.lines[..index].iter().any(|line| is_rust_item(line)) {
                        self.marked.fill(true);
                    }
                }
            }
        }
    }

    /// Marks the lines, and the attribute lines directly above them.
    fn with_attributes(&mut self, start: usize, end: usize) {
        /// An attribute, annotation or decorator on a line of its own.
        static ATTRIBUTE: LazyLock<Regexp> =
            LazyLock::new(|| Regexp::new(r"^\s*(#\[.*\]|@[\w.]+(\(.*\))?|\[[\w.]+(\(.*\))?\])\s*$", ""));
        let above = self.lines[..start].iter().rev().take_while(|line| ATTRIBUTE.test(line)).count();
        self.marked[start - above..=end].fill(true);
    }

    /// The last of the lines after `index` for which `continues` holds without a gap; `index` when there is none.
    fn end_while(&self, index: usize, continues: impl Fn(&str) -> bool) -> usize {
        index + self.lines[index + 1..].iter().take_while(|line| continues(line)).count()
    }

    /// The last deeper-indented line of the block that starts at `index`; blank lines do not end it.
    fn indented_end(&self, index: usize) -> usize {
        let indent = leading_space(self.lines[index]);
        let end = self.end_while(index, |line| trim(line).is_empty() || leading_space(line) > indent);
        end - self.lines[index + 1..=end].iter().rev().take_while(|line| trim(line).is_empty()).count()
    }

    fn declaration_end(&self, index: usize) -> usize {
        static DECLARATION: LazyLock<Regexp> = LazyLock::new(|| Regexp::new(r"^[^\s)\]}|]", ""));
        self.end_while(index, |line| !DECLARATION.test(line))
    }

    /// Input and expected output run to a blank line, a line indented less than the prompt or the end of the docstring; a
    /// doctest in comments, to the comment's end.
    fn doctest_end(&self, index: usize) -> usize {
        static COMMENT: LazyLock<Regexp> = LazyLock::new(|| Regexp::new(r"^\s*--", ""));
        static COMMENT_TEXT: LazyLock<Regexp> = LazyLock::new(|| Regexp::new(r"^\s*--\s*\S", ""));
        static DOCSTRING_END: LazyLock<Regexp> = LazyLock::new(|| Regexp::new(r#"^\s*("""|''')"#, ""));

        if COMMENT.test(self.lines[index]) {
            return self.end_while(index, |line| COMMENT_TEXT.test(line));
        }
        let indent = leading_space(self.lines[index]);
        self.end_while(index, |line| {
            !trim(line).is_empty() && leading_space(line) >= indent && !DOCSTRING_END.test(line)
        })
    }

    /// The next fence of the same documentation comment, or the comment's end when the block does not close.
    fn fence_end(&self, index: usize) -> usize {
        static DOCUMENTATION: LazyLock<Regexp> = LazyLock::new(|| Regexp::new(r"^\s*\/\/[/!]", ""));
        let end = self.end_while(index, |line| DOCUMENTATION.test(line) && !FENCE.test(line));
        if self.lines.get(end + 1).is_some_and(|line| FENCE.test(line)) { end + 1 } else { end }
    }
}

static FENCE: LazyLock<Regexp> = LazyLock::new(|| Regexp::new(DOCUMENTATION_FENCE, ""));

/// Whether the code block a documentation fence opens is Rust, which rustdoc compiles or runs as a test.
fn is_rust_fence(line: &str) -> bool {
    static SEPARATORS: LazyLock<Regexp> = LazyLock::new(|| Regexp::new(r"[\s,]+", ""));
    const RUST: [&str; 9] = [
        "rust",
        "should_panic",
        "no_run",
        "compile_fail",
        "ignore",
        "edition2015",
        "edition2018",
        "edition2021",
        "edition2024",
    ];
    let info = FENCE.replace_first(line, "");
    let info = trim(&info);
    info.is_empty() || SEPARATORS.split(info).iter().all(|word| RUST.contains(word))
}

/// Whether the line begins an item of a Rust module, which the attributes of the module itself stand before.
fn is_rust_item(line: &str) -> bool {
    static ITEM: LazyLock<Regexp> = LazyLock::new(|| {
        let word = "pub|use|mod|fn|async|unsafe|extern|const|static|type|struct|enum|union|trait|impl";
        Regexp::new(&format!(r"^\s*(({word})\b|\w+!)"), "")
    });
    ITEM.test(line)
}

/// How many characters of white space the line starts with.
fn leading_space(line: &str) -> usize {
    line.chars().take_while(|character| is_space(*character)).count()
}
