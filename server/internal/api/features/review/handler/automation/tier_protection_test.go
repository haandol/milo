package automation

import (
	"context"
	"slices"
	"testing"

	reviewdomain "github.com/haandol/milo/server/internal/api/features/review/domain"
	sourceport "github.com/haandol/milo/server/internal/connectors/source"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
)

// mergedCase is the recorded merge of the test's pull request, whose approvals and other conditions all hold.
func mergedCase(t *testing.T, test string) *jsjson.Object {
	t.Helper()
	return rpCaseOf(t, test, "merge", func(item *jsjson.Object) bool {
		return slices.ContainsFunc(rpList(item, "source"), func(entry any) bool { return rpText(entry, "operation") == "merge" })
	})
}

// protectedMerge merges the pull request of the recorded case while its provider requires protection approvals of
// it; beforeRecount runs right before Milo counts the approvals again, after the checks. It answers the pull
// request as Milo left it, how many merges the provider received and the merge's failure.
func protectedMerge(t *testing.T, item *jsjson.Object, protection float64, beforeRecount func(w *replayWorld, pullID string)) (*Pull, int, error) {
	t.Helper()
	w := newReplayWorld(t, jsjson.Obj("before", rpAt(item, "before"), "now", rpAt(item, "now"), "source", []any{}, "runner", []any{},
		"capabilities", rpAt(item, "capabilities")))
	args := rpAt(item, "args")
	pullID := rpText(args, "id")
	recorded := map[string]any{}
	for _, entry := range rpList(item, "source") {
		if operation := rpText(entry, "operation"); recorded[operation] == nil {
			recorded[operation] = rpAt(entry, "answer")
		}
	}
	merges, counts := 0, 0
	w.extra = func(ctx context.Context, operation string, _ []any, authorize sourceport.Authorize) (any, bool, error) {
		switch operation {
		case "pull":
			remote := recorded["pull"].(*jsjson.Object).Clone().Set("requiredApprovals", protection)
			if merges > 0 {
				remote.Set("state", "merged")
			}
			return remote, true, nil
		case "reviewState":
			if counts++; counts == 2 && beforeRecount != nil {
				beforeRecount(w, pullID)
			}
		case "merge":
			if err := authorize(ctx); err != nil {
				return nil, true, err
			}
			merges++
			return nil, true, nil
		}
		answer, ok := recorded[operation]
		return answer, ok, nil
	}
	_, err := w.automation.Merge(t.Context(), w.actor(rpAt(args, "actor")), rpText(args, "projectId"), pullID)
	return rpPull(t, w.object("pulls", pullID)), merges, err
}

// specs/merge-gate merge-finding-withdrawn-approval: only the provider can refuse the merge of an approval
// withdrawn after Milo counted it last, so nothing merges whose protection requires fewer approvals than its tier.
func TestAGitHubPullWhoseProtectionRequiresFewerApprovalsThanItsTierIsLeftToPeople(t *testing.T) {
	t.Parallel()
	const medium = "needs the protection count of qualified approvals for a medium PR"
	const high = "does not merge on github while the protection count is unknown"
	const codecommit = "does not merge on codecommit while the protection count is unknown"
	for _, c := range []struct {
		name, test string
		protection float64
		merges     int
	}{
		{"medium, none required", medium, 0, 0},
		{"medium, one required", medium, 1, 1},
		{"high, none required", high, 0, 0},
		{"high, one required", high, 1, 0},
		{"high, two required", high, 2, 1},
		// Milo's own approval rule, which the provider enforces, carries the tier's count.
		{"high on CodeCommit, no rule of the repository's own", codecommit, 0, 1},
	} {
		t.Run(c.name, func(t *testing.T) {
			t.Parallel()
			pull, merges, err := protectedMerge(t, mergedCase(t, c.test), c.protection, nil)
			if err != nil {
				t.Fatalf("the merge failed: %v", err)
			}
			reasoned := slices.Contains(pull.Value.MergeReasons, reviewdomain.TierUnprotected)
			state := cstore.PullMergeStateMerged
			if c.merges == 0 {
				state = cstore.Blocked
			}
			if merges != c.merges || pull.Value.MergeState != state || reasoned != (c.merges == 0) {
				t.Fatalf("%d merges, state %s, reasons %q", merges, pull.Value.MergeState, pull.Value.MergeReasons)
			}
		})
	}
}

// The protection count a concurrent read records below the tier's, after Milo's checks, sends nothing — also when
// the approvals the merge needs stay the same number.
func TestAProtectionCountLoweredAfterTheChecksSendsNoMerge(t *testing.T) {
	t.Parallel()
	item := mergedCase(t, "needs the protection count of qualified approvals for a medium PR")
	for name, recorded := range map[string]any{"lowered": 0.0, "unreadable": nil} {
		t.Run(name, func(t *testing.T) {
			t.Parallel()
			pull, merges, err := protectedMerge(t, item, 1, func(w *replayWorld, pullID string) {
				w.change(t.Context(), "pulls", pullID, func(pull *jsjson.Object) *jsjson.Object {
					remote, _ := pull.Object("remote")
					return pull.Set("remote", remote.Clone().Set("requiredApprovals", recorded))
				})
			})
			if codeOf(err) != domain.Conflict || merges != 0 || pull.Value.MergeState != cstore.Blocked {
				t.Fatalf("answered %v, %d merges, state %s, reasons %q", err, merges, pull.Value.MergeState, pull.Value.MergeReasons)
			}
		})
	}
}
