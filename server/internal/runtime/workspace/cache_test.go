package workspace

import (
	"context"
	"crypto/sha256"
	"errors"
	"os"
	"path/filepath"
	"strings"
	"testing"

	contract "github.com/haandol/milo/server/internal/contract/runtime"
)

var cacheFiles = map[string]string{".gitignore": "node_modules/\n", "src/app.js": "export const answer = 1\n"}

var cacheBase = snapshot(cacheFiles, sha("cache-base"))

func progress() []contract.Change {
	return []contract.Change{
		{Path: "src/app.js", Content: text("export const answer = 2\n"), Encoding: contract.Utf8, Executable: flag(false)},
		{Path: "src/new.js", Content: text("export const added = true\n"), Encoding: contract.Utf8, Executable: flag(false)},
	}
}

type dirs struct{ task, cache string }

func directories(t *testing.T) dirs {
	t.Helper()
	root := t.TempDir()
	d := dirs{task: filepath.Join(root, "task"), cache: filepath.Join(root, "cache")}
	for _, path := range []string{d.task, d.cache} {
		if err := os.Mkdir(path, 0o755); err != nil {
			t.Fatal(err)
		}
	}
	return d
}

type openOptions struct {
	changes    []contract.Change
	continuing bool
	key        string
	source     *contract.RuntimeSnapshot
}

type opened struct {
	Round
	discarded []string
}

// open opens one round's workspace, as the runner does for a modifying round of request key.
func open(t *testing.T, d dirs, options openOptions) opened {
	t.Helper()
	key := options.key
	if key == "" {
		key = "request-1"
	}
	source := cacheBase
	if options.source != nil {
		source = *options.source
	}
	discarded := []string{}
	round, err := OpenRound(background(), RoundOptions{
		Root:       d.task,
		CacheRoot:  d.cache,
		Key:        key,
		Snapshot:   source,
		Changes:    options.changes,
		Continuing: options.continuing,
		Discard: func(_ context.Context, path string) error {
			discarded = append(discarded, path)
			return nil
		},
	})
	if err != nil {
		t.Fatalf("open round: %v", err)
	}
	return opened{Round: round, discarded: discarded}
}

func use(state contract.RuntimeWorkResultWorkspaceState) contract.RuntimeWorkResultWorkspace {
	return contract.RuntimeWorkResultWorkspace{State: state}
}

func useFor(
	state contract.RuntimeWorkResultWorkspaceState,
	reason contract.RuntimeWorkResultWorkspaceReason,
) contract.RuntimeWorkResultWorkspace {
	return contract.RuntimeWorkResultWorkspace{State: state, Reason: &reason}
}

// finishRound is a finished round: it leaves progress in the workspace and a dependency the ignore rules
// exclude, and the runner records that it ended there holding progress, prepared.
func finishRound(t *testing.T, cache, path string) {
	t.Helper()
	writeText(t, filepath.Join(path, "src/app.js"), "export const answer = 2\n")
	writeText(t, filepath.Join(path, "src/new.js"), "export const added = true\n")
	writeText(t, filepath.Join(path, "node_modules/left-pad/index.js"), "module.exports = 1\n")
	if cache != "" {
		closeRound(t, cache, progress(), true)
	}
}

func closeRound(t *testing.T, cache string, changes []contract.Change, prepared bool) {
	t.Helper()
	if err := CloseRound(cache, changes, prepared); err != nil {
		t.Fatalf("close round: %v", err)
	}
}

func changesOf(t *testing.T, w *Workspace) []contract.Change {
	t.Helper()
	changes, err := w.Changes()
	if err != nil {
		t.Fatalf("workspace changes: %v", err)
	}
	return changes
}

func TestMakesANewWorkspaceForEveryRoundWithoutSessionStorage(t *testing.T) {
	d := directories(t)
	first := open(t, dirs{task: d.task}, openOptions{})
	if !first.Created {
		t.Fatal("the workspace was not created")
	}
	assertEqual(t, first.Cache, use(contract.Off))
	assertEqual(t, first.Workspace.Path, filepath.Join(d.task, "workspace"))
}

func TestReusesTheMatchingWorkspaceAndKeepsIgnoredFilesOutOfTheCandidate(t *testing.T) {
	d := directories(t)
	first := open(t, d, openOptions{})
	if !first.Created {
		t.Fatal("the first workspace was not created")
	}
	assertEqual(t, first.Cache, use(contract.RuntimeWorkResultWorkspaceStateCreated))
	finishRound(t, d.cache, first.Workspace.Path)
	second := open(t, d, openOptions{changes: progress(), continuing: true})
	if second.Created {
		t.Fatal("the matching workspace was made again")
	}
	assertEqual(t, second.Cache, use(contract.Reused))
	assertEqual(t, second.Workspace.Path, first.Workspace.Path)
	assertEqual(t, second.discarded, []string{})
	// The installed dependency stays as the cache, yet the candidate is still the start point itself.
	assertEqual(t, readText(t, filepath.Join(second.Workspace.Path, "node_modules/left-pad/index.js")),
		"module.exports = 1\n")
	assertEqual(t, changesOf(t, second.Workspace), progress())
	// What Codex then changes is read as it is, on top of the start point.
	writeText(t, filepath.Join(second.Workspace.Path, "src/app.js"), "export const answer = 3\n")
	var app *contract.Change
	for _, change := range changesOf(t, second.Workspace) {
		if change.Path == "src/app.js" {
			app = &change
		}
	}
	assertEqual(t, app, &contract.Change{
		Path:       "src/app.js",
		Content:    text("export const answer = 3\n"),
		Encoding:   contract.Utf8,
		Executable: flag(false),
	})
}

func TestRebuildsFromTheStartPointAfterItsHookWhenATrackedFileDiffers(t *testing.T) {
	d := directories(t)
	first := open(t, d, openOptions{})
	finishRound(t, d.cache, first.Workspace.Path)
	writeText(t, filepath.Join(first.Workspace.Path, "src/app.js"), "export const answer = 666\n")
	second := open(t, d, openOptions{changes: progress(), continuing: true})
	if !second.Created {
		t.Fatal("the differing workspace was not made again")
	}
	assertEqual(t, second.Cache, useFor(contract.Rebuilt, contract.RuntimeWorkResultWorkspaceReasonMismatch))
	assertEqual(t, second.discarded, []string{first.Workspace.Path})
	assertEqual(t, readText(t, filepath.Join(second.Workspace.Path, "src/app.js")), "export const answer = 2\n")
	assertMissing(t, filepath.Join(second.Workspace.Path, "node_modules"))
	assertEqual(t, changesOf(t, second.Workspace), progress())
}

func TestRebuildsWhenAFileGitWouldTrackIsLeftThatTheStartPointDoesNotHave(t *testing.T) {
	d := directories(t)
	first := open(t, d, openOptions{})
	finishRound(t, d.cache, first.Workspace.Path)
	// A file from a round whose result was not accepted must not influence the next round's checks.
	writeText(t, filepath.Join(first.Workspace.Path, "src/unaccepted.js"), "export const leaked = true\n")
	second := open(t, d, openOptions{changes: progress(), continuing: true})
	assertEqual(t, second.Cache, useFor(contract.Rebuilt, contract.RuntimeWorkResultWorkspaceReasonMismatch))
	assertMissing(t, filepath.Join(second.Workspace.Path, "src/unaccepted.js"))
}

func TestRebuildsWhenAFileModeDiffersOrAFileTheStartPointRemovesIsStillThere(t *testing.T) {
	d := directories(t)
	first := open(t, d, openOptions{})
	finishRound(t, d.cache, first.Workspace.Path)
	if err := os.Chmod(filepath.Join(first.Workspace.Path, "src/app.js"), 0o755); err != nil {
		t.Fatal(err)
	}
	assertEqual(t, open(t, d, openOptions{changes: progress(), continuing: true}).Cache,
		useFor(contract.Rebuilt, contract.RuntimeWorkResultWorkspaceReasonMismatch))
	// The rebuilt workspace is the start point again once its round ended there unchanged; a start point
	// that removes a file it has is not.
	closeRound(t, d.cache, progress(), true)
	assertEqual(t, open(t, d, openOptions{changes: progress(), continuing: true}).Cache, use(contract.Reused))
	closeRound(t, d.cache, progress(), true)
	removing := []contract.Change{
		{Path: "src/app.js", Content: nil, Encoding: contract.Utf8, Executable: flag(false)},
		progress()[1],
	}
	assertEqual(t, open(t, d, openOptions{changes: removing, continuing: true}).Cache,
		useFor(contract.Rebuilt, contract.RuntimeWorkResultWorkspaceReasonMismatch))
}

func TestRebuildsAfterARoundWhoseResultDidNotBecomeTheStartPointLeftFiles(t *testing.T) {
	for _, tc := range []struct {
		name, ignorePath, ignoreContent, planted string
	}{
		{"a self-ignoring nested .gitignore", "src/.gitignore", "*\n", "src/planted.test.js"},
		{"a path the base .gitignore already ignores", "", "", "node_modules/dep/index.js"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			d := directories(t)
			first := open(t, d, openOptions{})
			finishRound(t, d.cache, first.Workspace.Path)
			// Round 2 starts from round 1's accepted result and leaves files the control service does not
			// accept.
			second := open(t, d, openOptions{changes: progress(), continuing: true})
			assertEqual(t, second.Cache, use(contract.Reused))
			if tc.ignorePath != "" {
				writeText(t, filepath.Join(second.Workspace.Path, tc.ignorePath), tc.ignoreContent)
			}
			writeText(t, filepath.Join(second.Workspace.Path, tc.planted), "module.exports = \"unaccepted\"\n")
			ended := changesOf(t, second.Workspace)
			found := false
			for _, change := range ended {
				found = found || change.Path == tc.planted
			}
			if !found {
				t.Fatalf("the round's changes %v do not hold %s", ended, tc.planted)
			}
			closeRound(t, d.cache, ended, true)
			// Round 3 starts from round 1's result again: the workspace is made again, without the files.
			third := open(t, d, openOptions{changes: progress(), continuing: true})
			assertEqual(t, third.Cache, useFor(contract.Rebuilt, contract.RuntimeWorkResultWorkspaceReasonMismatch))
			assertMissing(t, filepath.Join(third.Workspace.Path, tc.planted))
			// After an accepted round the next round still reuses the workspace.
			closeRound(t, d.cache, progress(), true)
			assertEqual(t, open(t, d, openOptions{changes: progress(), continuing: true}).Cache,
				use(contract.Reused))
		})
	}
}

func TestNeverReusesAWorkspaceWhosePreparationFailedOrWhoseRoundDidNotEnd(t *testing.T) {
	d := directories(t)
	first := open(t, d, openOptions{})
	// The round made the workspace, but its after_create hook failed.
	finishRound(t, "", first.Workspace.Path)
	closeRound(t, d.cache, progress(), false)
	second := open(t, d, openOptions{changes: progress(), continuing: true})
	if !second.Created {
		t.Fatal("the unprepared workspace was not made again")
	}
	assertEqual(t, second.Cache, useFor(contract.Rebuilt, contract.RuntimeWorkResultWorkspaceReasonMismatch))
	// That round prepared it and ended; the next one reuses it, but stops without ending in it.
	finishRound(t, d.cache, second.Workspace.Path)
	assertEqual(t, open(t, d, openOptions{changes: progress(), continuing: true}).Cache, use(contract.Reused))
	assertEqual(t, open(t, d, openOptions{changes: progress(), continuing: true}).Cache,
		useFor(contract.Rebuilt, contract.RuntimeWorkResultWorkspaceReasonMismatch))
}

func TestRebuildsAWorkspaceMadeForAnotherBaseCommitAndRecordsACacheThePlatformRemoved(t *testing.T) {
	d := directories(t)
	open(t, d, openOptions{})
	movedSource := snapshot(cacheFiles, sha("cache-moved"))
	moved := open(t, d, openOptions{source: &movedSource, continuing: true})
	assertEqual(t, moved.Cache, useFor(contract.Rebuilt, contract.BaseChanged))
	// Session storage was reset (a runtime version update or 14 days without use).
	if err := os.RemoveAll(d.cache); err != nil {
		t.Fatal(err)
	}
	if err := os.Mkdir(d.cache, 0o755); err != nil {
		t.Fatal(err)
	}
	missing := open(t, d, openOptions{continuing: true})
	if !missing.Created {
		t.Fatal("the missing workspace was not made again")
	}
	assertEqual(t, missing.Cache, useFor(contract.Rebuilt, contract.Missing))
	assertEqual(t, missing.discarded, []string{})
}

func TestNeverReusesAWorkspaceWhoseRebuildWasInterruptedBeforeItsManifest(t *testing.T) {
	d := directories(t)
	first := open(t, d, openOptions{})
	if err := os.Remove(filepath.Join(d.cache, "milo-workspace.json")); err != nil {
		t.Fatal(err)
	}
	second := open(t, d, openOptions{continuing: true})
	if !second.Created {
		t.Fatal("the interrupted workspace was not made again")
	}
	assertEqual(t, second.Cache, useFor(contract.Rebuilt, contract.Missing))
	assertEqual(t, second.discarded, []string{first.Workspace.Path})
}

func TestFallsBackToANewWorkspaceOutsideSessionStorageWhenTheStorageFails(t *testing.T) {
	d := directories(t)
	blocked := filepath.Join(d.cache, "not-a-directory")
	writeText(t, blocked, "x")
	fallback := open(t, dirs{task: d.task, cache: blocked}, openOptions{})
	if !fallback.Created {
		t.Fatal("the fallback workspace was not created")
	}
	assertEqual(t, fallback.Cache, useFor(contract.Off, contract.RuntimeWorkResultWorkspaceReasonUnavailable))
	assertEqual(t, fallback.Workspace.Path, filepath.Join(d.task, "workspace"))
}

func TestRemovesAnEndedRequestsWorkspaceAfterItsHookSoNoLaterRoundCanReuseIt(t *testing.T) {
	d := directories(t)
	first := open(t, d, openOptions{})
	finishRound(t, d.cache, first.Workspace.Path)
	hooked := []string{}
	passed := contract.HookResult{Hook: contract.BeforeRemove, Status: contract.HookResultStatusPassed, DurationMS: 1}
	result, err := DiscardCache(background(), d.cache,
		func(_ context.Context, workspace string) (contract.HookResult, error) {
			hooked = append(hooked, workspace)
			// The hook still sees the workspace as the request left it.
			if !strings.Contains(readText(t, filepath.Join(workspace, "src/new.js")), "added") {
				t.Error("the hook does not see the request's workspace")
			}
			return passed, nil
		})
	if err != nil {
		t.Fatalf("discard: %v", err)
	}
	assertEqual(t, result, Discarded{Discarded: true, Hook: &passed})
	assertEqual(t, hooked, []string{first.Workspace.Path})
	assertMissing(t, first.Workspace.Path)
	assertMissing(t, filepath.Join(d.cache, "milo-workspace.json"))
	// Even the same request would start again from a new workspace.
	assertEqual(t, open(t, d, openOptions{continuing: true}).Cache, useFor(contract.Rebuilt, contract.Missing))
}

func TestRemovesTheWorkspaceEvenWhenItsHookFailsAndNothingWithoutACache(t *testing.T) {
	d := directories(t)
	first := open(t, d, openOptions{})
	failed, err := DiscardCache(background(), d.cache,
		func(context.Context, string) (contract.HookResult, error) {
			return contract.HookResult{}, errors.New("hook could not run")
		})
	if err != nil {
		t.Fatalf("discard: %v", err)
	}
	assertEqual(t, failed, Discarded{
		Discarded: true,
		Hook:      &contract.HookResult{Hook: contract.BeforeRemove, Status: contract.HookResultStatusFailed},
	})
	assertMissing(t, first.Workspace.Path)
	for _, cacheRoot := range []string{d.cache, ""} {
		none, err := DiscardCache(background(), cacheRoot, nil)
		if err != nil {
			t.Fatalf("discard %q: %v", cacheRoot, err)
		}
		assertEqual(t, none, Discarded{})
	}
}

// The digest is the one the TypeScript runtime computes for the same changes, whatever their order: paths
// sort by UTF-16 code units and strings are quoted as JSON.stringify quotes them.
func TestDigestsChangesAsTheTypeScriptRuntimeDoesWhateverTheirOrder(t *testing.T) {
	changes := []contract.Change{
		{Path: "z\uFFFD.txt", Encoding: contract.Utf8, Content: text("a b\"\\\n\u0001<&>"), Executable: flag(true)},
		{Path: "z\U0001F600.txt", Encoding: contract.Base64, Content: text("AAE="), Executable: flag(false)},
		{Path: "a/b", Encoding: contract.Utf8},
	}
	const want = "dedf88a0b1566b89072824e5cff2379c2ac313c37fe3df776da74f6d998ce8e2"
	assertEqual(t, ChangesDigest(changes), want)
	assertEqual(t, ChangesDigest([]contract.Change{changes[2], changes[0], changes[1]}), want)
}

// A file rewritten with the same size in the tick its baseline was stamped keeps its stamp (file times advance
// in kernel ticks); its change is still read, from its content, and a racily stamped file whose content is
// unchanged keeps its view value.
func TestReadsARewriteThatKeptItsStampInTheBaselinesTick(t *testing.T) {
	d := directories(t)
	first := open(t, d, openOptions{})
	finishRound(t, d.cache, first.Workspace.Path)
	second := open(t, d, openOptions{changes: progress(), continuing: true})
	w := second.Workspace
	path := filepath.Join(w.Path, "src/app.js")
	before := readText(t, path)
	writeText(t, path, "export const answer = 3\n")
	info, err := os.Lstat(path)
	if err != nil {
		t.Fatal(err)
	}
	// The baseline as a same-tick rewrite leaves it: the rewritten file's own stamp, the earlier content's
	// digest, and a racy threshold at or before that stamp.
	w.baseline.stamps.entries["src/app.js"] = stampOf(info)
	w.baseline.stamps.digests["src/app.js"] = sha256.Sum256([]byte(before))
	w.baseline.stamps.racy = stampOf(info).ctime
	var app *contract.Change
	for _, change := range changesOf(t, w) {
		if change.Path == "src/app.js" {
			app = &change
		}
	}
	if app == nil || app.Content == nil || *app.Content != "export const answer = 3\n" {
		t.Fatalf("the same-tick rewrite was not read: %+v", app)
	}
	// Restoring the stamped content makes the entry unchanged again.
	writeText(t, path, before)
	info, err = os.Lstat(path)
	if err != nil {
		t.Fatal(err)
	}
	w.baseline.stamps.entries["src/app.js"] = stampOf(info)
	w.baseline.stamps.racy = stampOf(info).ctime
	assertEqual(t, changesOf(t, w), progress())
}
