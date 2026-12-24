package reviewdomain

import (
	"encoding/json"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"testing"
)

// fixture reads a testdata file of the recorded TypeScript behavior (testdata/regions.json and the others).
func fixture(t *testing.T, name string, out any) {
	t.Helper()
	raw, err := os.ReadFile(filepath.Join("testdata", name))
	if err != nil {
		t.Fatal(err)
	}
	if err := json.Unmarshal(raw, out); err != nil {
		t.Fatal(err)
	}
}

type regionFixture struct {
	MayHoldTests []struct {
		Path  string `json:"path"`
		Holds bool   `json:"holds"`
	} `json:"mayHoldTests"`
	TestLines []struct {
		Name    string   `json:"name"`
		Path    string   `json:"path"`
		Content string   `json:"content"`
		Lines   []string `json:"lines"`
	} `json:"testLines"`
}

func regionCases(t *testing.T) regionFixture {
	var f regionFixture
	fixture(t, "regions.json", &f)
	return f
}

// The languages and files whose test code Milo finds by markers, as the TypeScript names them.
func TestMayHoldTestsAsTypeScript(t *testing.T) {
	for _, item := range regionCases(t).MayHoldTests {
		if got := MayHoldTests(item.Path); got != item.Holds {
			t.Errorf("%s: MayHoldTests = %v, want %v", item.Path, got, item.Holds)
		}
	}
}

// Every recorded file's test lines are the TypeScript's, line for line.
func TestTestLinesAsTypeScript(t *testing.T) {
	for _, item := range regionCases(t).TestLines {
		t.Run(item.Name, func(t *testing.T) {
			if got := TestLines(item.Path, item.Content); !slices.Equal(got, item.Lines) {
				t.Errorf("TestLines(%s) =\n%q\nwant\n%q", item.Path, got, item.Lines)
			}
		})
	}
}

// tests/review-tier-rules.test.ts "tests no path rule names, found by their language markers": the test line of
// every sample is test code and the code it tests is not, so deleting the test line changes the test lines and
// rewriting the tested code leaves them as they are.
func TestFindsTestCodeByLanguageMarkers(t *testing.T) {
	type sample struct{ path, source, line, code string }
	var samples []sample
	cases := regionCases(t).TestLines
	for _, item := range cases {
		if path, ok := strings.CutSuffix(item.Name, " source"); ok {
			samples = append(samples, sample{path: path, source: item.Content})
		}
	}
	if len(samples) != 18 {
		t.Fatalf("recorded %d samples, want the 18 of the TypeScript test", len(samples))
	}
	for _, s := range samples {
		t.Run(s.path, func(t *testing.T) {
			lines := TestLines(s.path, s.source)
			if len(lines) == 0 {
				t.Fatal("no test code found")
			}
			var removed, edited []string
			for _, item := range cases {
				switch item.Name {
				case s.path + " without the test line":
					removed = TestLines(item.Path, item.Content)
				case s.path + " with the tested code edited":
					edited = TestLines(item.Path, item.Content)
				}
			}
			if slices.Equal(removed, lines) {
				t.Error("deleting a line of the test code left the test lines unchanged")
			}
			if !slices.Equal(edited, lines) {
				t.Errorf("rewriting the tested code changed the test lines: %q", edited)
			}
		})
	}
}

const testedCrate = "pub fn total() -> u32 { 42 }\n\n#[cfg(test)]\nmod tests {\n    use super::*;\n\n    #[test]\n    fn totals() {\n        let expected = 42;\n        assert_eq!(total(), expected);\n    }\n}\n"

// "reads a removed test module as weakening no review clears, and an added test as none".
func TestARemovedTestModuleLeavesNoTestCodeAndAnAddedTestKeepsTheOld(t *testing.T) {
	if got := TestLines("src/lib.rs", "pub fn total() -> u32 { 42 }\n"); len(got) != 0 {
		t.Errorf("a file without its test module has test lines %q", got)
	}
	before := TestLines("src/lib.rs", testedCrate)
	grown := TestLines("src/lib.rs", strings.Replace(testedCrate, "    }\n}\n",
		"    }\n\n    #[test]\n    fn rounds() {\n        assert_eq!(total() % 2, 0);\n    }\n}\n", 1))
	for _, line := range before {
		if !slices.Contains(grown, line) {
			t.Errorf("an added test dropped the test line %q", line)
		}
	}
	if !slices.Contains(grown, "assert_eq!(total() % 2, 0);") {
		t.Error("the added test is not test code")
	}
}

// "keeps test code whole across braces in strings, characters and comments, and leaves cfg(not(test)) code out".
func TestKeepsTestCodeWholeAcrossDelimitersInStringsAndComments(t *testing.T) {
	source := strings.Join([]string{
		"pub fn total() -> u32 { 42 }",
		"#[cfg(not(test))]",
		`pub fn label() -> &'static str { "total" }`,
		"#[cfg(test)]",
		"mod tests {",
		"    // a closing brace in a comment: }",
		"    #[test]",
		"    fn formats() {",
		"        let brace = '}';",
		`        let raw = r#"}}"#;`,
		`        assert_eq!(format!("{}", brace), "}");`,
		"        assert_eq!(raw.len(), 2);",
		"    }",
		"}",
		"",
	}, "\n")
	lines := TestLines("src/lib.rs", source)
	if !slices.Contains(lines, "assert_eq!(raw.len(), 2);") {
		t.Errorf("the assertion after the delimiters is not test code: %q", lines)
	}
	if slices.Contains(lines, `pub fn label() -> &'static str { "total" }`) {
		t.Error("cfg(not(test)) code is test code")
	}
}

// "presumes an updated inline snapshot literal weakening, in a test file or any other".
func TestInlineSnapshotLiteralsAreTestCode(t *testing.T) {
	call := func(value string) string {
		return "export const answer = 42\nexport function checkTotal(value: string) {\n  check(value).toMatchInlineSnapshot(`\n    \"Total: " + value + "\"\n  `)\n}\n"
	}
	for _, path := range []string{"src/total.test.tsx", "src/total.ts"} {
		if lines := TestLines(path, call("42")); !slices.Contains(lines, `"Total: 42"`) {
			t.Errorf("%s: the snapshot literal is not test code: %q", path, lines)
		}
	}
}

// A file of no marked language holds no test code Milo finds by markers.
func TestUnmarkedLanguagesHoldNoTestLines(t *testing.T) {
	if got := TestLines("orders/order_test.go", "func TestA(t *testing.T) {}\n"); got == nil || len(got) != 0 {
		t.Errorf("TestLines of a Go file = %#v, want an empty list", got)
	}
}
