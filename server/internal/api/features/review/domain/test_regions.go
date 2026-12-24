package reviewdomain

import (
	"slices"
	"strings"

	"github.com/haandol/milo/server/internal/js"
	"github.com/haandol/milo/server/internal/jsjson"
)

// Test code inside files no test path rule names: the languages whose tests conventionally live beside the
// code they test (Rust unit and documentation tests, Zig and D test blocks, Python and Elixir doctests, Vitest
// in-source tests, OCaml inline tests, Haskell doctests) and test functions or suites any language marks with
// an attribute, an annotation or a test call, and inline snapshot literals. A region is found by its marker
// and extends over the block the marker opens; when the block cannot be delimited the region runs on rather
// than stopping early, so test code is over- rather than under-counted.

// extent is how the extent of a region opened by a marker is found.
type extent int

const (
	// The braced block after the marker, or the statement the marker ends at a `;` before any brace.
	braceExtent extent = iota
	// The parenthesised call the marker opens, from the marker's own opening parenthesis.
	callExtent
	// The marker line and every following line indented deeper than it, or blank.
	indentExtent
	// The marker line and the following lines up to a blank line: a doctest's input and expected output.
	doctestExtent
	// The marker line and the following lines up to the next top-level declaration.
	toplevelExtent
	// A fenced code block of documentation comments, from its opening to its closing fence.
	fenceExtent
	// The marker line to the end of the file: an inner attribute that makes the whole module test code.
	restExtent
)

type marker struct {
	// The marker on a line; a call region is the call whose `(` is the last one of the match.
	pattern *js.Regexp
	extent  extent
	// A further condition on the line, for markers a pattern alone cannot state.
	accepts func(line string) bool
}

// syntax is how a language's strings and comments read, so delimiters inside them are not counted.
type syntax struct {
	// `'` opens a string (JavaScript, Groovy) rather than a character literal or a lifetime.
	quotedStrings bool
	// Rust raw strings `r#"…"#`.
	rawStrings bool
	// Lisp line comments start with `;` instead of `//`.
	lisp bool
}

type family struct {
	extensions *js.Regexp
	markers    []marker
	syntax     syntax
}

var (
	// attribute lines a test marker may follow (attributes, annotations and decorators) belong to the test
	// they mark.
	attribute         = js.MustRegexp(`^\s*(#\[.*\]|@[\w.]+(\(.*\))?|\[[\w.]+(\(.*\))?\])\s*$`, "")
	rustTestAttribute = js.MustRegexp(`^\s*#\[\s*([\w]+::)*(test|bench|rstest|test_case|test_log::test|quickcheck|proptest|wasm_bindgen_test|sqlx::test)\b`, "")
	cfgOpen           = js.MustRegexp(`^\s*#\[\s*cfg\s*\(`, "")
	cfgNamesTest      = js.MustRegexp(`[(,\s]test\b`, "")
	cfgNotTest        = js.MustRegexp(`not\s*\(\s*test\b`, "")
	jsTestCall        = js.MustRegexp(`(^|[^\w.$])(describe|it|test|suite|bench)(\.(only|skip|todo|concurrent|sequential|fails|each|skipIf|runIf)\b(\([^)]*\))?)*\s*\(\s*['"`+"`"+`]`, "")
	inlineSnapshot    = js.MustRegexp(`\bto(MatchInlineSnapshot|ThrowErrorMatchingInlineSnapshot)\s*\(`, "")
	jvmTestAnnotation = js.MustRegexp(`^\s*@([\w]+\.)*(Test|ParameterizedTest|RepeatedTest|TestFactory|TestTemplate|Property|Example|Theory)\b`, "")
	testSuiteClass    = js.MustRegexp(`\b(extends|:)\s*([\w]+\.)*(TestCase|XCTestCase|Specification|(Any)?(Fun|Flat|Word|Free|Prop|Feature|Ref|String|Should|Describe|Behavior|Expect|Annotation)(Spec|Suite)|ScalaCheckSuite)\b`, "")
)

// cfgTest accepts `#[cfg(test)]` and `#[cfg(all(test, …))]`/`#[cfg(any(test, …))]`, never `#[cfg(not(test))]`.
func cfgTest(line string) bool {
	return cfgOpen.Test(line) && cfgNamesTest.Test(line) && !cfgNotTest.Test(line)
}

var cLike = syntax{}

var families = []family{
	{
		extensions: js.MustRegexp(`\.rs$`, ""),
		markers: []marker{
			{pattern: js.MustRegexp(`^\s*#\[`, ""), extent: braceExtent, accepts: cfgTest},
			{pattern: js.MustRegexp(`^\s*#!\[`, ""), extent: restExtent, accepts: cfgTest},
			{pattern: rustTestAttribute, extent: braceExtent},
			{pattern: js.MustRegexp(`^\s*(proptest|quickcheck)!\s*\{`, ""), extent: braceExtent},
			{pattern: js.MustRegexp("^\\s*\\/\\/[/!]\\s*```", ""), extent: fenceExtent},
		},
		syntax: syntax{rawStrings: true},
	},
	{
		extensions: js.MustRegexp(`\.zig$`, ""),
		markers:    []marker{{pattern: js.MustRegexp(`^\s*test\b\s*("[^"]*"|\w+)?\s*\{`, ""), extent: braceExtent}},
		syntax:     cLike,
	},
	{
		extensions: js.MustRegexp(`\.d$`, ""),
		markers:    []marker{{pattern: js.MustRegexp(`^\s*unittest\b`, ""), extent: braceExtent}},
		syntax:     cLike,
	},
	{
		extensions: js.MustRegexp(`\.pyi?$`, ""),
		markers: []marker{
			{pattern: js.MustRegexp(`^\s*(async\s+)?def\s+test\w*\s*\(`, ""), extent: indentExtent},
			{pattern: js.MustRegexp(`^\s*class\s+(Test\w*|\w+\s*\(\s*([\w]+\.)*(TestCase|IsolatedAsyncioTestCase)\b)`, ""), extent: indentExtent},
			{pattern: js.MustRegexp(`^\s*>>>`, ""), extent: doctestExtent},
		},
		syntax: cLike,
	},
	{
		extensions: js.MustRegexp(`\.(m?[jt]sx?|c[jt]s|mts|vue|svelte)$`, ""),
		markers: []marker{
			{pattern: js.MustRegexp(`\bif\s*\(\s*import\.meta\.vitest\s*\)`, ""), extent: braceExtent},
			{pattern: jsTestCall, extent: callExtent},
			{pattern: inlineSnapshot, extent: callExtent},
		},
		syntax: syntax{quotedStrings: true},
	},
	{
		extensions: js.MustRegexp(`\.(java|kt|kts|scala)$`, ""),
		markers: []marker{
			{pattern: jvmTestAnnotation, extent: braceExtent},
			{pattern: testSuiteClass, extent: braceExtent},
		},
		syntax: cLike,
	},
	{
		extensions: js.MustRegexp(`\.groovy$`, ""),
		markers: []marker{
			{pattern: jvmTestAnnotation, extent: braceExtent},
			{pattern: testSuiteClass, extent: braceExtent},
		},
		syntax: syntax{quotedStrings: true},
	},
	{
		extensions: js.MustRegexp(`\.(cs|vb)$`, ""),
		markers: []marker{{
			pattern: js.MustRegexp(`^\s*\[\s*([\w]+\.)*(Fact|Theory|Test|TestMethod|DataTestMethod|TestCase|TestCaseSource|TestFixture|TestClass)\b`, ""),
			extent:  braceExtent,
		}},
		syntax: cLike,
	},
	{
		extensions: js.MustRegexp(`\.swift$`, ""),
		markers: []marker{
			{pattern: js.MustRegexp(`^\s*@(Test|Suite)\b`, ""), extent: braceExtent},
			{pattern: testSuiteClass, extent: braceExtent},
		},
		syntax: cLike,
	},
	{
		extensions: js.MustRegexp(`\.(c|cc|cpp|cxx|c\+\+|h|hh|hpp|hxx|m|mm)$`, ""),
		markers: []marker{
			{
				pattern: js.MustRegexp(`^\s*(TEST|TEST_F|TEST_P|TYPED_TEST|TYPED_TEST_P|TEST_CASE|TEST_CASE_METHOD|TEST_CASE_FIXTURE|TEST_CASE_TEMPLATE|SCENARIO|DOCTEST_TEST_CASE|BOOST_AUTO_TEST_CASE|BOOST_FIXTURE_TEST_CASE|BOOST_AUTO_TEST_SUITE)\s*\(`, ""),
				extent:  braceExtent,
			},
			{pattern: js.MustRegexp(`^\s*-\s*\(void\)\s*test\w*`, ""), extent: braceExtent},
		},
		syntax: cLike,
	},
	{
		extensions: js.MustRegexp(`\.exs?$`, ""),
		markers:    []marker{{pattern: js.MustRegexp(`^\s*iex(\(\d+\))?>`, ""), extent: doctestExtent}},
		syntax:     cLike,
	},
	{
		extensions: js.MustRegexp(`\.mli?$`, ""),
		markers:    []marker{{pattern: js.MustRegexp(`^let%(test|test_unit|expect_test|test_module)\b`, ""), extent: toplevelExtent}},
		syntax:     cLike,
	},
	{
		extensions: js.MustRegexp(`\.l?hs$`, ""),
		markers:    []marker{{pattern: js.MustRegexp(`^\s*--\s*(>>>|prop>)`, ""), extent: doctestExtent}},
		syntax:     cLike,
	},
	{
		extensions: js.MustRegexp(`\.(clj|cljs|cljc|rkt|scm|lisp|el)$`, ""),
		markers:    []marker{{pattern: js.MustRegexp(`\((deftest|with-test|module\+\s+test|ert-deftest)\b`, ""), extent: callExtent}},
		syntax:     syntax{lisp: true},
	},
}

// MayHoldTests reports whether a file is in a language whose test code Milo can find inside it by markers.
func MayHoldTests(path string) bool {
	return slices.ContainsFunc(families, func(f family) bool { return f.extensions.Test(path) })
}

// startsWith reports whether units hold prefix at at, as String#startsWith(prefix, at) does.
func startsWith(units []uint16, at int, prefix string) bool {
	if at < 0 || at+len(prefix) > len(units) {
		return false
	}
	for i := 0; i < len(prefix); i++ {
		if units[at+i] != uint16(prefix[i]) {
			return false
		}
	}
	return true
}

func isWordUnit(u uint16) bool {
	return u == '_' || u >= '0' && u <= '9' || u >= 'a' && u <= 'z' || u >= 'A' && u <= 'Z'
}

func isHexUnit(u uint16) bool {
	return u >= '0' && u <= '9' || u >= 'a' && u <= 'f' || u >= 'A' && u <= 'F'
}

func isTerminatorUnit(u uint16) bool { return u == '\n' || u == '\r' || u == 0x2028 || u == 0x2029 }

// charLiteral is the length of the character literal /^'(\\(u\{[0-9a-fA-F]+\}|x[0-9a-fA-F]{2}|.)|[^\\'])'/
// matches at at, or 0.
func charLiteral(units []uint16, at int) int {
	unit := func(i int) (uint16, bool) {
		if i < len(units) {
			return units[i], true
		}
		return 0, false
	}
	closes := func(i int) bool { u, ok := unit(i); return ok && u == '\'' }
	first, ok := unit(at + 1)
	if !ok {
		return 0
	}
	if first != '\\' {
		if first != '\'' && closes(at+2) {
			return 3
		}
		return 0
	}
	escape := at + 2
	if u, ok := unit(escape); ok && u == 'u' {
		if b, ok := unit(escape + 1); ok && b == '{' {
			end := escape + 2
			for end < len(units) && isHexUnit(units[end]) {
				end++
			}
			if end > escape+2 {
				if c, ok := unit(end); ok && c == '}' && closes(end+1) {
					return end + 2 - at
				}
			}
		}
	}
	if u, ok := unit(escape); ok && u == 'x' {
		a, okA := unit(escape + 1)
		b, okB := unit(escape + 2)
		if okA && okB && isHexUnit(a) && isHexUnit(b) && closes(escape+3) {
			return escape + 4 - at
		}
	}
	if u, ok := unit(escape); ok && !isTerminatorUnit(u) && closes(escape+1) {
		return escape + 2 - at
	}
	return 0
}

// rawString is the hashes of a Rust raw string opening /^b?r(#*)"/ at at, and its length; -1 without one.
func rawString(units []uint16, at int) (int, int) {
	i := at
	if i < len(units) && units[i] == 'b' {
		i++
	}
	if i >= len(units) || units[i] != 'r' {
		return -1, 0
	}
	i++
	hashes := 0
	for i < len(units) && units[i] == '#' {
		hashes++
		i++
	}
	if i >= len(units) || units[i] != '"' {
		return -1, 0
	}
	return hashes, i + 1 - at
}

// blockEnd finds the closing delimiter of the block that starts at line and column (in UTF-16 units),
// skipping strings, character literals and comments. For `{` it first looks for the opening brace and ends at
// a `;` met outside brackets before one. It returns the index of the line that closes the block, or the last
// line when it is not closed.
func blockEnd(text [][]uint16, line, column int, open uint16, syntax syntax) int {
	closing := uint16('}')
	if open == '(' {
		closing = ')'
	}
	depth := 0
	opened := open == '('
	if opened {
		depth = 1
	}
	brackets := 0
	block := false
	// The open string: its closing quote, `"""`, `@"` for a verbatim string, or `r` and hashes for a raw string.
	inString := false
	quote := uint16(0)
	triple, verbatim := false, false
	raw := -1
	for index := line; index < len(text); index++ {
		units := text[index]
		at := 0
		if index == line {
			at = column
		}
		for ; at < len(units); at++ {
			char := units[at]
			if block {
				if startsWith(units, at, "*/") {
					block = false
					at++
				}
				continue
			}
			if inString {
				if char == '\\' && raw < 0 && !verbatim {
					at++
				} else if (triple && startsWith(units, at, `"""`)) || (!triple && char == quote) {
					if raw >= 0 {
						closed := at+1+raw <= len(units)
						for i := 0; closed && i < raw; i++ {
							closed = units[at+1+i] == '#'
						}
						if !closed {
							continue
						}
						at += raw
					}
					if triple {
						at += 2
					}
					inString, triple, verbatim, raw = false, false, false, -1
				}
				continue
			}
			if syntax.lisp {
				if char == ';' {
					break
				}
			} else if startsWith(units, at, "//") {
				break
			}
			if !syntax.lisp && startsWith(units, at, "/*") {
				block = true
				at++
				continue
			}
			if startsWith(units, at, `"""`) {
				inString, triple, quote = true, true, '"'
				at += 2
				continue
			}
			if syntax.rawStrings && (char == 'r' || char == 'b') && (at == 0 || !isWordUnit(units[at-1])) {
				if hashes, length := rawString(units, at); hashes >= 0 {
					inString, quote, raw = true, '"', hashes
					at += length - 1
					continue
				}
			}
			if char == '@' && at+1 < len(units) && units[at+1] == '"' {
				inString, quote, verbatim = true, '"', true
				at++
				continue
			}
			if char == '"' || char == '`' {
				inString, quote = true, char
				continue
			}
			if char == '\'' {
				if syntax.quotedStrings {
					inString, quote = true, '\''
					continue
				}
				// A character literal; a lone quote is a Rust lifetime or a Lisp quote and is skipped.
				if length := charLiteral(units, at); length > 0 {
					at += length - 1
				}
				continue
			}
			if !opened {
				switch char {
				case '(', '[':
					brackets++
				case ')', ']':
					brackets--
				case ';':
					if brackets <= 0 {
						return index
					}
				case '{':
					opened = true
					depth = 1
				}
				continue
			}
			if char == open {
				depth++
			} else if char == closing {
				depth--
				if depth == 0 {
					return index
				}
			}
		}
	}
	return len(text) - 1
}

// leadingSpace is the length in UTF-16 units of the white space a line starts with, as /^\s*/ reads it.
func leadingSpace(line string) int {
	n := 0
	for _, r := range line {
		if !jsjson.IsSpace(r) {
			break
		}
		n++
	}
	return n
}

// indentEnd is the last line of an indented block that starts at line: blank lines and deeper-indented lines
// continue it.
func indentEnd(text []string, line int) int {
	indent := leadingSpace(text[line])
	end := line
	for index := line + 1; index < len(text); index++ {
		if jsjson.Trim(text[index]) == "" {
			continue
		}
		if leadingSpace(text[index]) <= indent {
			break
		}
		end = index
	}
	return end
}

var (
	commentDoctest = js.MustRegexp(`^\s*--`, "")
	commentText    = js.MustRegexp(`^\s*--\s*\S`, "")
	docstringEnd   = js.MustRegexp(`^\s*("""|''')`, "")
	topLevel       = js.MustRegexp(`^[^\s)\]}|]`, "")
	rustFenceLine  = js.MustRegexp("^\\s*\\/\\/[/!]\\s*```", "")
	rustDocLine    = js.MustRegexp(`^\s*\/\/[/!]`, "")
	fenceWords     = js.MustRegexp(`[\s,]+`, "")
)

// rustFence are the fence words of a Rust documentation code block that rustdoc compiles or runs as a test.
var rustFence = map[string]bool{
	"rust": true, "should_panic": true, "no_run": true, "compile_fail": true, "ignore": true,
	"edition2015": true, "edition2018": true, "edition2021": true, "edition2024": true,
}

// TestLines are the lines of test code in a file of path with content, trimmed and without blank lines, in
// file order; none for a language Milo finds no tests in by markers. Attribute, annotation and decorator lines
// directly above a marked test belong to it.
func TestLines(path, content string) []string {
	var matched []family
	for _, f := range families {
		if f.extensions.Test(path) {
			matched = append(matched, f)
		}
	}
	if len(matched) == 0 {
		return []string{}
	}
	text := lines(content)
	units := make([][]uint16, len(text))
	for i, line := range text {
		units[i] = jsjson.ToUTF16(line)
	}
	marked := map[int]bool{}
	mark := func(from, to int) {
		start := from
		for start > 0 && attribute.Test(text[start-1]) {
			start--
		}
		for index := start; index <= to; index++ {
			marked[index] = true
		}
	}
	for _, f := range matched {
		for _, m := range f.markers {
			for index := 0; index < len(text); index++ {
				line := text[index]
				match := m.pattern.Exec(line)
				if match == nil || (m.accepts != nil && !m.accepts(line)) {
					continue
				}
				switch m.extent {
				case braceExtent:
					mark(index, blockEnd(units, index, utf16Index(line, match[0]), '{', f.syntax))
				case callExtent:
					paren := match[0] + strings.LastIndexByte(line[match[0]:match[1]], '(')
					mark(index, blockEnd(units, index, utf16Index(line, paren)+1, '(', f.syntax))
				case restExtent:
					mark(index, len(text)-1)
				case indentExtent:
					mark(index, indentEnd(text, index))
				case doctestExtent:
					// Input and expected output run to a blank line, a line indented less than the prompt or
					// the end of the docstring; a doctest in comments, to the comment's end.
					comment := commentDoctest.Test(line)
					indent := leadingSpace(line)
					end := index
					for end+1 < len(text) {
						next := text[end+1]
						if comment {
							if !commentText.Test(next) {
								break
							}
						} else if jsjson.Trim(next) == "" || leadingSpace(next) < indent || docstringEnd.Test(next) {
							break
						}
						end++
					}
					for at := index; at <= end; at++ {
						marked[at] = true
					}
				case toplevelExtent:
					end := index
					for end+1 < len(text) && !topLevel.Test(text[end+1]) {
						end++
					}
					mark(index, end)
				case fenceExtent:
					// A documentation fence: the block between this fence and the next one of the same
					// comment, or the comment's end when it does not close.
					info := jsjson.Trim(rustFenceLine.ReplaceFirst(line, ""))
					end := index + 1
					for end < len(text) && rustDocLine.Test(text[end]) && !rustFenceLine.Test(text[end]) {
						end++
					}
					if end >= len(text) || !rustFenceLine.Test(text[end]) {
						end--
					}
					rust := info == "" || !slices.ContainsFunc(fenceWords.Split(info), func(word string) bool {
						return !rustFence[word]
					})
					if rust {
						for at := index; at <= end; at++ {
							marked[at] = true
						}
					}
					index = end
				}
			}
		}
	}
	indices := make([]int, 0, len(marked))
	for index := range marked {
		indices = append(indices, index)
	}
	slices.Sort(indices)
	found := []string{}
	for _, index := range indices {
		if line := jsjson.Trim(text[index]); line != "" {
			found = append(found, line)
		}
	}
	return found
}
