package runshandler

import (
	"encoding/json"
	"testing"

	rt "github.com/haandol/milo/server/internal/contract/runtime"
	factorysettings "github.com/haandol/milo/server/internal/domain/factory"
	"github.com/haandol/milo/server/internal/jsjson"
)

// verifiedDraftCall is a recorded baseline whose run verified the project's definition draft, without a change
// the candidate itself proposes.
func verifiedDraftCall(t *testing.T) *jsjson.Object {
	t.Helper()
	for _, value := range items(at(candidateCalls(), "cases")) {
		item := value.(*jsjson.Object)
		args, _ := at(item, "args").(*jsjson.Object)
		candidate, _ := at(args, "candidate").(*jsjson.Object)
		result, _ := at(args, "result").(*jsjson.Object)
		if text(item, "call") != "accept" || candidate == nil || result == nil || text(candidate, "kind") != "baseline" ||
			len(recordedState(at(item, "before"))["factoryDrafts"]) == 0 || len(items(member(candidate, "changes"))) == 0 {
			continue
		}
		return item.Clone().Set("args", args.Clone().Set("candidate", candidate.Clone().Set("changes", []any{})))
	}
	t.Fatal("no recorded baseline that verified a definition draft")
	return nil
}

// The initialization pull request that commits the project's definition also brings the factory loop's, so both
// loops have a file to edit; a file the repository already has is the repository's.
func TestTheInitializationAddsTheFactoryLoopDefinitionOnlyWhenItIsMissing(t *testing.T) {
	t.Parallel()
	item := verifiedDraftCall(t)
	args := at(item, "args").(*jsjson.Object)
	for name, existing := range map[string]bool{"missing": false, "already there": true} {
		t.Run(name, func(t *testing.T) {
			t.Parallel()
			var snapshot rt.RuntimeSnapshot
			if err := json.Unmarshal([]byte(recordText(at(args, "snapshot"))), &snapshot); err != nil {
				t.Fatal(err)
			}
			candidate := at(args, "candidate").(*jsjson.Object)
			if existing {
				file := snapshot.Files[0]
				file.Path = factorysettings.FactoryLoopPath
				snapshot.Files = append(snapshot.Files, file)
				coverage := append([]any{}, items(member(candidate, "coverage"))...)
				candidate = candidate.Clone().Set("coverage", append(coverage,
					jsjson.Obj("path", factorysettings.FactoryLoopPath, "status", "analyzed", "reason", "Read.")))
			}
			r := newCandidateReplay(t, item, nil)
			result, _ := at(args, "result").(*jsjson.Object)
			if err := r.results.Accept(t.Context(), text(args, "id"), candidate, result, snapshot, false); err != nil {
				t.Fatal(err)
			}
			proposed := map[string]any{}
			for _, record := range r.records(t)["baselines"] {
				value, _ := jsjson.Parse(record)
				for _, change := range items(member(value.(*jsjson.Object), "changes")) {
					proposed[text(change, "path")] = field(change, "content")
				}
			}
			if proposed["MILO.md"] == nil {
				t.Fatalf("the verified definition is not proposed: %v", proposed)
			}
			content, added := proposed[factorysettings.FactoryLoopPath].(string)
			if added == existing {
				t.Fatalf("the factory loop's definition is proposed: %v", added)
			}
			if added {
				if parsed, problems := factorysettings.Parse(content, "factory", nil); parsed == nil {
					t.Fatalf("the proposed definition is refused: %v", problems)
				}
			}
		})
	}
}
