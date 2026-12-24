// Package factoryloophandler holds the factory-loop feature's services: the project evaluation cases kept from
// merged Milo pull requests.
package factoryloophandler

import (
	"context"
	"encoding/json"
	"math"

	"github.com/haandol/milo/server/internal/api/platform"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
)

// archiveReasonMax bounds an archive reason, in characters (code points), once trimmed.
const archiveReasonMax = 4_000

// maxSafeInteger is JavaScript's Number.MAX_SAFE_INTEGER.
const maxSafeInteger = 1<<53 - 1

// EvaluationCases are a project's evaluation cases: the executed-evidence scenarios of merged Milo pull
// requests. They are kept to compare execution methods with the same cases and the same scoring, never to gate
// a product change, and never added to the repository as tests.
type EvaluationCases struct {
	ctx *platform.Context
}

// NewEvaluationCases returns the evaluation cases service of the context.
func NewEvaluationCases(c *platform.Context) *EvaluationCases { return &EvaluationCases{ctx: c} }

func invalid() error { return domain.NewError(domain.InvalidInput) }

func record(raw json.RawMessage) (*jsjson.Object, error) {
	value, err := jsjson.ParseBytes(raw)
	object, ok := value.(*jsjson.Object)
	if err != nil || !ok {
		return nil, domain.NewError(domain.InternalError)
	}
	return object, nil
}

// member is an object's member, Undefined when it has none, as a spread copies it.
func member(object *jsjson.Object, key string) any {
	if value, ok := object.Get(key); ok {
		return value
	}
	return jsjson.Undefined{}
}

// elements is the array an object holds at path, nil when there is none.
func elements(object *jsjson.Object, path ...string) []any {
	for _, key := range path[:len(path)-1] {
		object, _ = object.Object(key)
	}
	values, _ := member(object, path[len(path)-1]).([]any)
	return values
}

// Preserve keeps every scenario of a merged Milo pull request that executed evidence proved, once per scenario,
// with what a replay needs — the scenario, its fixed probe and receipt, the source version, the merge commit,
// and the model and decisions the change was made under — and answers the cases it kept now, as stored.
// Scenarios met by a reading only, and pull requests Milo did not deliver for a request, add nothing.
func (e *EvaluationCases) Preserve(ctx context.Context, pull *cstore.PullsClass) ([]json.RawMessage, error) {
	c := e.ctx
	kept := []json.RawMessage{}
	if pull.Remote.State != cstore.RemotePullStateMerged {
		return kept, nil
	}
	raw, err := c.Store.Get(ctx, "runs", pull.RunID)
	if err != nil || raw == nil {
		return kept, err
	}
	var run cstore.RunsClass
	if err := cstore.Decode("runs", raw, &run); err != nil {
		return nil, err
	}
	if run.Kind != cstore.RunKindChange || run.RequestID == nil || *run.RequestID == "" {
		return kept, nil
	}
	stored, err := record(raw)
	if err != nil {
		return nil, err
	}
	scenarios := elements(stored, "analysisSnapshot", "workScope", "scenarios")
	probes := elements(stored, "evaluationProbes")
	var results []cstore.BusinessVerificationScenario
	if run.BusinessVerification != nil {
		results = run.BusinessVerification.Scenarios
	}
	resultRecords := elements(stored, "businessVerification", "scenarios")
	for i, result := range results {
		probe := find(probes, "scenarioId", result.ID)
		scenario := find(scenarios, "id", result.ID)
		receipt, _ := resultRecords[i].(*jsjson.Object).Object("probe")
		if result.Status != cstore.BenchmarkArmResultStatusPassed || result.Evidence == nil || *result.Evidence != cstore.Executed || receipt == nil ||
			probe == nil || scenario == nil {
			continue
		}
		id := platform.Hash(jsjson.Obj("evaluationCase", pull.ID, "scenario", result.ID, "run", run.ID))
		var saved json.RawMessage
		err := c.Store.Atomic(ctx, func(ctx context.Context) error {
			existing, err := c.Store.Get(ctx, "evaluationCases", id)
			if err != nil || existing != nil {
				return err
			}
			entity, err := c.Entity(pull.ProjectID, id)
			if err != nil {
				return err
			}
			var merged any
			if pull.Remote.MergeCommitSHA != nil {
				merged = *pull.Remote.MergeCommitSHA
			}
			object := entity.Object().Set("status", "active").Set("archived", nil).
				Set("requestId", *run.RequestID).Set("runId", run.ID).Set("pullId", pull.ID).
				Set("scenario", scenario).Set("probe", probe).Set("receipt", receipt).
				Set("sourceSha", member(stored, "sourceSha")).Set("mergedSha", merged).
				Set("baselineId", member(stored, "baselineId")).Set("ontologyId", member(stored, "ontologyId")).
				Set("decisionIds", member(stored, "decisionIds")).Set("decisionRevisions", member(stored, "decisionRevisions"))
			saved, err = c.Store.Put(ctx, "evaluationCases", jsjson.MustStringify(object), 0)
			return err
		})
		if err != nil {
			return nil, err
		}
		if saved != nil {
			kept = append(kept, saved)
		}
	}
	return kept, nil
}

// find is the first object of values whose key holds value; nil for none.
func find(values []any, key, value string) *jsjson.Object {
	for _, item := range values {
		if object, ok := item.(*jsjson.Object); ok {
			if found, ok := object.String(key); ok && found == value {
				return object
			}
		}
	}
	return nil
}

// archiveInput is what an archive request states: exactly the case revision the administrator saw, a positive
// safe integer, and a reason of 1 to 4,000 characters once trimmed.
type archiveInput struct {
	revision float64
	reason   string
}

func readArchive(raw any) (archiveInput, error) {
	object, ok := raw.(*jsjson.Object)
	if !ok || object == nil {
		return archiveInput{}, invalid()
	}
	for _, key := range object.Keys() {
		if key != "revision" && key != "reason" {
			return archiveInput{}, invalid()
		}
	}
	revision, ok := object.Number("revision")
	if !ok || revision != math.Trunc(revision) || revision <= 0 || revision > maxSafeInteger {
		return archiveInput{}, invalid()
	}
	reason, ok := object.String("reason")
	if !ok {
		return archiveInput{}, invalid()
	}
	reason = jsjson.Trim(reason)
	if length := jsjson.CodePoints(reason); length < 1 || length > archiveReasonMax {
		return archiveInput{}, invalid()
	}
	return archiveInput{revision: revision, reason: reason}, nil
}

// Archive lets an administrator archive an active case found inaccurate, at the revision they saw, with the
// reason, its project's secrets removed; earlier comparisons keep using it. raw is the request body as a JSON
// value: anything but exactly a revision and a reason is invalid_input, a case of another project not_found,
// and a changed or already archived one a conflict. Answers the case as stored.
func (e *EvaluationCases) Archive(ctx context.Context, actor *cstore.User, projectID, id string, raw any) (json.RawMessage, error) {
	c := e.ctx
	input, err := readArchive(raw)
	if err != nil {
		return nil, err
	}
	var saved json.RawMessage
	err = c.Write(ctx, actor.ID, projectID, "evaluation_case.archived", id, func(ctx context.Context) error {
		if _, err := c.Project(ctx, actor.ID, projectID, cstore.Admin); err != nil {
			return err
		}
		raw, err := c.Store.Require(ctx, "evaluationCases", id)
		if err != nil {
			return err
		}
		var current cstore.EvaluationCase
		if err := cstore.Decode("evaluationCases", raw, &current); err != nil {
			return err
		}
		if current.ProjectID != projectID {
			return domain.NewError(domain.NotFound)
		}
		if current.Revision != input.revision || current.Status != cstore.EvaluationCaseStatusActive {
			return domain.NewError(domain.Conflict)
		}
		reason, err := c.Store.Redact(ctx, projectID, input.reason)
		if err != nil {
			return err
		}
		object, err := record(raw)
		if err != nil {
			return err
		}
		object = object.Clone().Set("status", "archived").
			Set("archived", jsjson.Obj("actorId", actor.ID, "reason", reason, "at", c.Now())).
			Set("updatedAt", c.Now())
		saved, err = c.Store.Put(ctx, store.Kind("evaluationCases"), jsjson.MustStringify(object), int64(current.Revision))
		return err
	})
	if err != nil {
		return nil, err
	}
	return saved, nil
}
