package reviewdomain

import (
	"encoding/json"
	"os"
	"reflect"
	"slices"
	"strings"
	"sync"
	"testing"

	profiledomain "github.com/haandol/milo/server/internal/api/features/profile/domain"
	"github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/jsjson"
)

// recordedFacts is a testdata/facts.<test>.json file: every reviewFacts call the TypeScript test file made, with
// the test that made it, its input and its result, and what the TypeScript YAML and factory definition parsers made
// of the texts those calls parsed: the recorded TypeScript behavior.
type recordedFacts struct {
	Calls []struct {
		Test   string          `json:"test"`
		Input  json.RawMessage `json:"input"`
		Output json.RawMessage `json:"output"`
	} `json:"calls"`
	YAML map[string]struct {
		OK    bool            `json:"ok"`
		Value json.RawMessage `json:"value"`
	} `json:"yaml"`
	Definitions map[string]*struct {
		Definition runtime.FactoryDefinition `json:"definition"`
		Body       string                    `json:"body"`
	} `json:"definitions"`
}

var (
	recordedOnce sync.Once
	recorded     map[string]*recordedFacts
)

func recordings(t *testing.T) map[string]*recordedFacts {
	t.Helper()
	recordedOnce.Do(func() {
		recorded = map[string]*recordedFacts{}
		for _, name := range []string{"review-tier-rules", "ci-repair"} {
			raw, err := os.ReadFile("testdata/facts." + name + ".json")
			if err != nil {
				panic(err)
			}
			var file recordedFacts
			if err := json.Unmarshal(raw, &file); err != nil {
				panic(err)
			}
			recorded[name] = &file
		}
	})
	return recorded
}

// recordedReaders answer the parses the TypeScript recorded; a text it never parsed fails the test.
func recordedReaders(t *testing.T, file *recordedFacts) Readers {
	return Readers{
		YAML: func(content string) (any, bool) {
			parsed, ok := file.YAML[content]
			if !ok {
				t.Fatalf("no recorded YAML parse of %q", content)
			}
			if !parsed.OK {
				return nil, false
			}
			if len(parsed.Value) == 0 {
				return nil, true
			}
			value, err := jsjson.ParseBytes(parsed.Value)
			if err != nil {
				t.Fatal(err)
			}
			return value, true
		},
		Definition: func(content string) (runtime.FactoryDefinition, bool) {
			parsed, ok := file.Definitions[content]
			if !ok {
				t.Fatalf("no recorded definition parse of %q", content)
			}
			if parsed == nil {
				return runtime.FactoryDefinition{}, false
			}
			return parsed.Definition, true
		},
	}
}

// canonicalJSON is JSON with every object's keys sorted, so two encodings of the same value compare equal.
func canonicalJSON(t *testing.T, raw []byte) string {
	t.Helper()
	value, err := jsjson.ParseBytes(raw)
	if err != nil {
		t.Fatal(err)
	}
	return profiledomain.Canonical(value)
}

// replay runs every recorded call of the TypeScript tests whose name satisfies match, checks that each gives
// the TypeScript's facts, and returns the facts by test name in call order.
func replay(t *testing.T, file string, match func(name string) bool) map[string][]cstore.TierFacts {
	t.Helper()
	recording := recordings(t)[file]
	found := map[string][]cstore.TierFacts{}
	for _, call := range recording.Calls {
		if !match(call.Test) {
			continue
		}
		var input FactInput
		if err := json.Unmarshal(call.Input, &input); err != nil {
			t.Fatalf("%s: %v", call.Test, err)
		}
		facts := ReviewFacts(&input, recordedReaders(t, recording))
		raw, err := json.Marshal(facts)
		if err != nil {
			t.Fatal(err)
		}
		if got, want := canonicalJSON(t, raw), canonicalJSON(t, call.Output); got != want {
			t.Errorf("%s:\n got %s\nwant %s", call.Test, got, want)
		}
		found[call.Test] = append(found[call.Test], facts)
	}
	if len(found) == 0 {
		t.Fatal("no recorded call matches")
	}
	return found
}

// factsOf are the facts of the recorded calls of one TypeScript test of tests/review-tier-rules.test.ts.
func factsOf(t *testing.T, name string) []cstore.TierFacts {
	t.Helper()
	return replay(t, "review-tier-rules", func(test string) bool { return test == name })[name]
}

// factsUnder are the facts of every recorded test of tests/review-tier-rules.test.ts whose name starts with
// prefix.
func factsUnder(t *testing.T, prefix string) map[string][]cstore.TierFacts {
	t.Helper()
	return replay(t, "review-tier-rules", func(test string) bool { return strings.HasPrefix(test, prefix) })
}

func equal[T any](t *testing.T, what string, got, want T) {
	t.Helper()
	if !reflect.DeepEqual(got, want) {
		t.Errorf("%s = %#v, want %#v", what, got, want)
	}
}

func dependencies(added []string, unknown ...string) cstore.TierFactsDependencies {
	if added == nil {
		added = []string{}
	}
	if unknown == nil {
		unknown = []string{}
	}
	return cstore.TierFactsDependencies{Added: added, Unknown: unknown}
}

func TestReviewFactsAsTypeScript(t *testing.T) {
	for _, file := range []string{"review-tier-rules", "ci-repair"} {
		replay(t, file, func(string) bool { return true })
	}
}

func TestNamesTheAddedTestFilesAndTheirLines(t *testing.T) {
	facts := factsOf(t, "test files a change adds > names the added test files and their lines, but not changed tests, renamed ones or check configuration")
	equal(t, "addedTests", facts[0].AddedTests, &cstore.TierFactsAddedTests{Paths: []string{"tests/lookup.test.ts"}, Lines: 2})
}

func TestReadsAnEntryAddedToAManifestItCannotCompareAsUnconfirmed(t *testing.T) {
	const prefix = "new external dependencies > reads an entry added to "
	for name, facts := range factsUnder(t, prefix) {
		path := strings.TrimSuffix(strings.TrimPrefix(name, prefix), " it cannot compare as an unconfirmed dependency")
		equal(t, name, facts[0].Dependencies, dependencies(nil, path))
	}
}

func TestReadsADependencyAddedToAComparedManifestAndANewPackagePath(t *testing.T) {
	facts := factsOf(t, "new external dependencies > judges a dependency added to a compared manifest, and a new package path, high whatever the review says")
	equal(t, "added", facts[0].Dependencies, dependencies([]string{"left-pad"}))
	equal(t, "newPaths", facts[1].NewPaths, []string{"packages/b"})
}

func TestReadsAManifestEditThatOnlyRemovesLinesAsNoNewDependency(t *testing.T) {
	facts := factsOf(t, "new external dependencies > reads a manifest edit that only removes lines as no new dependency")
	equal(t, "dependencies", facts[0].Dependencies, dependencies(nil))
}

func TestRequirementsStyleListsAndDependencySources(t *testing.T) {
	const section = "new external dependencies > requirements-style lists and dependency sources > "
	added := map[string]string{
		"dev-requirements.txt": "requests", "test-requirements.txt": "flask-login", "requirements/base.txt": "",
		"requirements/ci/lint.txt": "", "constraints-ci.txt": "",
	}
	for name, facts := range factsUnder(t, section+"reads an entry added to the requirements list ") {
		path := strings.TrimSuffix(strings.TrimPrefix(name, section+"reads an entry added to the requirements list "), " as a new dependency")
		if want := added[path]; want != "" {
			equal(t, name, facts[0].Dependencies, dependencies([]string{want}))
		} else if len(facts[0].Dependencies.Added) != 1 || len(facts[0].Dependencies.Unknown) != 0 {
			t.Errorf("%s: %#v", name, facts[0].Dependencies)
		}
	}
	for name, facts := range factsUnder(t, section+"reads ") {
		if !strings.HasSuffix(name, " as an unconfirmed dependency") {
			continue
		}
		path := strings.SplitN(strings.TrimPrefix(name, section+"reads "), " gaining the line ", 2)[0]
		equal(t, name, facts[0].Dependencies.Unknown, []string{path})
	}
	pins := factsOf(t, section+"reads a new pin of a listed requirement and a removed reference as no new dependency")
	equal(t, "pin", pins[0].Dependencies, dependencies(nil))
	equal(t, "removed", pins[1].Dependencies, dependencies(nil))
	sources := factsOf(t, section+"reads a changed source of a dependency in a compared manifest, or one it cannot parse, as unconfirmed")
	for i, path := range []string{"package.json", "package.json", "package.json", "package.json", "package.json",
		"package.json", "package.json", "composer.json", "go.mod"} {
		equal(t, "source "+path, sources[i].Dependencies.Unknown, []string{path})
	}
	// A version range of a registry dependency is compared as before.
	equal(t, "range", sources[len(sources)-1].Dependencies, dependencies(nil))
	unread := factsOf(t, section+"reads a manifest whose base version it could not read as unconfirmed, not as declaring nothing")
	equal(t, "unread base", unread[0].Dependencies, dependencies(nil, "package.json"))
}

func TestDeclarationsNoManifestNameIdentifies(t *testing.T) {
	const section = "new external dependencies > declarations no manifest name identifies > "
	submodules := factsOf(t, section+"reads an added git submodule as an unconfirmed dependency, and a removed one as none")
	equal(t, "added", submodules[0].Dependencies.Added, []string{})
	equal(t, "added unknown", slices.Sorted(slices.Values(submodules[0].Dependencies.Unknown)), []string{".gitmodules", "vendor/payments-sdk"})
	equal(t, "entry", submodules[1].Dependencies.Unknown, []string{"vendor/payments-sdk"})
	equal(t, "bumped", submodules[2].Dependencies, dependencies(nil))
	equal(t, "moved", submodules[3].Dependencies.Unknown, []string{".gitmodules"})
	equal(t, "removed", submodules[4].Dependencies, dependencies(nil))
	lists := factsOf(t, section+"compares a pip list another list includes by -r or -c, whatever its name")
	equal(t, "included", lists[0].Dependencies, dependencies([]string{"requests"}))
	equal(t, "constrained", lists[1].Dependencies, dependencies([]string{"idna"}))
	equal(t, "deep", lists[2].Dependencies, dependencies(nil, "deps/shared/core.list"))
	gradle := factsOf(t, section+"reads a changed Gradle script plugin, version catalog or buildSrc declaration as unconfirmed")
	for i, path := range []string{"gradle/dependencies.gradle", "gradle/extra.deps", "catalogs/app.toml",
		"gradle/tools.versions.toml", "buildSrc/src/main/kotlin/Deps.kt"} {
		equal(t, path, gradle[i].Dependencies, dependencies(nil, path))
	}
	// A file a copy task reads with `from file(…)` declares no dependency.
	equal(t, "copied", gradle[5].Dependencies, dependencies(nil))
}

func TestExternalCodeAChangeBringsInWithoutADeclarationFile(t *testing.T) {
	const section = "new external dependencies > external code a change brings in without a declaration file > "
	for name, facts := range factsUnder(t, section) {
		switch {
		case strings.Contains(name, " as an unconfirmed dependency of "):
			path := name[strings.LastIndex(name, " of ")+len(" of "):]
			equal(t, name, facts[0].Dependencies, dependencies(nil, path))
		case strings.HasPrefix(name, section+"reads a line added to the module mapping "):
			path := strings.TrimSuffix(strings.TrimPrefix(name, section+"reads a line added to the module mapping "), " as an unconfirmed dependency")
			equal(t, name, facts[0].Dependencies, dependencies(nil, path))
		case strings.HasSuffix(name, " as no dependency"):
			equal(t, name, facts[0].Dependencies, dependencies(nil))
		}
	}
	equal(t, "new file", factsOf(t, section+"reads a new file that brings in external code as an unconfirmed dependency")[0].Dependencies.Unknown, []string{"src/remote.ts"})
	unread := factsOf(t, section+"reads a code file whose versions it could not read as unconfirmed when the change adds lines")
	equal(t, "edit only", unread[2].Dependencies, dependencies(nil))
	equal(t, "deleting", unread[3].Dependencies, dependencies(nil))
	for _, facts := range unread[:2] {
		if len(facts.Dependencies.Unknown) != 1 {
			t.Errorf("unreadable version: %#v", facts.Dependencies)
		}
	}
}

func TestRegisteredDeclarationFormats(t *testing.T) {
	const section = "new external dependencies > registered declaration formats of R, sbt, .NET, CMake, Ruby and Unity > "
	for name, facts := range factsUnder(t, section) {
		if at := strings.LastIndex(name, " as an unconfirmed dependency of "); at >= 0 {
			equal(t, name, facts[0].Dependencies, dependencies(nil, name[at+len(" as an unconfirmed dependency of "):]))
		}
	}
	for _, facts := range factsOf(t, section+"reads a Ruby script that changes outside its bundler/inline block, and a plain script, as no dependency") {
		equal(t, "ruby", facts.Dependencies, dependencies(nil))
	}
}

func TestANewDependencyOutsideTheRegisteredFormats(t *testing.T) {
	const section = "new external dependencies > a new dependency in a format outside the registered list > "
	facts := factsOf(t, section+"is high when the review reports a new dependency, whatever the facts say")
	equal(t, "dependencies", facts[0].Dependencies, dependencies(nil))
	equal(t, "units", facts[0].Similar.Units, []cstore.TierFactsSimilarUnit{{Unit: "업무 경계 orders", Status: cstore.TierFactsSimilarUnitStatusVerified}})
	factsOf(t, section+"is judged by the facts alone when the review reports none or cannot tell")
}

func TestWeakeningChanges(t *testing.T) {
	const section = "weakening changes > "
	const workflow = ".github/workflows/ci.yml"
	evidence := factsOf(t, section+"clears the presumption of a CI change only with review evidence found at the base or the head")
	for i, facts := range evidence {
		if facts.Weakening.EvidenceMatched == nil {
			t.Errorf("evidence %d: no evidenceMatched", i)
		}
	}
	jobs := factsOf(t, section+"reads the removal of a required job by the pipeline jobs, whatever text still names it")
	equal(t, "removed", jobs[0].Weakening.RemovedChecks, []string{workflow + " test"})
	equal(t, "named", jobs[1].Weakening.RemovedChecks, []string{workflow + " test"})
	equal(t, "gitlab", jobs[2].Weakening.RemovedChecks, []string{".gitlab-ci.yml test"})
	equal(t, "kept", jobs[3].Weakening.RemovedChecks, []string{})
	unreadable := factsOf(t, section+"treats a required check it cannot read by jobs as removed when a deleted line names it")
	equal(t, "jenkins", unreadable[0].Weakening.RemovedChecks, []string{"Jenkinsfile test (작업 단위로 판정하지 못함)"})
	equal(t, "untouched", unreadable[1].Weakening.RemovedChecks, []string{})
	assertions := factsOf(t, section+"presumes a test change that deletes an assertion line weakening, whatever the net count")
	equal(t, "decreased", assertions[len(assertions)-1].Weakening.RemovedAssertions, []string{"tests/total.test.ts"})
}

func TestTestWeakeningInEveryLanguage(t *testing.T) {
	const section = "test weakening in every language > "
	for name, facts := range factsUnder(t, section+"reads a deleted line of ") {
		path := strings.TrimSuffix(strings.TrimPrefix(name, section+"reads a deleted line of "), " as weakening whatever its assertion syntax")
		weakening := facts[0].Weakening
		equal(t, name, append(append([]string{}, weakening.RemovedAssertions...), weakening.ChangedAssertions...), []string{path})
	}
	deleted := factsOf(t, section+"reads a deleted test file of each convention, and a test moved out of the test paths, as a deleted test")
	for _, facts := range deleted[:len(deleted)-1] {
		if len(facts.Weakening.DeletedTests) != 1 {
			t.Errorf("deleted test: %#v", facts.Weakening.DeletedTests)
		}
	}
	equal(t, "moved", deleted[len(deleted)-1].Weakening.DeletedTests, []string{"tests/order.test.ts"})
	presumed := factsOf(t, section+"presumes any deleted test line weakening until matched review evidence clears it, and an added test is not")
	added := presumed[len(presumed)-1].Weakening
	equal(t, "added", [][]string{added.DeletedTests, added.RemovedAssertions, added.ChangedAssertions}, [][]string{{}, {}, {}})
}

func TestTestsNoPathRuleNames(t *testing.T) {
	const section = "test weakening in every language > tests no path rule names, found by their language markers > "
	for name, facts := range factsUnder(t, section+"reads a deleted line of the test code in ") {
		path := strings.TrimSuffix(strings.TrimPrefix(name, section+"reads a deleted line of the test code in "), " as weakening, and a change of the code it tests as none")
		removed := facts[0].Weakening
		equal(t, name+" deleted tests", removed.DeletedTests, []string{})
		if !slices.Equal(removed.RemovedAssertions, []string{path}) && !slices.Equal(removed.ChangedAssertions, []string{path}) {
			t.Errorf("%s: %#v", name, removed)
		}
		changed := facts[1].Weakening
		equal(t, name+" code change", [][]string{changed.DeletedTests, changed.RemovedAssertions, changed.ChangedAssertions}, [][]string{{}, {}, {}})
	}
	module := factsOf(t, section+"reads a removed test module as weakening no review clears, and an added test as none")
	equal(t, "module", module[0].Weakening.RemovedAssertions, []string{"src/lib.rs"})
	equal(t, "module deleted", module[0].Weakening.DeletedTests, []string{})
	rewritten := factsOf(t, section+"presumes a rewritten line of test code weakening until matched review evidence clears it")
	equal(t, "rewritten", rewritten[0].Weakening.ChangedAssertions, []string{"src/lib.rs"})
	equal(t, "rewritten removed", rewritten[0].Weakening.RemovedAssertions, []string{})
	moved := factsOf(t, section+"reads a deleted source file that held tests as a deleted test, and one moved with its tests as none")
	equal(t, "deleted", moved[0].Weakening.DeletedTests, []string{"src/lib.rs"})
	unread := factsOf(t, section+"presumes weakening when the base version of a file that may hold tests could not be read")
	equal(t, "unread", unread[0].Weakening.ChangedAssertions, []string{"src/lib.rs"})
	for _, facts := range factsOf(t, section+"reads a rewritten or deleted snapshot file as the test expectation it is") {
		weakening := facts.Weakening
		if len(weakening.ChangedAssertions)+len(weakening.DeletedTests) != 1 {
			t.Errorf("snapshot: %#v", weakening)
		}
	}
	for _, facts := range factsOf(t, section+"presumes an updated inline snapshot literal weakening, in a test file or any other") {
		if len(facts.Weakening.ChangedAssertions) != 1 || len(facts.Weakening.RemovedAssertions) != 0 {
			t.Errorf("inline snapshot: %#v", facts.Weakening)
		}
	}
	whole := factsOf(t, section+"keeps test code whole across braces in strings, characters and comments, and leaves cfg(not(test)) code out")
	equal(t, "removed", whole[0].Weakening.RemovedAssertions, []string{"src/lib.rs"})
}

func TestMilosOwnFactoryDefinition(t *testing.T) {
	const section = "Milo's own factory definition > "
	builtIn := factsOf(t, section+"is a built-in execution-instruction and CI location, so changing it is high under any rubric")
	var categories []cstore.FixedCategory
	for _, fixed := range builtIn[0].Fixed {
		categories = append(categories, fixed.Category)
	}
	if !slices.Contains(categories, cstore.Instructions) || !slices.Contains(categories, cstore.Ci) {
		t.Errorf("fixed categories %v", categories)
	}
	removed := factsOf(t, section+"reads removing a required CI or a registered check from it as weakening no review clears")
	deleted := removed[len(removed)-1].Weakening.RemovedChecks
	if len(deleted) == 0 || !strings.HasPrefix(deleted[0], "MILO.md ") {
		t.Errorf("deleted definition removes %v", deleted)
	}
}

func TestBusinessImportanceFacts(t *testing.T) {
	core := factsOf(t, "perspective judgments > makes business importance high for a core context or rule whatever the review says")
	equal(t, "contexts", core[len(core)-1].Boundaries.Contexts, []string{"payments"})
	terms := factsOf(t, "perspective judgments > keeps business importance unconfirmed for an adopted term of a touched boundary that states none, whatever file it cites")
	for _, facts := range terms[:len(terms)-1] {
		equal(t, "importance", facts.Boundaries.Importance, cstore.ImportanceUnknown)
		equal(t, "unconfirmed", *facts.Boundaries.Unconfirmed, true)
		equal(t, "ontologyReady", facts.OntologyReady, false)
	}
	stated := terms[len(terms)-1].Boundaries
	equal(t, "stated", [2]any{stated.Importance, *stated.Unconfirmed}, [2]any{cstore.ImportanceLow, false})
}

func TestDifferenceFromExistingCode(t *testing.T) {
	const section = "difference from existing code > "
	for _, facts := range factsOf(t, section+"is high without a citation, or with one absent from the base or of another boundary and package") {
		equal(t, "verified", facts.Similar.Verified, []cstore.SimilarLocation{})
	}
	// Every citation case of the section gives the TypeScript's facts.
	factsUnder(t, section)
	packages := factsOf(t, section+"verifies a package only by a citation inside it, even when packages share one business boundary")
	equal(t, "contexts", packages[0].Boundaries.Contexts, []string{"orders"})
	unread := factsOf(t, section+"leaves novelty unknown, and a validation case unknown, when a cited location could not be read")
	equal(t, "rejected", unread[0].Similar.Rejected, []cstore.TierFactsSimilarRejected{})
	equal(t, "units", unread[0].Similar.Units, []cstore.TierFactsSimilarUnit{{Unit: "packages/orders", Status: cstore.Unchecked}})
	units := factsUnder(t, section+"package and service units of every ecosystem > ")
	for name, facts := range units {
		if strings.HasSuffix(name, "leaves the perspective unconfirmed when a changed file’s unit cannot be determined") {
			equal(t, "absent complete", facts[0].Complete, true)
			last := facts[len(facts)-1].Similar.Units
			if len(last) != 1 || last[0].Status != cstore.Undetermined {
				t.Errorf("unlisted: %#v", last)
			}
		}
	}
}

func TestFixedEscalationFacts(t *testing.T) {
	const section = "fixed escalation > "
	facts := factsOf(t, section+"applies the locations the rubric and the adopted harness name, and what the review found")
	equal(t, "designated", facts[0].Fixed, []cstore.TierFactsFixed{{Category: cstore.FixedCategoryPolicy, Paths: []string{"ops/merge.cfg"}}})
	equal(t, "harness", facts[1].Fixed, []cstore.TierFactsFixed{{Category: cstore.Instructions, Paths: []string{"docs/run.md"}}})
}

func TestIncompleteAndUnreadDiffs(t *testing.T) {
	const section = "tier synthesis > "
	incomplete := factsOf(t, section+"leaves the diff-based perspectives unknown when the diff or a snapshot was not read completely")
	equal(t, "complete", incomplete[0].Complete, true)
	for _, facts := range incomplete[1:] {
		equal(t, "incomplete", facts.Complete, false)
	}
	unread := factsOf(t, section+"leaves the diff-based perspectives unknown with the reason when the snapshots could not be read")
	equal(t, "complete", unread[0].Complete, false)
	equal(t, "unread", *unread[0].Unread, "변경 조회에 실패했습니다.")
}

func TestLineCountsAndSpecialChanges(t *testing.T) {
	facts := factsOf(t, "line counts and special changes > counts added plus deleted lines and keeps a rename, binary or generated file a separate characteristic")
	equal(t, "lines", facts[0].Lines, 3.0)
	for _, special := range facts[1:] {
		if special.Lines != 0 || len(special.Special) != 1 {
			t.Errorf("special: lines %v special %#v", special.Lines, special.Special)
		}
	}
}

func TestCiRepairRoundFacts(t *testing.T) {
	const workflow = ".github/workflows/ci.yml"
	found := replay(t, "ci-repair", func(test string) bool { return strings.Contains(test, "repair") })
	var removed, manifests [][]cstore.TierFacts
	for name, facts := range found {
		switch {
		case strings.HasSuffix(name, "keeps a repair round that removed a failing job a weakening change that a review cannot clear"):
			removed = append(removed, facts)
		case strings.HasSuffix(name, "counts a repaired manifest only when its scripts changed, and a repaired test file always"):
			manifests = append(manifests, facts)
		}
	}
	if len(removed) != 1 || len(manifests) != 1 {
		t.Fatalf("recorded repair tests: %d, %d", len(removed), len(manifests))
	}
	equal(t, "repaired", removed[0][0].Weakening.RepairedChecks, []string{workflow})
	equal(t, "ordinary repaired", removed[0][1].Weakening.RepairedChecks, []string{})
	equal(t, "ordinary removed", removed[0][1].Weakening.RemovedChecks, []string{workflow + " test"})
	equal(t, "dependency", manifests[0][0].Weakening.RepairedChecks, []string{})
	equal(t, "script", manifests[0][1].Weakening.RepairedChecks, []string{"package.json"})
	equal(t, "test", manifests[0][2].Weakening.RepairedChecks, []string{"tests/order.test.js"})
}
