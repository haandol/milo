package evaluationfiles

import (
	"errors"
	"fmt"
	"io"
	"io/fs"
	"os"
	"regexp"
	"slices"
	"strings"

	"github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
)

// UITestDirectory is where the probe writer puts its UI tests, one file per scenario. The files are review
// evidence the runner reads back and removes before the judge starts; they never decide a scenario.
const UITestDirectory = domain.EvaluationDirectory + "ui"

// The bounds of an evaluation's UI test files: the UTF-8 bytes of one file and of the files read together, the
// refusals one evaluation reports and the UTF-16 code units of a refused file's path, as the contract bounds them.
const (
	uiTestFileBytes  = 50_000
	uiTestBytes      = 100_000
	uiRefusalsMax    = 20
	uiRefusedFileMax = 100
)

// uiTestName is the name of a UI test file: lowercase letters, digits, `.`, `_` and `-`, ending in `.json`.
var uiTestName = regexp.MustCompile(`^[a-z0-9][a-z0-9._-]{0,63}\.json$`)

// UIRefusal is a UI test file the runner did not take, with the reason the contract names.
type UIRefusal = runtime.RuntimeWorkResultUIReportRefused

// ReadUITests reads the UI tests the probe writer left in UITestDirectory of the workspace at workspacePath, in
// file name order, and never fails: whatever it cannot take is a refusal, so a UI test file never makes an
// evaluation invalid. It reads only regular files directly in the directory and never leaves the workspace; a
// directory that is not one, or that a symbolic link stands for, is one unsafe_path refusal of the directory.
// A file that is one of probeFiles, or a directory that holds one, belongs to a probe and is refused unread as
// probe_file. A file is unsafe_path when it is not a regular file or its name is not a UI test name; past the
// first five files read, or over 50,000 bytes alone or 100,000 together, it is over_limit; one that is not a
// contract UI test is malformed. A test is refused when its scenario is not among scenarios, when an earlier
// file already holds a test of the scenario, when it or a fill value names an account outside accounts, when it
// names an account and no sign-in is declared (login false), or when it takes more than three screenshots.
// At most twenty refusals are kept, the first in file name order.
func ReadUITests(
	workspacePath string,
	scenarios, accounts []string,
	login bool,
	probeFiles []string,
) ([]runtime.UITest, []UIRefusal) {
	r := uiReading{tests: []runtime.UITest{}, refused: []UIRefusal{}}
	root, err := os.OpenRoot(workspacePath)
	if err != nil {
		r.refuse(UITestDirectory, nil, runtime.UnsafePath)
		return r.tests, r.refused
	}
	defer root.Close()
	directory, entries, ok := r.directory(root)
	if !ok {
		return r.tests, r.refused
	}
	defer directory.Close()
	reads, total := 0, 0
	for _, entry := range entries {
		name := entry.Name()
		file := UITestDirectory + "/" + name
		switch {
		case ownsProbeFile(file, probeFiles):
			r.refuse(file, nil, runtime.ProbeFile)
			continue
		case !uiTestName.MatchString(name) || !entry.Type().IsRegular():
			r.refuse(file, nil, runtime.UnsafePath)
			continue
		case reads == runtime.UITestsMax:
			r.refuse(file, nil, runtime.OverLimit)
			continue
		}
		reads++
		raw, err := readUITestFile(directory, name)
		switch {
		case errors.Is(err, errUITestFileSize):
			r.refuse(file, nil, runtime.OverLimit)
			continue
		case err != nil:
			r.refuse(file, nil, runtime.UnsafePath)
			continue
		case total+len(raw) > uiTestBytes:
			r.refuse(file, nil, runtime.OverLimit)
			continue
		}
		total += len(raw)
		var test runtime.UITest
		if runtime.Decode("uiTest", []byte(jsjson.DecodeUTF8(raw)), &test) != nil {
			r.refuse(file, nil, runtime.Malformed)
			continue
		}
		if reason, refused := r.judge(test, scenarios, accounts, login); refused {
			scenario := test.ScenarioID
			r.refuse(file, &scenario, reason)
			continue
		}
		r.tests = append(r.tests, test)
	}
	return r.tests, r.refused
}

// uiReading is what ReadUITests has taken and refused so far.
type uiReading struct {
	tests   []runtime.UITest
	refused []UIRefusal
}

// refuse keeps a refusal while fewer than twenty are kept, with the file's path bounded and free of control
// characters, since a refused file's name is the writer's own text.
func (r *uiReading) refuse(file string, scenario *string, reason runtime.RuntimeWorkResultUIReportRefusedReason) {
	if len(r.refused) == uiRefusalsMax {
		return
	}
	r.refused = append(r.refused, UIRefusal{File: refusedFile(file), ScenarioID: scenario, Reason: reason})
}

// directory opens UITestDirectory inside root and lists its entries in name order. A missing directory holds
// no tests; one that is not a directory, or that a symbolic link stands for, is refused.
func (r *uiReading) directory(root *os.Root) (*os.Root, []fs.DirEntry, bool) {
	for _, path := range []string{strings.TrimSuffix(domain.EvaluationDirectory, "/"), UITestDirectory} {
		info, err := root.Lstat(path)
		if errors.Is(err, fs.ErrNotExist) {
			return nil, nil, false
		}
		if err != nil || !info.IsDir() {
			r.refuse(UITestDirectory, nil, runtime.UnsafePath)
			return nil, nil, false
		}
	}
	directory, err := root.OpenRoot(UITestDirectory)
	if err != nil {
		r.refuse(UITestDirectory, nil, runtime.UnsafePath)
		return nil, nil, false
	}
	entries, err := fs.ReadDir(directory.FS(), ".")
	if err != nil {
		directory.Close()
		r.refuse(UITestDirectory, nil, runtime.UnsafePath)
		return nil, nil, false
	}
	return directory, entries, true
}

// judge is the reason a contract UI test is refused, if it is.
func (r *uiReading) judge(
	test runtime.UITest,
	scenarios, accounts []string,
	login bool,
) (runtime.RuntimeWorkResultUIReportRefusedReason, bool) {
	if !slices.Contains(scenarios, test.ScenarioID) {
		return runtime.UnknownScenario, true
	}
	if slices.ContainsFunc(r.tests, func(taken runtime.UITest) bool { return taken.ScenarioID == test.ScenarioID }) {
		return runtime.Duplicate, true
	}
	named := []string{}
	if test.Account != nil {
		named = append(named, *test.Account)
	}
	shots := 0
	for _, step := range test.Steps {
		if step.Value != nil && step.Value.From == runtime.Account && step.Value.Account != nil {
			named = append(named, *step.Value.Account)
		}
		if step.Action == runtime.Screenshot {
			shots++
		}
	}
	for _, name := range named {
		if !slices.Contains(accounts, name) {
			return runtime.UnknownAccount, true
		}
	}
	if test.Account != nil && !login {
		return runtime.NoLogin, true
	}
	if shots > runtime.UITestShotsMax {
		return runtime.TooManyScreenshots, true
	}
	return "", false
}

// ownsProbeFile reports whether file is one of the probe files, or a directory that holds one.
func ownsProbeFile(file string, probeFiles []string) bool {
	return slices.ContainsFunc(probeFiles, func(probe string) bool {
		return probe == file || strings.HasPrefix(probe, file+"/")
	})
}

var errUITestFileSize = errors.New("the UI test file is over its size limit")

// readUITestFile reads a regular file of the directory, at most one byte past its size limit; a file that is no
// longer the regular file the directory listed is an error.
func readUITestFile(directory *os.Root, name string) ([]byte, error) {
	listed, err := directory.Lstat(name)
	if err != nil || !listed.Mode().IsRegular() {
		return nil, fmt.Errorf("the UI test file is not a regular file")
	}
	file, err := directory.Open(name)
	if err != nil {
		return nil, err
	}
	defer file.Close()
	opened, err := file.Stat()
	if err != nil || !os.SameFile(listed, opened) {
		return nil, fmt.Errorf("the UI test file changed")
	}
	raw, err := io.ReadAll(io.LimitReader(file, uiTestFileBytes+1))
	if err != nil {
		return nil, err
	}
	if len(raw) > uiTestFileBytes {
		return nil, errUITestFileSize
	}
	return raw, nil
}

// refusedFile is a refused file's path as a report carries it: valid UTF-8 with each control character
// replaced, cut to the contract's 100 UTF-16 code units.
func refusedFile(path string) string {
	var b strings.Builder
	units := 0
	for _, r := range strings.ToValidUTF8(path, "\uFFFD") {
		if r < 0x20 || r == 0x7f {
			r = '\uFFFD'
		}
		width := 1
		if r > 0xffff {
			width = 2
		}
		if units+width > uiRefusedFileMax {
			break
		}
		units += width
		b.WriteRune(r)
	}
	return b.String()
}

// RemoveUITests removes the UI test files from the workspace at workspacePath before the judge sees it: every
// file or symbolic link directly in UITestDirectory that keep does not name, and the directory itself once it is
// empty. A symbolic link that stands for the directory is removed itself, never what it names, unless it holds a
// kept file. Subdirectories, the probe files in keep, and everything outside the directory stay; nothing outside
// the workspace is reached. A workspace without the directory has nothing to remove.
func RemoveUITests(workspacePath string, keep []string) error {
	root, err := os.OpenRoot(workspacePath)
	if err != nil {
		return fmt.Errorf("remove the UI test files: %w", err)
	}
	defer root.Close()
	parent, err := root.Lstat(strings.TrimSuffix(domain.EvaluationDirectory, "/"))
	if errors.Is(err, fs.ErrNotExist) {
		return nil
	}
	if err != nil {
		return fmt.Errorf("remove the UI test files: %w", err)
	}
	if !parent.IsDir() {
		// The directory the link or file stands in for is not the evaluation directory, so nothing in it is a
		// UI test file.
		return nil
	}
	info, err := root.Lstat(UITestDirectory)
	if errors.Is(err, fs.ErrNotExist) {
		return nil
	}
	if err != nil {
		return fmt.Errorf("remove the UI test files: %w", err)
	}
	if info.Mode()&fs.ModeSymlink != 0 {
		if ownsProbeFile(UITestDirectory, keep) {
			return nil
		}
		if err := root.Remove(UITestDirectory); err != nil {
			return fmt.Errorf("remove the UI test files: %w", err)
		}
		return nil
	}
	if !info.IsDir() {
		return nil
	}
	directory, err := root.OpenRoot(UITestDirectory)
	if err != nil {
		return fmt.Errorf("remove the UI test files: %w", err)
	}
	defer directory.Close()
	entries, err := fs.ReadDir(directory.FS(), ".")
	if err != nil {
		return fmt.Errorf("remove the UI test files: %w", err)
	}
	remaining := 0
	for _, entry := range entries {
		if entry.IsDir() || slices.Contains(keep, UITestDirectory+"/"+entry.Name()) {
			remaining++
			continue
		}
		if err := directory.Remove(entry.Name()); err != nil && !errors.Is(err, fs.ErrNotExist) {
			return fmt.Errorf("remove the UI test files: %w", err)
		}
	}
	if remaining == 0 {
		if err := root.Remove(UITestDirectory); err != nil && !errors.Is(err, fs.ErrNotExist) {
			return fmt.Errorf("remove the UI test files: %w", err)
		}
	}
	return nil
}
