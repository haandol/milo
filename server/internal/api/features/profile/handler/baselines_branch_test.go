package profilehandler

import (
	"slices"
	"strings"
	"testing"

	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
)

// derivedCall is a recorded call with every JSON string equal to a key of renames replaced by its value, in its
// state, provider answers and recorded outcome alike, so the call starts from the same records and provider with
// those files at other paths.
func derivedCall(t *testing.T, call *jsjson.Object, renames map[string]string) *jsjson.Object {
	t.Helper()
	text := baselineJSON(call)
	for from, to := range renames {
		text = strings.ReplaceAll(text, baselineJSON(from), baselineJSON(to))
	}
	value, err := jsjson.ParseBytes([]byte(text))
	if err != nil {
		t.Fatal(err)
	}
	return value.(*jsjson.Object)
}

// stateRecord is the record of a kind and id the call started from.
func stateRecord(t *testing.T, call *jsjson.Object, kind, id string) *jsjson.Object {
	t.Helper()
	for _, record := range baselineGet(call, "state", kind).([]any) {
		if baselineText(record, "id") == id {
			return record.(*jsjson.Object)
		}
	}
	t.Fatalf("no %s %s in the recorded state", kind, id)
	return nil
}

// storedRecords are every record of the kinds, as stored now, sorted.
func storedRecords(t *testing.T, w *baselineWorld, kinds ...string) map[string][]string {
	t.Helper()
	records := map[string][]string{}
	for _, kind := range kinds {
		raws, err := w.store.List(t.Context(), store.Kind(kind), nil)
		if err != nil {
			t.Fatal(err)
		}
		texts := make([]string, len(raws))
		for i, raw := range raws {
			texts[i] = string(raw)
		}
		slices.Sort(texts)
		records[kind] = texts
	}
	return records
}

func auditActions(t *testing.T, w *baselineWorld, projectID string) []string {
	t.Helper()
	entries, err := w.store.History(t.Context(), projectID, 0, store.PageSize)
	if err != nil {
		t.Fatal(err)
	}
	actions := make([]string, len(entries))
	for i, entry := range entries {
		actions[i] = entry.ActorID + " " + entry.Action + " " + entry.TargetID
	}
	return actions
}

// assertWaits makes the call and checks that it waits for an administrator: no renewal, no record changed and
// nothing audited.
func assertWaits(t *testing.T, call *jsjson.Object) *baselineWorld {
	t.Helper()
	w := newBaselineWorld(t, call)
	before := storedRecords(t, w, "baselines", "projects")
	result, err := w.perform(t, call)
	if err != nil || result != nil {
		t.Fatalf("renewal %s %v, want waiting", result, err)
	}
	if after := storedRecords(t, w, "baselines", "projects"); !slices.Equal(after["baselines"], before["baselines"]) ||
		!slices.Equal(after["projects"], before["projects"]) {
		t.Fatalf("records changed while waiting:\n before %v\n after  %v", before, after)
	}
	if actions := auditActions(t, w, baselineText(call, "projectId")); len(actions) != 0 {
		t.Fatalf("audit %v while waiting", actions)
	}
	return w
}

// assertBranchRenewal makes the call and checks that it renews the inherited adoption over commits that are not
// only merged Milo changes: the candidate is adopted at its own version by the actor with the inherited baseline,
// no Milo PR and every changed path, the project's baseline moves to it in a new authority epoch, and the renewal
// is audited apart from a renewal by merged Milo changes.
func assertBranchRenewal(t *testing.T, call *jsjson.Object, changed []string) {
	t.Helper()
	w := newBaselineWorld(t, call)
	projectID, id, actor := baselineText(call, "projectId"), baselineText(call, "id"), baselineText(call, "actor")
	project := stateRecord(t, call, "projects", projectID)
	previousID := baselineText(project, "baselineId")
	previous := stateRecord(t, call, "baselines", previousID)
	result, err := w.perform(t, call)
	if err != nil || result == nil {
		t.Fatalf("renewal %s %v, want a renewal", result, err)
	}
	fixture, err := baselineFixture()
	if err != nil {
		t.Fatal(err)
	}
	at, _ := fixture.Number("at")
	candidate := stateRecord(t, call, "baselines", id)
	revision, _ := candidate.Number("revision")
	paths := make([]any, len(changed))
	for i, path := range changed {
		paths[i] = path
	}
	want := candidate.Clone().Set("revision", revision+1).Set("status", "adopted").
		Set("adoptedSha", baselineText(candidate, "sourceSha")).Set("adoptedBy", actor).
		Set("renewal", jsjson.Obj("previousBaselineId", previousID, "pullIds", []any{}, "changedPaths", paths)).
		Set("updatedAt", at)
	parsed, err := jsjson.ParseBytes(result)
	if err != nil {
		t.Fatal(err)
	}
	if got := baselineJSON(parsed); got != baselineJSON(want) {
		t.Fatalf("renewed baseline:\n got  %s\n want %s", got, baselineJSON(want))
	}
	epoch, _ := project.Number("authorityEpoch")
	projectRevision, _ := project.Number("revision")
	wantProject := project.Clone().Set("revision", projectRevision+1).Set("baselineId", id).Set("authorityEpoch", epoch+1).
		Set("updatedAt", at)
	stored := storedRecords(t, w, "baselines", "projects")
	if !slices.Contains(stored["projects"], baselineJSON(wantProject)) {
		t.Fatalf("projects %v, want %s", stored["projects"], baselineJSON(wantProject))
	}
	if baselineText(previous, "status") != "stale" || !slices.Contains(stored["baselines"], baselineJSON(previous)) {
		t.Fatalf("the inherited baseline changed: %v", stored["baselines"])
	}
	if actions := auditActions(t, w, projectID); !slices.Equal(actions, []string{actor + " baseline.renewed_branch " + id}) {
		t.Fatalf("audit %v", actions)
	}
}

// A version whose commits are not exactly merged Milo changes renews the inherited adoption when it changes no
// harness, decision or factory definition file and the candidate is complete. These recorded cases waited for
// an administrator before human commits were renewed over; their starting records and provider answers stay as
// recorded, and their changed files are ordinary documents, so each now renews over the other commits. A case
// whose commit history cannot name Milo's PR still never names it.
func TestBaselineRenewsOverOtherCommitsThatLeaveReviewedDocumentsAlone(t *testing.T) {
	for _, item := range []struct {
		scenario string
		changed  []string
	}{
		{"waits when the merge contains other changes", []string{"docs/guide.md", "docs/outside.md"}},
		{"waits when the merged tree flips the executable bit of a Milo-changed file", []string{"docs/guide.md"}},
		{"waits when a human commit restores the content of a Milo PR merged earlier", []string{"docs/guide.md"}},
		{"waits when the merged Milo PR is without a merge commit", []string{"docs/guide.md"}},
		{"waits when the merged Milo PR is with history the provider cannot answer", []string{"docs/guide.md"}},
		{"waits when a Milo PR merged since the adopted version is only partly in it", []string{"docs/guide.md", "docs/second.md"}},
		{"waits when two merged Milo PRs change the same path", []string{"docs/guide.md"}},
		{"confirms the merge with the provider and waits when the PR is open", []string{"docs/guide.md"}},
		{"confirms the merge with the provider and waits when the PR is closed", []string{"docs/guide.md"}},
	} {
		t.Run(item.scenario, func(t *testing.T) {
			t.Parallel()
			for _, call := range baselineCalls(t, item.scenario) {
				assertBranchRenewal(t, call, item.changed)
			}
		})
	}
}

// A file a person added among the harness, decision or factory definition files is reviewed by an
// administrator: the version waits and nothing changes.
func TestBaselineWaitsWhenAPersonAddsAReviewedDocument(t *testing.T) {
	for _, path := range []string{
		"docs/adr/orders/0002-outside.md", "MILO.md", ".milo/factory/MILO.md", "docs/development.md", ".codex/config.toml",
	} {
		t.Run(path, func(t *testing.T) {
			t.Parallel()
			call := baselineCalls(t, "waits when the merge contains other changes")[0]
			assertWaits(t, derivedCall(t, call, map[string]string{"docs/outside.md": path}))
		})
	}
}

// A person's commit that changes an existing decision document is reviewed by an administrator, also when it
// restores what a Milo PR once wrote there.
func TestBaselineWaitsWhenAPersonChangesAReviewedDocument(t *testing.T) {
	call := baselineCalls(t, "waits when a human commit restores the content of a Milo PR merged earlier")[0]
	assertWaits(t, derivedCall(t, call, map[string]string{"docs/guide.md": "docs/adr/guide.md"}))
}

// Merged Milo changes alone still renew when they change decision documents or the factory definition: those
// changes went through Milo's own review.
func TestBaselineRenewsMergedMiloChangesToReviewedDocuments(t *testing.T) {
	for _, path := range []string{"docs/adr/guide.md", "MILO.md"} {
		t.Run(path, func(t *testing.T) {
			t.Parallel()
			call := baselineCalls(t, "renews the adopted tree plus the merged Milo change")[0]
			derived := derivedCall(t, call, map[string]string{"docs/guide.md": path})
			newBaselineWorld(t, derived).replay(t, derived)
		})
	}
}

// A candidate with a conflict or an unknown area waits for an administrator also when the version's other
// commits change no reviewed document, and nothing changes.
func TestBaselineOverOtherCommitsWaitsForAnIncompleteCandidate(t *testing.T) {
	call := baselineCalls(t, "waits when the merge contains other changes")[0]
	id := baselineText(call, "id")
	for name, edit := range map[string]func(*jsjson.Object){
		"conflict": func(candidate *jsjson.Object) {
			candidate.Set("status", "incomplete").Set("conflicts", []any{"승인된 결정 문서의 변경은 별도 결정이 필요합니다: docs/adr/x.md"})
		},
		"unknown": func(candidate *jsjson.Object) {
			coverage := baselineGet(candidate, "coverage").([]any)
			coverage[len(coverage)-1].(*jsjson.Object).Set("status", "unknown")
			candidate.Set("status", "incomplete")
		},
		"change": func(candidate *jsjson.Object) {
			candidate.Set("changes", []any{jsjson.Obj("path", "DESIGN.md", "content", "# Design\n", "encoding", "utf8",
				"executable", false, "artifact", "preparation")})
		},
	} {
		t.Run(name, func(t *testing.T) {
			t.Parallel()
			derived := derivedCall(t, call, nil)
			edit(stateRecord(t, derived, "baselines", id))
			assertWaits(t, derived)
		})
	}
}
