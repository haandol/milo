package reviewdomain

import (
	"strings"

	"github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/js"
)

// Assertion matches assertion lines of the common test frameworks: Jest and Vitest matchers, xUnit and NUnit
// `Assert.*`, XCTest and Swift Testing, GoogleTest, testify `require.*`, Kotest and FluentAssertions
// `should*`, minitest `refute*`, Go's `t.Error`/`t.Fatal` and every `assert*` and `expect*` form.
var Assertion = js.MustRegexp(`\b(expect\w*|assert\w*|Assert\w*|should\w*|Should\w*|refute\w*|toBe\w*|toEqual|toStrictEqual|toMatch\w*|toThrow\w*|toHaveBeenCalled\w*|toContain\w*|XCTAssert\w*|XCTFail|XCTUnwrap|EXPECT_[A-Z_]+|ASSERT_[A-Z_]+|require\.[A-Z]\w*|t\.(Error|Fatal|Fail)\w*)\b|#(expect|require)\b`, "")

// AssertionLines counts the assertion lines a unified diff adds (sign '+') or deletes (sign '-'), outside its
// file headers.
func AssertionLines(patch string, sign byte) int {
	mark, header := string(sign), strings.Repeat(string(sign), 3)
	count := 0
	for _, line := range strings.Split(patch, "\n") {
		if strings.HasPrefix(line, mark) && !strings.HasPrefix(line, header) && Assertion.Test(line) {
			count++
		}
	}
	return count
}

// DeletedLines counts the lines a unified diff deletes, outside its file headers.
func DeletedLines(patch string) int { return len(removedLines(patch)) }

// TestCodeChange is how a change alters the test code inside a file no test path names.
type TestCodeChange string

const (
	// TestCodeUnchanged: the test code is unchanged, or there is none.
	TestCodeUnchanged TestCodeChange = ""
	// TestCodeDeleted: the file with its test code is gone.
	TestCodeDeleted TestCodeChange = "deleted"
	// TestCodeAssertions: fewer assertion lines remain.
	TestCodeAssertions TestCodeChange = "assertions"
	// TestCodeChanged: another line of test code is deleted or rewritten.
	TestCodeChanged TestCodeChange = "changed"
	// TestCodeAdded: the test code only grows.
	TestCodeAdded TestCodeChange = "added"
)

// TestCodeChangeOf is how a change alters the test code inside a file no test path names (see TestLines),
// comparing the base version with the head version line for line. A version that could not be read may hold
// test code, so a change that deletes lines from it, or whose diff could not be read either, counts as
// changed.
func TestCodeChangeOf(file *cstore.DiffFile, base, head *SourceSnapshot) TestCodeChange {
	from := file.Path
	if file.PreviousPath != nil {
		from = *file.PreviousPath
	}
	if !MayHoldTests(from) && !MayHoldTests(file.Path) {
		return TestCodeUnchanged
	}
	held := find(base, from)
	if held == nil || held.Kind != runtime.RuntimeSnapshotFileKindText {
		return TestCodeUnchanged
	}
	before := Text(base, from)
	kept := Has(head, file.Path)
	empty := ""
	after := &empty
	if kept {
		after = Text(head, file.Path)
	}
	if before == nil {
		if file.Patch == nil || *file.Patch == "" || DeletedLines(*file.Patch) > 0 {
			return TestCodeChanged
		}
		return TestCodeUnchanged
	}
	was := TestLines(from, *before)
	if after == nil {
		if len(was) > 0 {
			return TestCodeChanged
		}
		return TestCodeUnchanged
	}
	now := TestLines(file.Path, *after)
	if len(was) == 0 {
		if len(now) > 0 {
			return TestCodeAdded
		}
		return TestCodeUnchanged
	}
	if !kept {
		return TestCodeDeleted
	}
	assertions := func(lines []string) int {
		count := 0
		for _, line := range lines {
			if Assertion.Test(line) {
				count++
			}
		}
		return count
	}
	if assertions(now) < assertions(was) {
		return TestCodeAssertions
	}
	remaining := map[string]int{}
	for _, line := range now {
		remaining[line]++
	}
	for _, line := range was {
		if remaining[line] == 0 {
			return TestCodeChanged
		}
		remaining[line]--
	}
	if len(now) > len(was) {
		return TestCodeAdded
	}
	return TestCodeUnchanged
}
