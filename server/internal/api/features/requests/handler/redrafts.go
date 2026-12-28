package requestshandler

import (
	"context"
	"slices"
	"strings"

	"github.com/haandol/milo/server/internal/api/platform"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/jsjson"
)

// maxOpinion is the longest opinion a returned decision carries, in code points.
const maxOpinion = 4000

// opinionOf is the opinion a review's action carries: a return (changes requested or rejected) states one of 1 to
// maxOpinion code points that is not blank, and an approval states none.
func opinionOf(value any, stated bool, action string) (string, bool) {
	if action == Approve {
		return "", !stated
	}
	opinion, ok := textOf(value, 1, maxOpinion)
	opinion = strings.TrimSpace(opinion)
	return opinion, ok && opinion != ""
}

// Returned reports whether a decision waits for a new revision with the opinion it was returned with. One
// returned without an opinion, as before opinions were recorded, waits for a person.
func Returned(decision *cstore.Decision) bool {
	return decision.Opinion != nil &&
		(decision.Status == cstore.ChangesRequested || decision.Status == cstore.DecisionStatusRejected)
}

// PendingRedraft is the first returned decision of the request that Milo has yet to redraft by itself: no run
// started its redraft, whatever became of that run, and the request's limits did not refuse it. Nil without one.
func PendingRedraft(ctx context.Context, s platform.StateStore, request *cstore.WorkRequest, runs []*cstore.RunsClass) (*Decision, error) {
	returned, err := returnedDecisions(ctx, s, request)
	if err != nil {
		return nil, err
	}
	for _, decision := range returned {
		if !redrafted(decision.Value, runs) && !sameRedraft(request.RedraftRefused, decision.Value) {
			return &decision, nil
		}
	}
	return nil, nil
}

// RedraftTarget is the returned decision a decision run of the request admitted now redrafts: the first that no
// run redrafted yet or, when a person starts one again after a failure, the first returned one. Nil without a
// returned decision.
func RedraftTarget(ctx context.Context, s platform.StateStore, request *cstore.WorkRequest, runs []*cstore.RunsClass) (*Decision, error) {
	returned, err := returnedDecisions(ctx, s, request)
	if err != nil || len(returned) == 0 {
		return nil, err
	}
	for _, decision := range returned {
		if !redrafted(decision.Value, runs) {
			return &decision, nil
		}
	}
	return &returned[0], nil
}

// Redrafts reports whether a run's redraft is still of the decision as it stands: returned, at the revision its
// return made. A decision approved, revised or returned again since then is not.
func Redrafts(run *cstore.RunsClass, decision *cstore.Decision) bool {
	return Returned(decision) && sameRedraft(run.Redraft, decision)
}

// RecordRefusedRedraft records on the request that its limits refused the redraft pending now, so the request
// shows why its candidate stays returned and no later pass tries it again. The returned decision and its opinion
// stay as they are, and a request without a pending redraft does too. The writes are the caller's transaction's.
func RecordRefusedRedraft(ctx context.Context, c *platform.Context, requestID string) error {
	request, err := requireRecord[cstore.WorkRequest](ctx, c.Store, "requests", requestID)
	if err != nil {
		return err
	}
	runs, err := listRecords[cstore.RunsClass](ctx, c.Store, "runs", &request.Value.ProjectID)
	if err != nil {
		return err
	}
	values := make([]*cstore.RunsClass, 0, len(runs))
	for _, run := range runs {
		if run.Value.RequestID != nil && *run.Value.RequestID == requestID {
			values = append(values, run.Value)
		}
	}
	pending, err := PendingRedraft(ctx, c.Store, request.Value, values)
	if err != nil || pending == nil {
		return err
	}
	_, err = putRecord[cstore.WorkRequest](ctx, c.Store, "requests", request.Object.Clone().
		Set("redraftRefused", jsjson.Obj("decisionId", pending.Value.ID, "revision", pending.Value.Revision)).
		Set("updatedAt", c.Now()), request.Value.Revision)
	return err
}

func returnedDecisions(ctx context.Context, s platform.StateStore, request *cstore.WorkRequest) ([]Decision, error) {
	var returned []Decision
	for _, id := range request.DecisionIDS {
		decision, err := requireRecord[cstore.Decision](ctx, s, "decisions", id)
		if err != nil {
			return nil, err
		}
		if Returned(decision.Value) {
			returned = append(returned, decision)
		}
	}
	return returned, nil
}

func redrafted(decision *cstore.Decision, runs []*cstore.RunsClass) bool {
	return slices.ContainsFunc(runs, func(run *cstore.RunsClass) bool { return sameRedraft(run.Redraft, decision) })
}

func sameRedraft(redraft *cstore.DecisionRedraft, decision *cstore.Decision) bool {
	return redraft != nil && redraft.DecisionID == decision.ID && redraft.Revision == decision.Revision
}
