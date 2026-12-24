package deliveryhandler

import (
	"crypto/sha256"
	"encoding/hex"
	"slices"
	"strings"
	"testing"

	rt "github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/jsjson"
)

// fixtureFiles are the files of tests/support/fixtures.ts's baseFiles that the integration cases change.
var fixtureFiles = [][2]string{
	{"AGENTS.md", "Use node --test. Preserve the approved order lookup contract.\n"},
	{"src/order.ts", "export const message = \"broken\"\n"},
	{"docs/guide.md", "Order lookup guide has a spelling eror.\n"},
}

func digest(text string) string {
	sum := sha256.Sum256([]byte(text))
	return hex.EncodeToString(sum[:])
}

// fixtureSnapshot is tests/support/fixtures.ts's snapshot of the fixture files with changed ones replaced.
func fixtureSnapshot(sha string, changed map[string]string) *rt.RuntimeSnapshot {
	snapshot := &rt.RuntimeSnapshot{SHA: sha, Complete: true}
	for _, file := range fixtureFiles {
		content := file[1]
		if value, ok := changed[file[0]]; ok {
			content = value
		}
		snapshot.Files = append(snapshot.Files, rt.RuntimeSnapshotFile{Path: file[0], Content: &content, Digest: digest(content),
			Encoding: rt.Utf8, Kind: rt.RuntimeSnapshotFileKindText})
	}
	return snapshot
}

func paths(changes []cstore.FileChange) []string {
	out := []string{}
	for _, change := range changes {
		out = append(out, change.Path)
	}
	return out
}

// tests/landing.test.ts: file-level integration carries the pull request changes, and finds the paths both
// sides changed differently.
func TestIntegrateTargetCarriesChangesAndFindsConflicts(t *testing.T) {
	base := fixtureSnapshot("base", nil)
	head := fixtureSnapshot("head", map[string]string{"docs/guide.md": "fixed\n"})
	clean := fixtureSnapshot("tip", map[string]string{"src/order.ts": "moved\n"})
	merged := IntegrateTarget(base, head, clean)
	if merged == nil {
		t.Fatal("no integration")
	}
	if got := string(jsjson.MustStringify(jsonValues(merged.Changes))); got != `[{"path":"docs/guide.md","content":"fixed\n","encoding":"utf8"}]` {
		t.Errorf("changes %s", got)
	}
	if len(merged.Conflicts) != 0 || merged.Binary {
		t.Errorf("conflicts %v binary %v", paths(merged.Conflicts), merged.Binary)
	}
	overlapping := fixtureSnapshot("tip2", map[string]string{"docs/guide.md": "rewritten\n"})
	if got := paths(IntegrateTarget(base, head, overlapping).Conflicts); !slices.Equal(got, []string{"docs/guide.md"}) {
		t.Errorf("conflicts %v", got)
	}
	// The same edit on both sides is no conflict.
	same := fixtureSnapshot("tip3", map[string]string{"docs/guide.md": "fixed\n"})
	if got := IntegrateTarget(base, head, same).Conflicts; len(got) != 0 {
		t.Errorf("conflicts %v", paths(got))
	}
	// An unreadable changed file cannot be carried over safely.
	unreadable := fixtureSnapshot("head", map[string]string{"docs/guide.md": "fixed\n"})
	for i := range unreadable.Files {
		if unreadable.Files[i].Path == "docs/guide.md" {
			unreadable.Files[i].Content = nil
		}
	}
	if IntegrateTarget(base, unreadable, clean) != nil {
		t.Error("an unreadable changed file was integrated")
	}
	// So is an incomplete snapshot.
	incomplete := fixtureSnapshot("tip4", nil)
	incomplete.Complete = false
	if IntegrateTarget(base, head, incomplete) != nil {
		t.Error("an incomplete tip was integrated")
	}
}

// A conflict-resolution round starts from the tip with the pull request's clean changes and each conflicting
// file marked with both versions, the pull request's first; a binary conflict gets no workspace.
func TestConflictWorkspaceMarksBothVersions(t *testing.T) {
	base := fixtureSnapshot("base", nil)
	head := fixtureSnapshot("head", map[string]string{"docs/guide.md": "fixed\n", "AGENTS.md": "ours\n"})
	tip := fixtureSnapshot("tip", map[string]string{"docs/guide.md": "rewritten\n"})
	// A file the target deleted shows that side as deleted.
	tip.Files = slices.DeleteFunc(tip.Files, func(file rt.RuntimeSnapshotFile) bool { return file.Path == "AGENTS.md" })
	workspace := ConflictWorkspace(head, tip, base)
	if got := paths(workspace); !slices.Equal(got, []string{"AGENTS.md", "docs/guide.md"}) {
		t.Fatalf("workspace %v", got)
	}
	want := map[string]string{
		"AGENTS.md":     "<<<<<<< Milo PR\nours\n\n=======\n(이 쪽에서 파일이 삭제되었습니다)\n>>>>>>> 대상 브랜치\n",
		"docs/guide.md": "<<<<<<< Milo PR\nfixed\n\n=======\nrewritten\n\n>>>>>>> 대상 브랜치\n",
	}
	for _, change := range workspace {
		if change.Content == nil || *change.Content != want[change.Path] || change.Encoding != cstore.Utf8 {
			t.Errorf("%s: %q", change.Path, *change.Content)
		}
	}
	binary := fixtureSnapshot("tip", map[string]string{"docs/guide.md": "cmV3cml0dGVu"})
	for i := range binary.Files {
		if binary.Files[i].Path == "docs/guide.md" {
			binary.Files[i].Encoding = rt.Base64
			binary.Files[i].Kind = rt.RuntimeSnapshotFileKindBinary
		}
	}
	if got := ConflictWorkspace(head, binary, base); got != nil {
		t.Errorf("a binary conflict got a workspace: %v", paths(got))
	}
	if !strings.Contains(*workspace[1].Content, ConflictMiddle) {
		t.Error("no middle marker")
	}
}

// A review runtime receives the pull request without the protection's approval count and the checks'
// execution identities.
func TestReviewedPullLeavesOutMergeFacts(t *testing.T) {
	remote := &cstore.RemotePull{RemoteID: "1", HeadSHA: "head", RequiredApprovals: cstore.Of(2.0),
		Checks: []cstore.CiCheck{{Name: "test", HeadSHA: "head", Status: cstore.CiCheckStatusFailed, Execution: cstore.Of("build-1")}}}
	reviewed := ReviewedPull(remote)
	text := string(jsjson.MustStringify(jsonValues(reviewed)))
	if strings.Contains(text, "requiredApprovals") || strings.Contains(text, "execution") {
		t.Errorf("reviewed %s", text)
	}
	if _, ok := remote.Checks[0].Execution.Get(); !ok || remote.RequiredApprovals.IsZero() {
		t.Error("the stored pull request changed")
	}
}

// jsonValues is a contract value as JSON, changes as core writes them.
func jsonValues(value any) any {
	if changes, ok := value.([]cstore.FileChange); ok {
		return changeObjects(changes)
	}
	return jsonObject(value)
}

// A binary file a snapshot left out for the snapshot limit keeps its digest, kind and mode, so integrating the
// target never reads it as changed or deleted whichever of the three snapshots kept its content: the pull
// request carries only its own changes, and a binary the target really changed while the pull request's snapshot
// left it out is not carried over unread.
func TestIntegrationNeverCarriesABinaryASnapshotLeftOut(t *testing.T) {
	image, mode := "AAECAw==", rt.The100644
	reason := "스냅샷 전체 분석 한도를 초과합니다."
	withImage := func(snapshot *rt.RuntimeSnapshot, kept bool, imageDigest string) *rt.RuntimeSnapshot {
		file := rt.RuntimeSnapshotFile{Path: "site-images/hero.png", Digest: imageDigest, Encoding: rt.Base64,
			Kind: rt.RuntimeSnapshotFileKindBinary, Mode: &mode}
		if kept {
			content, binary := image, "바이너리 의미는 별도로 검토합니다."
			file.Content, file.Reason = &content, &binary
		} else {
			file.Reason = &reason
		}
		snapshot.Files = append(snapshot.Files, file)
		return snapshot
	}
	same := digest("hero image")
	for _, kept := range [][3]bool{{true, false, false}, {false, true, false}, {false, false, true}, {true, false, true}} {
		base := withImage(fixtureSnapshot("base", nil), kept[0], same)
		head := withImage(fixtureSnapshot("head", map[string]string{"docs/guide.md": "fixed\n"}), kept[1], same)
		tip := withImage(fixtureSnapshot("tip", map[string]string{"src/order.ts": "moved\n"}), kept[2], same)
		merged := IntegrateTarget(base, head, tip)
		if merged == nil || !slices.Equal(paths(merged.Changes), []string{"docs/guide.md"}) || len(merged.Conflicts) != 0 {
			t.Fatalf("kept %v: integration %+v", kept, merged)
		}
		if changes, ok := SnapshotChanges(base, tip); !ok || !slices.Equal(paths(changes), []string{"src/order.ts"}) {
			t.Fatalf("kept %v: target changes %v, %v", kept, paths(changes), ok)
		}
	}
	base := withImage(fixtureSnapshot("base", nil), true, same)
	moved := withImage(fixtureSnapshot("tip", nil), false, digest("another hero image"))
	if changes, ok := SnapshotChanges(base, moved); ok {
		t.Fatalf("a changed binary without content was carried over: %v", paths(changes))
	}
}
