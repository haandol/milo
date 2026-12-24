package deliveryhandler

import (
	"context"
	"testing"

	sourceport "github.com/haandol/milo/server/internal/connectors/source"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/jsjson"
)

// The rules below are ones no recorded call reaches (the control pass or a person's reopening makes them), so
// each test starts from a recorded call's records, changed as the rule's situation needs, and checks the outcome
// the rule states against what the TypeScript call recorded.

// readBackOfACommit is a recorded settleCommit call that read an unclear integration or CI repair commit back
// and recorded it, with the head the read confirmed.
func readBackOfACommit(t *testing.T) (*jsjson.Object, string) {
	t.Helper()
	for _, value := range list(services, "cases") {
		item := value.(*jsjson.Object)
		if text(item, "call") != "settleCommit" || at(item, "failure") != nil || at(item, "result") == nil || injected(item) {
			continue
		}
		id := text(item, "args", "operationId")
		after := recordedSet(state(at(item, "after")))
		receipt, _ := jsjson.Parse(after["operations"][id])
		result, _ := jsjson.Parse(text(receipt, "result"))
		if head := text(result, "headSha"); text(receipt, "state") == "confirmed" && head != "" {
			return item, head
		}
	}
	t.Fatal("no recorded read-back of a commit")
	return nil, ""
}

// confirmedReceipt edits the recorded call's receipt into one the provider confirmed with head as its result,
// changed further by more.
func confirmedReceipt(item *jsjson.Object, head string, more func(*jsjson.Object)) func(string, *jsjson.Object) {
	return func(kind string, record *jsjson.Object) {
		if kind == "operations" && text(record, "id") == text(item, "args", "operationId") {
			record.Set("state", "confirmed").Set("result", asJSON(jsjson.Obj("headSha", head)))
			if more != nil {
				more(record)
			}
		}
	}
}

// tests/unconfirmed-outcomes.test.ts, tests/dispatch-tick-duties.test.ts: a commit the provider confirmed whose
// head its pull request does not record yet (its record was lost) is read back and recorded as Milo's head,
// exactly as the read-back of an unclear one records it; the receipt keeps its confirmed result.
func TestSettleCommitRecordsAConfirmedCommitItsPullLacks(t *testing.T) {
	item, head := readBackOfACommit(t)
	r := newEditedReplay(t, item, confirmedReceipt(item, head, nil))
	id := text(item, "args", "operationId")
	before, err := r.store.Require(t.Context(), "operations", id)
	if err != nil {
		t.Fatal(err)
	}
	pull, err := r.call(t, item)
	if err != nil {
		t.Fatal(err)
	}
	if pull == nil {
		t.Fatal("no pull request recorded")
	}
	after := recordedSet(state(at(item, "after")))
	got := r.records(t)
	for id, body := range after["pulls"] {
		if normalized("pulls", got["pulls"][id]) != normalized("pulls", body) {
			t.Errorf("pull %s:\n%s\nwant\n%s", id, got["pulls"][id], body)
		}
	}
	if got["operations"][id] != string(before) {
		t.Errorf("the confirmed receipt changed:\n%s\nwant\n%s", got["operations"][id], before)
	}
}

// tests/unclear-write-outcomes.test.ts: an administrator's settlement is a confirmed commit's outcome, and a
// confirmed head the pull request records already, or the head the commit was written onto, needs no read:
// nothing is read or written and no pull request is answered.
func TestSettleCommitLeavesASettledOrRecordedConfirmedCommit(t *testing.T) {
	item, head := readBackOfACommit(t)
	receipt, _ := jsjson.Parse(recordedSet(state(at(item, "before")))["operations"][text(item, "args", "operationId")])
	pullID := text(receipt, "targetId")
	cases := map[string]func(string, *jsjson.Object){
		"settled by an administrator": confirmedReceipt(item, head, func(record *jsjson.Object) {
			record.Set("settlement", jsjson.Obj("actorId", "admin", "at", 1, "reason", "checked", "outcome", "unidentified"))
		}),
		"recorded already": confirmedReceipt(item, head, nil),
		"onto its own head": confirmedReceipt(item, head, func(record *jsjson.Object) {
			intent := at(record, "intent").(*jsjson.Object)
			record.Set("result", asJSON(jsjson.Obj("headSha", at(intent, "head"))))
		}),
	}
	for name, edit := range cases {
		t.Run(name, func(t *testing.T) {
			r := newEditedReplay(t, item, func(kind string, record *jsjson.Object) {
				edit(kind, record)
				if name == "recorded already" && kind == "pulls" && text(record, "id") == pullID {
					heads := append(list(record, "publishedHeads"), head)
					record.Set("publishedHeads", heads)
				}
			})
			r.source.entries = nil
			before := r.records(t)
			pull, err := r.delivery.SettleCommit(t.Context(), r.actor(t, text(item, "args", "actor")), text(item, "args", "projectId"),
				text(item, "args", "operationId"))
			if err != nil || pull != nil {
				t.Fatalf("answered %v, %v; want nothing", pull, err)
			}
			if len(r.source.missed) > 0 {
				t.Fatalf("read the provider: %v", r.source.missed)
			}
			if got := r.records(t); asJSON(canonicalRecords(got)) != asJSON(canonicalRecords(before)) {
				t.Fatal("the store changed")
			}
		})
	}
}

func canonicalRecords(records map[string]map[string]string) *jsjson.Object {
	object := jsjson.NewObject()
	for _, kind := range serviceKinds {
		for id, body := range records[kind] {
			object.Set(kind+"/"+id, body)
		}
	}
	sorted, _ := jsjson.Parse(canonical(object))
	return sorted.(*jsjson.Object)
}

// pullAnswers answers the pull request reads of a refresh with what is set; every other call fails the test.
type pullAnswers struct {
	sourceport.Port
	remote *cstore.RemotePull
}

func (p *pullAnswers) Pull(_ context.Context, _ sourceport.Target, _ sourceport.Credential, _ string) (*cstore.RemotePull, error) {
	copied := *p.remote
	return &copied, nil
}

// tests/delivery-contract.test.ts ("a pull request of a logical change that a later one superseded, which a
// person reopens"): Milo's closed pull request that a later one of the same logical change superseded keeps its
// closed record when the provider shows it open again, so it never becomes the logical change's open pull request
// beside the later one; a merge of it is recorded as any read records it (merged, no reasons) and followed up
// once.
func TestRefreshKeepsASupersededPullClosedAndRecordsItsMerge(t *testing.T) {
	item := firstPublication(t)
	after := recordedSet(state(at(item, "after")))
	var earlierID string
	var remote cstore.RemotePull
	for id, body := range after["pulls"] {
		earlierID = id
		value, _ := jsjson.Parse(body)
		remote = decoded[cstore.RemotePull](t, at(value, "remote"))
	}
	seeded := jsjson.NewObject()
	seeded.Set("before", at(item, "after")).Set("now", at(item, "now")).Set("source", []any{}).Set("waits", []any{})
	r := newEditedReplay(t, seeded, func(kind string, record *jsjson.Object) {
		if kind == "pulls" && text(record, "id") == earlierID {
			closed := at(record, "remote").(*jsjson.Object).Clone().Set("state", "closed")
			record.Set("remote", closed).Set("mergeState", "not_requested")
		}
	})
	// The later pull request of the same logical change.
	err := r.store.Atomic(t.Context(), func(ctx context.Context) error {
		raw, err := r.store.Require(ctx, "pulls", earlierID)
		if err != nil {
			return err
		}
		earlier, _ := jsjson.ParseBytes(raw)
		later := earlier.(*jsjson.Object).Clone()
		createdAt, _ := later.Number("createdAt")
		laterRemote := at(later, "remote").(*jsjson.Object).Clone().Set("state", "open").Set("remoteId", "later-remote")
		later.Set("id", "later-pull").Set("revision", 0).Set("createdAt", createdAt+1).Set("remote", laterRemote)
		_, err = r.store.Put(ctx, "pulls", jsjson.MustStringify(later), 0)
		return err
	})
	if err != nil {
		t.Fatal(err)
	}
	actor := r.actor(t, text(item, "args", "actor"))
	projectID := text(item, "args", "projectId")
	reopened := remote
	reopened.State = cstore.Open
	source := &pullAnswers{remote: &reopened}
	r.ctx = newContext(t, r, source)
	r.delivery = r.newDelivery(r.ctx)
	before := r.records(t)
	pull, err := r.delivery.Refresh(t.Context(), actor, projectID, earlierID)
	if err != nil {
		t.Fatal(err)
	}
	if pull.Value.Remote.State != cstore.RemotePullStateClosed || asJSON(canonicalRecords(r.records(t))) != asJSON(canonicalRecords(before)) {
		t.Fatalf("a reopened superseded pull request was recorded: %s", asJSON(pull.Object))
	}
	merged := remote
	merged.State = cstore.RemotePullStateMerged
	source.remote = &merged
	pull, err = r.delivery.Refresh(t.Context(), actor, projectID, earlierID)
	if err != nil {
		t.Fatal(err)
	}
	if pull.Value.Remote.State != cstore.RemotePullStateMerged || pull.Value.MergeState != cstore.PullMergeStateMerged ||
		len(pull.Value.MergeReasons) != 0 {
		t.Fatalf("the merge was not recorded: %s", asJSON(pull.Object))
	}
	if _, err := r.delivery.Refresh(t.Context(), actor, projectID, earlierID); err != nil {
		t.Fatal(err)
	}
	var followed []string
	for _, call := range r.hooks {
		if call.hook == "onMerged" {
			followed = append(followed, asJSON(call.args))
		}
	}
	if want := asJSON(jsjson.Obj("pull", earlierID, "first", true)); len(followed) != 1 || followed[0] != want {
		t.Fatalf("followed %v, want once %s", followed, want)
	}
	later, err := r.store.Require(t.Context(), "pulls", "later-pull")
	if err != nil || text(must(jsjson.ParseBytes(later)), "remote", "state") != "open" {
		t.Fatalf("the later pull request changed: %s %v", later, err)
	}
}

func must(value any, err error) any {
	if err != nil {
		panic(err)
	}
	return value
}
