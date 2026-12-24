package deliveryhandler

import (
	"encoding/base64"
	"slices"
	"strings"

	deliveryrecords "github.com/haandol/milo/server/internal/api/features/delivery/records"
	rt "github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/jsjson"
)

// The markers of a conflicting file in a conflict-resolution round's workspace: the pull request's version
// follows ConflictStart, the target's ConflictMiddle, and ConflictEnd closes the file.
const (
	ConflictStart  = "<<<<<<< Milo PR"
	ConflictMiddle = "======="
	ConflictEnd    = ">>>>>>> 대상 브랜치"
)

// deletedSide is what a conflicting file shows of a side that deleted it.
const deletedSide = "(이 쪽에서 파일이 삭제되었습니다)"

func snapshotFile(snapshot *rt.RuntimeSnapshot, path string) *rt.RuntimeSnapshotFile {
	for i := range snapshot.Files {
		if snapshot.Files[i].Path == path {
			return &snapshot.Files[i]
		}
	}
	return nil
}

func sameMode(a, b *rt.RuntimeSnapshotFileMode) bool {
	if a == nil || b == nil {
		return a == nil && b == nil
	}
	return *a == *b
}

// SnapshotChanges are the file changes that turn from into to, as whole-file contents: each file of to that is
// new or differs in digest or mode, in to's order, then a deletion of each file of from that to lacks, in from's
// order. A changed file states whether it is executable only when to names its mode. ok is false when a changed
// file has no readable content (too large, a symlink or a submodule) and so cannot be carried over safely.
func SnapshotChanges(from, to *rt.RuntimeSnapshot) (changes []cstore.FileChange, ok bool) {
	changes = []cstore.FileChange{}
	before := map[string]*rt.RuntimeSnapshotFile{}
	// A path listed twice is the later file, as a JavaScript Map built from the list keeps it.
	for i := range from.Files {
		before[from.Files[i].Path] = &from.Files[i]
	}
	after := map[string]bool{}
	for _, file := range to.Files {
		after[file.Path] = true
		prior := before[file.Path]
		if prior != nil && prior.Digest == file.Digest && sameMode(prior.Mode, file.Mode) {
			continue
		}
		if file.Content == nil || (file.Kind != rt.RuntimeSnapshotFileKindText && file.Kind != rt.RuntimeSnapshotFileKindBinary) {
			return nil, false
		}
		content := *file.Content
		change := cstore.FileChange{Path: file.Path, Content: &content, Encoding: cstore.EChangeEncoding(file.Encoding)}
		if file.Mode != nil && *file.Mode != "" {
			executable := *file.Mode == "100755"
			change.Executable = &executable
		}
		changes = append(changes, change)
	}
	for _, file := range from.Files {
		if !after[file.Path] {
			changes = append(changes, cstore.FileChange{Path: file.Path, Encoding: cstore.Utf8})
		}
	}
	return changes, true
}

// TargetIntegration is the integration of the target tip into a pull request at file level: the pull request's
// changes since its base, those of them the target also changed differently since then, which conflict, and
// whether a conflicting file is binary, which cannot be merged as text and is left to people.
type TargetIntegration struct {
	Changes   []cstore.FileChange
	Conflicts []cstore.FileChange
	Binary    bool
}

func digestOf(file *rt.RuntimeSnapshotFile) *string {
	if file == nil {
		return nil
	}
	return &file.Digest
}

func base64Side(file *rt.RuntimeSnapshotFile) bool {
	return file != nil && file.Encoding == rt.Base64
}

// IntegrateTarget integrates tip into the pull request from base to head: nil when a changed file on either side
// has no readable content or a snapshot is incomplete. A pull request change conflicts when the target changed
// the same path since base and the two sides hold different contents (the same edit on both sides does not).
func IntegrateTarget(base, head, tip *rt.RuntimeSnapshot) *TargetIntegration {
	changes, ok := SnapshotChanges(base, head)
	moved, movedOK := SnapshotChanges(base, tip)
	if !ok || !movedOK || !base.Complete || !head.Complete || !tip.Complete {
		return nil
	}
	target := map[string]bool{}
	for _, change := range moved {
		target[change.Path] = true
	}
	conflicts := []cstore.FileChange{}
	binary := false
	for _, change := range changes {
		if !target[change.Path] {
			continue
		}
		ours, theirs := snapshotFile(head, change.Path), snapshotFile(tip, change.Path)
		a, b := digestOf(ours), digestOf(theirs)
		if (a == nil) == (b == nil) && (a == nil || *a == *b) {
			continue
		}
		conflicts = append(conflicts, change)
		if change.Encoding == cstore.Base64 || base64Side(ours) || base64Side(theirs) {
			binary = true
		}
	}
	return &TargetIntegration{Changes: changes, Conflicts: conflicts, Binary: binary}
}

// sideText is what a conflicting file shows of one side's version: its text, or that the side deleted it.
func sideText(file *rt.RuntimeSnapshotFile) string {
	if file == nil || file.Content == nil {
		return deletedSide
	}
	if file.Encoding == rt.Base64 {
		// Not reached: a conflict with a base64 side is binary and gets no workspace. Kept as the rule reads.
		decoded, err := base64.StdEncoding.DecodeString(*file.Content)
		if err != nil {
			decoded, _ = base64.RawStdEncoding.DecodeString(strings.TrimRight(*file.Content, "="))
		}
		return strings.ToValidUTF8(string(decoded), "�")
	}
	return *file.Content
}

// ConflictWorkspace is the workspace a conflict-resolution round starts from, as changes applied on the tip: the
// pull request's changes since base, each conflicting file replaced by both versions between the conflict
// markers, the pull request's first. Nil when the integration cannot be made (see IntegrateTarget) or a conflict is
// binary.
func ConflictWorkspace(head, tip, base *rt.RuntimeSnapshot) []cstore.FileChange {
	merged := IntegrateTarget(base, head, tip)
	if merged == nil || merged.Binary {
		return nil
	}
	conflicting := map[string]bool{}
	for _, change := range merged.Conflicts {
		conflicting[change.Path] = true
	}
	workspace := make([]cstore.FileChange, len(merged.Changes))
	for i, change := range merged.Changes {
		if !conflicting[change.Path] {
			workspace[i] = change
			continue
		}
		content := strings.Join([]string{ConflictStart, sideText(snapshotFile(head, change.Path)), ConflictMiddle,
			sideText(snapshotFile(tip, change.Path)), ConflictEnd, ""}, "\n")
		workspace[i] = cstore.FileChange{Path: change.Path, Content: &content, Encoding: cstore.Utf8}
	}
	return workspace
}

// ReviewedPull is the pull request as a review runtime receives it: without the protection's approval count
// and the checks' execution identities, provider facts only merging and CI repair use.
func ReviewedPull(remote *cstore.RemotePull) *cstore.RemotePull {
	reviewed := *remote
	reviewed.RequiredApprovals = cstore.Nullable[float64]{}
	reviewed.Checks = make([]cstore.CiCheck, len(remote.Checks))
	for i, check := range remote.Checks {
		check.Execution = cstore.Nullable[string]{}
		reviewed.Checks[i] = check
	}
	return &reviewed
}

// flakyKept is how many flaky CI records a pull request keeps, the latest ones.
const flakyKept = 20

// ObservedFlaky is the pull request record next, as a read is about to record it, with each required CI that
// is flaky on its head added at: a check whose failure Milo re-ran on that head (the head's ciRerun) that the
// read shows passed in another execution than the one the re-run replaced, whoever re-ran it. A check already
// recorded for the head is not recorded again, and the latest flakyKept records are kept. Answers how many it
// added; with none, next is answered as it was.
func ObservedFlaky(next *jsjson.Object, at int64) (*jsjson.Object, int) {
	head, _ := deliveryrecords.Member(next, "remote", "headSha").(string)
	rerun := deliveryrecords.Member(next, "ciRerun")
	if head == "" || deliveryrecords.Member(rerun, "headSha") != head {
		return next, 0
	}
	recorded, _ := deliveryrecords.Member(next, "ciFlaky").([]any)
	records := slices.Clone(recorded)
	added := 0
	checks, _ := deliveryrecords.Member(next, "remote", "checks").([]any)
	for _, name := range deliveryrecords.Texts(deliveryrecords.Member(rerun, "names")) {
		index := slices.IndexFunc(checks, func(check any) bool {
			return deliveryrecords.Member(check, "name") == name && deliveryrecords.Member(check, "headSha") == head
		})
		if index < 0 || deliveryrecords.Member(checks[index], "status") != string(cstore.CiCheckStatusPassed) {
			continue
		}
		// The read may still show the very execution the re-run replaced; only another one is the re-run's result.
		replaced, known := deliveryrecords.Member(rerun, "replaced", name).(string)
		if execution, ok := deliveryrecords.Member(checks[index], "execution").(string); ok && known && execution == replaced {
			continue
		}
		if slices.ContainsFunc(records, func(record any) bool {
			return deliveryrecords.Member(record, "name") == name && deliveryrecords.Member(record, "headSha") == head
		}) {
			continue
		}
		records = append(records, jsjson.Obj("name", name, "headSha", head, "first", string(cstore.CiCheckStatusFailed),
			"rerun", string(cstore.CiCheckStatusPassed), "at", float64(at)))
		added++
	}
	if added == 0 {
		return next, 0
	}
	if len(records) > flakyKept {
		records = records[len(records)-flakyKept:]
	}
	return next.Set("ciFlaky", records), added
}

// FlakyOn are the names of the required CI recorded flaky on head of pull.
func FlakyOn(pull *cstore.PullsClass, head string) []string {
	var names []string
	for _, record := range pull.CiFlaky {
		if record.HeadSHA == head && !slices.Contains(names, record.Name) {
			names = append(names, record.Name)
		}
	}
	return names
}
