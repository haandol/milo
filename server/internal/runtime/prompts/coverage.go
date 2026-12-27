package prompts

import (
	"slices"
	"strings"

	"github.com/haandol/milo/server/internal/contract/runtime"
)

// previousBaseline is the earlier baseline candidate as a prompt carries it: its coverage grouped as an answer
// may give it, since a row for every tracked file repeats the whole file list. nil without one, and for one
// that analyzed no file and proposed nothing: a run's own record of its files before their analysis is one, and
// there is no work in it to continue.
func previousBaseline(input *runtime.RuntimeWorkInput) any {
	previous, ok := input.PreviousBaseline.Get()
	if !ok || len(previous.Changes) == 0 && len(previous.Conflicts) == 0 &&
		!slices.ContainsFunc(previous.Coverage, func(entry runtime.RuntimeWorkInputPreviousBaselineCoverage) bool {
			return entry.Status == runtime.Analyzed
		}) {
		return nil
	}
	return object{
		{"coverage", groupCoverage(previous.Coverage)},
		{"conflicts", orEmpty(previous.Conflicts)},
		{"summary", previous.Summary},
		{"changes", orEmpty(previous.Changes)},
	}
}

// coverageGroup is a coverage entry of a file, or of a directory followed by /**.
type coverageGroup struct {
	Path   string                  `json:"path"`
	Status runtime.ECoverageStatus `json:"status"`
	Reason string                  `json:"reason"`
}

// groupCoverage gives one entry to each topmost directory whose files all have the same status and reason, and
// to each remaining file its own, in the order of their first files.
func groupCoverage(coverage []runtime.RuntimeWorkInputPreviousBaselineCoverage) []coverageGroup {
	type verdict struct {
		status runtime.ECoverageStatus
		reason string
	}
	type directory struct {
		verdict verdict
		mixed   bool
	}
	directories := map[string]*directory{}
	for _, entry := range coverage {
		found := verdict{entry.Status, entry.Reason}
		for i, r := range entry.Path {
			if r != '/' {
				continue
			}
			if known, ok := directories[entry.Path[:i]]; !ok {
				directories[entry.Path[:i]] = &directory{verdict: found}
			} else if known.verdict != found {
				known.mixed = true
			}
		}
	}
	groups, written := []coverageGroup{}, map[string]bool{}
	for _, entry := range coverage {
		path := entry.Path
		for i := strings.IndexByte(path, '/'); i >= 0; {
			if !directories[path[:i]].mixed {
				path = path[:i] + "/**"
				break
			}
			next := strings.IndexByte(path[i+1:], '/')
			if next < 0 {
				break
			}
			i += next + 1
		}
		if !written[path] {
			written[path] = true
			groups = append(groups, coverageGroup{Path: path, Status: entry.Status, Reason: entry.Reason})
		}
	}
	return groups
}
