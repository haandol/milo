package platform

import (
	"context"
	"encoding/json"
	"slices"

	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/runcost"
	"github.com/haandol/milo/server/internal/jsjson"
)

// A run's cost estimate is frozen by the write that ends it, whichever feature writes that end: every run write
// goes through a context's store, which keeps the rule below, so no path that ends a run can leave it out or
// fill it in later at other prices.
//
//   - A write that ends a run — its record ended (completed, failed or cancelled) while the stored one is not, or
//     there is none — sets costEstimate to the estimate at the context's prices now, or removes it while a price
//     is unset.
//   - A write of a run that stays ended keeps the stored estimate (or its absence), whatever the writer sent.
//   - A write of a run that is not ended removes it: a resumed run is estimated again when it ends again.
//
// Each run a write ended is reported to RunEnded once the outermost transaction it was written in committed.

const costEstimateKey = "costEstimate"

// runEndsKey marks a transaction opened through a context's store; its value collects the runs it ended.
type runEndsKey struct{}

// runEnds are the runs a transaction ended, in the order it ended them, each as its last write in the
// transaction left it.
type runEnds struct {
	ids    []string
	latest map[string]json.RawMessage
}

func newRunEnds() *runEnds { return &runEnds{latest: map[string]json.RawMessage{}} }

// written follows one committed-to-be write of a run: an end adds it, a later write of a run it ended replaces
// what is reported of it, and one that leaves it not ended any more takes it out.
func (e *runEnds) written(id string, stored json.RawMessage, ends, ended bool) {
	_, known := e.latest[id]
	switch {
	case ends && !known:
		e.ids = append(e.ids, id)
		e.latest[id] = stored
	case known && ended:
		e.latest[id] = stored
	case known:
		delete(e.latest, id)
		e.ids = slices.DeleteFunc(e.ids, func(other string) bool { return other == id })
	}
}

func (e *runEnds) runs() []json.RawMessage {
	runs := make([]json.RawMessage, len(e.ids))
	for i, id := range e.ids {
		runs[i] = e.latest[id]
	}
	return runs
}

// runWrite is a run write under the rule above: the record to write, its id, whether the write ends the run, and
// whether the record is ended.
type runWrite struct {
	value       json.RawMessage
	id          string
	ends, ended bool
}

// frozenCost is value, a run record about to be written, under the rule above. A record it cannot read is
// written as it is.
func (c *Context) frozenCost(ctx context.Context, state StateStore, value json.RawMessage) (runWrite, error) {
	object, err := record(value)
	if err != nil {
		return runWrite{value: value}, nil
	}
	id, _ := object.String("id")
	status, _ := object.String("status")
	if !domain.RunEnded(cstore.RunStatus(status)) {
		if !object.Has(costEstimateKey) {
			return runWrite{value: value, id: id}, nil
		}
		object = object.Clone()
		object.Delete(costEstimateKey)
		return runWrite{value: jsjson.MustStringify(object), id: id}, nil
	}
	stored, err := state.Get(ctx, "runs", id)
	if err != nil {
		return runWrite{}, err
	}
	if stored != nil {
		previous, err := record(stored)
		if err != nil {
			return runWrite{}, err
		}
		if previousStatus, _ := previous.String("status"); domain.RunEnded(cstore.RunStatus(previousStatus)) {
			kept, _ := previous.Get(costEstimateKey)
			return runWrite{value: withCostEstimate(object, value, kept), id: id, ended: true}, nil
		}
	}
	run, err := decode[cstore.RunsClass]("runs", value)
	if err != nil {
		return runWrite{value: value, id: id, ends: true, ended: true}, nil
	}
	var estimate any
	if frozen := runcost.Estimate(run, c.Prices, float64(c.Now())); frozen != nil {
		estimate = jsjson.Obj("usd", frozen.Usd, "prices", jsjson.Obj(
			"inputPerMillion", frozen.Prices.InputPerMillion,
			"cachedInputPerMillion", frozen.Prices.CachedInputPerMillion,
			"outputPerMillion", frozen.Prices.OutputPerMillion,
			"runtimePerHour", frozen.Prices.RuntimePerHour), "at", frozen.At)
	}
	return runWrite{value: withCostEstimate(object, value, estimate), id: id, ends: true, ended: true}, nil
}

// withCostEstimate is the record object (whose encoding is value) with its estimate set to estimate, or
// removed when estimate is nil; value itself when that changes nothing.
func withCostEstimate(object *jsjson.Object, value json.RawMessage, estimate any) json.RawMessage {
	current, has := object.Get(costEstimateKey)
	if estimate == nil {
		if !has {
			return value
		}
		object = object.Clone()
		object.Delete(costEstimateKey)
		return jsjson.MustStringify(object)
	}
	if has && string(jsjson.MustStringify(current)) == string(jsjson.MustStringify(estimate)) {
		return value
	}
	return jsjson.MustStringify(object.Clone().Set(costEstimateKey, estimate))
}

// putRun writes a run record under the rule above and collects it when the write ended it.
func (s snapshotState) putRun(ctx context.Context, value json.RawMessage, expected int64) (json.RawMessage, error) {
	write, err := s.owner.frozenCost(ctx, s.StateStore, value)
	if err != nil {
		return nil, err
	}
	stored, err := s.snapshot.Put(ctx, "runs", write.value, expected)
	if err != nil {
		return nil, err
	}
	if pending, ok := ctx.Value(runEndsKey{}).(*runEnds); ok {
		pending.written(write.id, stored, write.ends, write.ended)
	} else if write.ends {
		// A transaction opened outside the context's store: its commit is not seen here.
		s.owner.reportEnds(ctx, []json.RawMessage{stored})
	}
	return stored, nil
}

// atomic runs operation in a transaction of the store; the outermost one reports the runs it ended once it
// committed, and a retried attempt reports only what it wrote.
func (s snapshotState) atomic(ctx context.Context, operation func(ctx context.Context) error) error {
	if _, nested := ctx.Value(runEndsKey{}).(*runEnds); nested {
		return s.snapshot.Atomic(ctx, operation)
	}
	var pending *runEnds
	err := s.snapshot.Atomic(ctx, func(ctx context.Context) error {
		pending = newRunEnds()
		return operation(context.WithValue(ctx, runEndsKey{}, pending))
	})
	if err == nil && pending != nil {
		s.owner.reportEnds(ctx, pending.runs())
	}
	return err
}

// reportEnds hands each ended run to RunEnded. Observation only: it never fails the write that ended it.
func (c *Context) reportEnds(ctx context.Context, runs []json.RawMessage) {
	if c.RunEnded == nil {
		return
	}
	for _, raw := range runs {
		func() {
			defer func() { _ = recover() }()
			run, err := decode[cstore.RunsClass]("runs", raw)
			if err == nil {
				c.RunEnded(ctx, run)
			}
		}()
	}
}
