package factoryloophandler

import (
	"context"
	"encoding/json"
	"math"
	"slices"

	"github.com/haandol/milo/server/internal/api/platform"
	rt "github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
)

// strictInput is a request body that is an object holding no key but the allowed ones; anything else is
// invalid_input, as a strict zod object refuses it.
func strictInput(raw any, allowed ...string) (*jsjson.Object, error) {
	object, ok := raw.(*jsjson.Object)
	if !ok || object == nil {
		return nil, invalid()
	}
	for _, key := range object.Keys() {
		if !slices.Contains(allowed, key) {
			return nil, invalid()
		}
	}
	return object, nil
}

// safeInteger reports whether value is a JSON number that is a safe integer, as zod's int() requires.
func safeInteger(value any) (float64, bool) {
	number, ok := value.(float64)
	if !ok || math.IsNaN(number) || math.IsInf(number, 0) || number != math.Trunc(number) || math.Abs(number) > 1<<53-1 {
		return 0, false
	}
	return number, true
}

// positiveInteger is the object's member that must be a positive safe integer no greater than max (0: no
// bound); absent is invalid_input unless optional, and then answers nil.
func positiveInteger(object *jsjson.Object, key string, max float64, optional bool) (*float64, error) {
	value, ok := object.Get(key)
	if !ok || isUndefined(value) {
		if optional {
			return nil, nil
		}
		return nil, invalid()
	}
	number, ok := safeInteger(value)
	if !ok || number <= 0 || (max > 0 && number > max) {
		return nil, invalid()
	}
	return &number, nil
}

// requiredRaw is a stored record of the kind with its JSON object in stored key order; a missing one is
// not_found.
func requiredRaw[T any](ctx context.Context, s platform.StateStore, kind store.Kind, id string) (entry[T], error) {
	raw, err := s.Require(ctx, kind, id)
	if err != nil {
		return entry[T]{}, err
	}
	return entryOf[T](kind, raw)
}

// storedRaw is a stored record of the kind with its JSON object, a zero entry when there is none.
func storedRaw[T any](ctx context.Context, s platform.StateStore, kind store.Kind, id string) (entry[T], error) {
	raw, err := s.Get(ctx, kind, id)
	if err != nil || raw == nil {
		return entry[T]{}, err
	}
	return entryOf[T](kind, raw)
}

// put writes a record built as a JSON object at the expected revision and answers it as stored, decoded.
func put[T any](ctx context.Context, s platform.StateStore, kind store.Kind, object *jsjson.Object, expected float64) (entry[T], error) {
	raw, err := s.Put(ctx, kind, jsjson.MustStringify(object), int64(expected))
	if err != nil {
		return entry[T]{}, err
	}
	return entryOf[T](kind, raw)
}

// jsonOf is a Go value's JSON as a jsjson value.
func jsonOf(value any) any {
	data, err := json.Marshal(value)
	if err != nil {
		panic(err)
	}
	parsed, err := jsjson.ParseBytes(data)
	if err != nil {
		panic(err)
	}
	return parsed
}

// orNil is the string, nil for none.
func orNil(value *string) any {
	if value == nil {
		return nil
	}
	return *value
}

// valueOr is the pointed-to number, nil for none.
func numberOr(value *float64) any {
	if value == nil {
		return nil
	}
	return *value
}

// ownRequest is the project of the request the actor owns the work of.
func ownRequest(ctx context.Context, c *platform.Context, actorID, requestID string) (*cstore.Project, error) {
	request, err := required[cstore.WorkRequest](ctx, c.Store, "requests", requestID)
	if err != nil {
		return nil, err
	}
	return c.OwnRequest(ctx, actorID, request)
}

// workflowObject is a validated workflow as core's validateWorkflow builds it, in its key order.
func workflowObject(workflow rt.Workflow) *jsjson.Object {
	entries := make([]any, len(workflow.Entries))
	for i, entry := range workflow.Entries {
		entries[i] = jsjson.Obj("stage", string(entry.Stage), "stepId", entry.StepID)
	}
	steps := make([]any, len(workflow.Steps))
	for i, step := range workflow.Steps {
		steps[i] = jsjson.Obj("id", step.ID, "stage", string(step.Stage), "purpose", step.Purpose,
			"responsibility", step.Responsibility, "inputs", stringList(step.Inputs), "outputs", stringList(step.Outputs),
			"preconditions", jsjson.Texts(step.Preconditions), "requiredChecks", checksArray(step.RequiredChecks),
			"stopRules", jsjson.Texts(step.StopRules), "contextIds", stringList(step.ContextIDS), "ruleIds", stringList(step.RuleIDS),
			"adrPaths", stringList(step.AdrPaths), "decisionIds", stringList(step.DecisionIDS))
	}
	handoffs := make([]any, len(workflow.Handoffs))
	for i, handoff := range workflow.Handoffs {
		handoffs[i] = jsjson.Obj("from", handoff.From, "to", handoff.To, "artifacts", stringList(handoff.Artifacts))
	}
	object := jsjson.Obj("entries", entries, "steps", steps, "handoffs", handoffs)
	if references := workflow.References; references != nil {
		value := jsjson.Obj("baseline", jsjson.Obj("id", references.Baseline.ID, "revision", float64(references.Baseline.Revision),
			"sourceSha", references.Baseline.SourceSHA))
		if references.Ontology != nil {
			value.Set("ontology", jsjson.Obj("id", references.Ontology.ID, "revision", float64(references.Ontology.Revision)))
		}
		adrs := make([]any, len(references.Adrs))
		for i, evidence := range references.Adrs {
			adrs[i] = jsjson.Obj("path", evidence.Path, "digest", evidence.Digest, "quote", evidence.Quote)
		}
		decisions := make([]any, len(references.Decisions))
		for i, decision := range references.Decisions {
			decisions[i] = jsjson.Obj("id", decision.ID, "revision", float64(decision.Revision), "digest", decision.Digest)
		}
		value.Set("contextIds", stringList(references.ContextIDS)).Set("ruleIds", stringList(references.RuleIDS)).
			Set("adrs", adrs).Set("decisions", decisions)
		object.Set("references", value)
	}
	return object
}

// looseListed are the records of the kind in the project read as their contract type without the contract's
// validation, as the TypeScript server reads them: a pull request a reader only asks where it stands is read
// even when another part of it no longer matches the contract.
func looseListed[T any](ctx context.Context, s platform.StateStore, kind store.Kind, projectID *string) ([]*T, error) {
	raws, err := s.List(ctx, kind, projectID)
	if err != nil {
		return nil, err
	}
	out := make([]*T, 0, len(raws))
	for _, raw := range raws {
		var value T
		if err := json.Unmarshal(raw, &value); err != nil {
			return nil, err
		}
		out = append(out, &value)
	}
	return out, nil
}

// requireOwned is a record of the kind that must belong to the project (not_found otherwise, also when it is
// missing), checked before it is read as its contract type.
func requireOwned[T any](ctx context.Context, s platform.StateStore, kind store.Kind, id, projectID string) (entry[T], error) {
	raw, err := s.Require(ctx, kind, id)
	if err != nil {
		return entry[T]{}, err
	}
	object, err := record(raw)
	if err != nil {
		return entry[T]{}, err
	}
	if member(object, "projectId") != projectID {
		return entry[T]{}, fail(domain.NotFound)
	}
	return entryOf[T](kind, raw)
}
