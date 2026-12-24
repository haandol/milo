package automation

import (
	"context"
	"testing"

	deliveryhandler "github.com/haandol/milo/server/internal/api/features/delivery/handler"
	"github.com/haandol/milo/server/internal/api/features/delivery/records"
	"github.com/haandol/milo/server/internal/api/platform/ports"
	sourceport "github.com/haandol/milo/server/internal/connectors/source"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
)

// After a merge whose answer was lost stays unclear while its pull request reads open, an administrator who
// checked the provider settles it as not applied; the read right before refuses the settlement while it fails
// or shows the merge landed or queued, and once settled Milo merges the head again.
func TestAnUnclearMergeIsSettledAsNotAppliedOnlyWhileTheProviderShowsNoMerge(t *testing.T) {
	held := rpCaseOf(t, "sends no merge of the head for other approvers while an earlier one stays unclear", "merge",
		func(item *jsjson.Object) bool { return rpAt(item, "failure") == nil })
	w := rpAfter(t, held)
	ctx := t.Context()
	args := rpAt(held, "args")
	projectID, pullID := rpText(args, "projectId"), rpText(args, "id")
	admin := w.actor(rpAt(args, "actor"))
	var receipt *jsjson.Object
	for _, operation := range w.objects("operations", projectID) {
		if rpText(operation, "kind") == "merge" && rpText(operation, "state") == "unknown" {
			receipt = operation
		}
	}
	if receipt == nil {
		t.Fatal("no unclear merge to settle")
	}
	id, revision := rpText(receipt, "id"), rpNumber(rpAt(receipt, "revision"))

	// The provider: the pull request as stored, merged, queued or unreadable as a case sets it; the other reads
	// as the held merge's provider answered them; a merge lands once it is authorized.
	shows, readFails, merges := "open", false, 0
	recorded := map[string]any{}
	for _, entry := range rpList(held, "source") {
		recorded[rpText(entry, "operation")] = rpAt(entry, "answer")
	}
	w.extra = func(ctx context.Context, operation string, _ []any, authorize sourceport.Authorize) (any, bool, error) {
		switch operation {
		case "pull":
			if readFails {
				return nil, true, domain.NewError(domain.ProviderUnavailable)
			}
			remote, _ := w.object("pulls", pullID).Object("remote")
			remote = remote.Clone().Set("mergeQueued", shows == "queued")
			if shows == "merged" {
				remote.Set("state", "merged")
			}
			return remote, true, nil
		case "merge":
			if err := authorize(ctx); err != nil {
				return nil, true, err
			}
			merges++
			shows = "merged"
			return nil, true, nil
		}
		answer, ok := recorded[operation]
		return answer, ok, nil
	}
	contributor := w.contributor(projectID, "contributor")
	settle := func(actor *cstore.User, revision float64, outcome cstore.WriteSettlementOutcome) error {
		_, err := w.delivery.SettleWrite(ctx, actor, projectID, id, deliveryhandler.SettleWriteInput{
			Revision: revision, Reason: "공급자에서 PR이 열려 있고 병합되지 않았음을 확인했습니다.", Outcome: outcome})
		return err
	}

	before := rpJSON(w.object("operations", id))
	for _, refused := range []struct {
		name      string
		actor     *cstore.User
		revision  float64
		outcome   cstore.WriteSettlementOutcome
		shows     string
		readFails bool
		code      domain.Code
	}{
		{"by a contributor", contributor, revision, "", "open", false, ""},
		{"at a revision the administrator did not review", admin, revision + 1, "", "open", false, domain.Conflict},
		{"as applied with no commit of its own", admin, revision, cstore.Unidentified, "open", false, domain.InvalidInput},
		{"while the read fails", admin, revision, "", "open", true, domain.ProviderUnavailable},
		{"while the read shows it merged", admin, revision, "", "merged", false, domain.Conflict},
		{"while the read shows it queued", admin, revision, "", "queued", false, domain.Conflict},
	} {
		shows, readFails = refused.shows, refused.readFails
		err := settle(refused.actor, refused.revision, refused.outcome)
		if err == nil || (refused.code != "" && codeOf(err) != refused.code) {
			t.Errorf("settling %s answered %v, want %s", refused.name, err, refused.code)
		}
		if after := rpJSON(w.object("operations", id)); after != before {
			t.Errorf("settling %s changed the receipt to %s", refused.name, after)
		}
	}
	shows, readFails = "open", false
	// The merge's request may still land until it was last recorded ports.StoppedAdmissionMS ago.
	w.now = int64(rpNumber(rpAt(receipt, "updatedAt"))) + ports.StoppedAdmissionMS - 1
	if err := settle(admin, revision, ""); codeOf(err) != domain.NotReady {
		t.Errorf("settling a merge that may still land answered %v, want not_ready", err)
	}
	if after := rpJSON(w.object("operations", id)); after != before {
		t.Errorf("settling a merge that may still land changed the receipt to %s", after)
	}
	w.now++
	if merges != 0 {
		t.Fatalf("%d merges sent while settling", merges)
	}

	if err := settle(admin, revision, ""); err != nil {
		t.Fatalf("settling the merge failed: %v", err)
	}
	settled := w.object("operations", id)
	if rpText(settled, "state") != "failed" || rpText(settled, "settlement", "actorId") != admin.ID ||
		rpText(settled, "settlement", "outcome") != "not_applied" || rpText(settled, "settlement", "reason") == "" {
		t.Errorf("settled receipt %s", rpJSON(settled))
	}
	history, err := w.store.RecentHistory(ctx, projectID, 20)
	if err != nil {
		t.Fatal(err)
	}
	audited := false
	for _, entry := range history {
		audited = audited || (entry.Action == "external.settled_not_applied" && entry.TargetID == id && entry.ActorID == admin.ID)
	}
	if !audited {
		t.Errorf("no settlement audited: %+v", history)
	}
	if err := settle(admin, rpNumber(rpAt(settled, "revision")), ""); codeOf(err) != domain.NotReady {
		t.Errorf("settling the settled merge again answered %v, want not_ready", err)
	}

	merged, err := w.automation.Merge(ctx, admin, projectID, pullID)
	if err != nil {
		t.Fatalf("the merge after the settlement failed: %v", err)
	}
	if merges != 1 || rpText(merged.Object, "mergeState") != "merged" {
		t.Errorf("%d merges sent, merge state %s; want one merge that landed", merges, rpText(merged.Object, "mergeState"))
	}
}

// A merge an administrator settled as not applied is no merge of Milo's: when a person merges the pull request
// afterwards, the merge is recorded as theirs.
func TestAPersonsMergeAfterASettledMergeIsRecordedAsTheirs(t *testing.T) {
	held := rpCaseOf(t, "sends no merge of the head for other approvers while an earlier one stays unclear", "merge",
		func(item *jsjson.Object) bool { return rpAt(item, "failure") == nil })
	w := rpAfter(t, held)
	ctx := t.Context()
	args := rpAt(held, "args")
	projectID, pullID := rpText(args, "projectId"), rpText(args, "id")
	admin := w.actor(rpAt(args, "actor"))
	provider := &scriptedProvider{w: w, pullID: pullID, probe: probeOf(held), edit: func(remote *jsjson.Object) *jsjson.Object { return remote }}
	w.extra = provider.answer
	for _, operation := range w.objects("operations", projectID) {
		if rpText(operation, "kind") != "merge" || rpText(operation, "state") != "unknown" {
			continue
		}
		w.now = max(w.now, int64(rpNumber(rpAt(operation, "updatedAt")))+ports.StoppedAdmissionMS)
		if _, err := w.delivery.SettleWrite(ctx, admin, projectID, rpText(operation, "id"), deliveryhandler.SettleWriteInput{
			Revision: rpNumber(rpAt(operation, "revision")), Reason: "공급자에서 병합되지 않았음을 확인했습니다."}); err != nil {
			t.Fatalf("settling the merge failed: %v", err)
		}
	}
	w.change(ctx, "pulls", pullID, func(pull *jsjson.Object) *jsjson.Object {
		remote, _ := pull.Object("remote")
		return pull.Set("remote", remote.Clone().Set("state", "merged"))
	})
	pull, err := deliveryrecords.Require[cstore.PullsClass](ctx, w.ctx, "pulls", pullID)
	if err != nil {
		t.Fatal(err)
	}
	if err := w.automation.RecordMerge(ctx, pull); err != nil {
		t.Fatal(err)
	}
	if by := rpText(w.object("pulls", pullID), "mergedBy", "by"); by != "person" {
		t.Errorf("merged by %q, want person", by)
	}
	if len(provider.writes) != 0 {
		t.Errorf("provider writes %q, want none", provider.writes)
	}
}
