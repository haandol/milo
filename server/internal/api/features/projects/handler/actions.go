// Package projectshandler holds the projects feature's services: external writes under receipts that are read
// back and never sent twice, and the approval of decisions with their prerequisites.
package projectshandler

import (
	"context"
	"encoding/json"
	"errors"
	"math"
	"strconv"

	"github.com/haandol/milo/server/internal/api/platform"
	sourceport "github.com/haandol/milo/server/internal/connectors/source"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
)

func fail(code domain.Code) error { return domain.NewError(code) }

func codeOf(err error) domain.Code {
	var public *domain.Error
	if errors.As(err, &public) {
		return public.Code
	}
	return ""
}

func decode[T any](kind store.Kind, raw json.RawMessage) (*T, error) {
	var value T
	if err := cstore.Decode(string(kind), raw, &value); err != nil {
		return nil, err
	}
	return &value, nil
}

func record(raw json.RawMessage) (*jsjson.Object, error) {
	value, err := jsjson.ParseBytes(raw)
	object, ok := value.(*jsjson.Object)
	if err != nil || !ok {
		return nil, fail(domain.InternalError)
	}
	return object, nil
}

// MayHaveApplied reports whether an admitted write may have reached the provider: it is not released, or it
// started transmission and no administrator settled it as not applied since, and the provider did not
// certainly refuse it. Only such a write is settled by reads alone.
func MayHaveApplied(operation *cstore.Operation) bool {
	_, settled := operation.Settlement.Get()
	refused := operation.Refused != nil && *operation.Refused
	return operation.State != cstore.OperationStateFailed || (operation.TransmissionStarted && !settled && !refused)
}

// ReceiptID is the id of the receipt of a project's write of one kind and key.
func ReceiptID(projectID string, kind cstore.OperationKind, key string) string {
	return platform.Hash(projectID + ":" + string(kind) + ":" + key)
}

// Actions performs a project's external writes under receipts: once a write is admitted, recovery may read its
// outcome but never sends it again.
type Actions struct {
	ctx *platform.Context
}

// NewActions returns the external writes of the context.
func NewActions(c *platform.Context) *Actions { return &Actions{ctx: c} }

// operation is a receipt as read: its contract fields and its record in stored key order.
func (a *Actions) operation(ctx context.Context, id string, required bool) (*cstore.Operation, *jsjson.Object, error) {
	var raw json.RawMessage
	var err error
	if required {
		raw, err = a.ctx.Store.Require(ctx, "operations", id)
	} else {
		raw, err = a.ctx.Store.Get(ctx, "operations", id)
	}
	if err != nil || raw == nil {
		return nil, nil, err
	}
	operation, err := decode[cstore.Operation]("operations", raw)
	if err != nil {
		return nil, nil, err
	}
	object, err := record(raw)
	if err != nil {
		return nil, nil, err
	}
	return operation, object, nil
}

func (a *Actions) put(ctx context.Context, object *jsjson.Object, expected float64) (int64, error) {
	stored, err := a.ctx.Store.Put(ctx, "operations", jsjson.MustStringify(object), int64(expected))
	if err != nil {
		return 0, err
	}
	value, err := record(stored)
	if err != nil {
		return 0, err
	}
	revision, _ := value.Number("revision")
	return int64(revision), nil
}

// Sequenced is the key of the next write in base's sequence (`base:1`, `base:2`, …): the first whose receipt
// is not confirmed. A confirmed receipt is a write that is done, so the same write made again for a later
// decision gets its own receipt; one that is still unclear keeps its key, so it is read back and never sent
// again.
func (a *Actions) Sequenced(ctx context.Context, projectID string, kind cstore.OperationKind, base string) (string, error) {
	for step := 1; ; step++ {
		key := base + ":" + strconv.Itoa(step)
		operation, _, err := a.operation(ctx, ReceiptID(projectID, kind, key), false)
		if err != nil {
			return "", err
		}
		if operation == nil || operation.State != cstore.OperationStateConfirmed {
			return key, nil
		}
	}
}

// Write is one external write a project makes under its receipt.
type Write[T any] struct {
	Actor       *cstore.User
	ProjectID   string
	Kind        cstore.OperationKind
	Key         string
	TargetID    string
	Fingerprint string
	// Guard runs in the admitting transaction and again right before transmission.
	Guard func(ctx context.Context) error
	// Mutate sends the write; it calls authorize right before transmission, which fails once the admission is
	// no longer this call's.
	Mutate func(ctx context.Context, authorize func(ctx context.Context) error) (T, error)
	// Reconcile reads the write's outcome back: false while reads cannot establish it.
	Reconcile func(ctx context.Context) (T, bool, error)
	// Result is the JSON value a confirmed receipt keeps of a result; nil keeps the result itself, which must
	// then be a JSON value (see jsjson).
	Result func(T) any
	// Intent is what a commit-writing receipt keeps so it can be read back by itself (a WriteIntent record);
	// nil for none.
	Intent *jsjson.Object
	// TierWrite is what a tier write's receipt keeps so it can be read back by itself (a TierWrite record); nil
	// for none.
	TierWrite *jsjson.Object
	// ReadOnly: the call only reads an earlier receipt back; it never admits a new write.
	ReadOnly bool
}

func (w Write[T]) json(result T) any {
	if w.Result != nil {
		return w.Result(result)
	}
	return any(result)
}

// Perform performs one external write under its receipt. A receipt that may have reached the provider is only
// read back with Reconcile, never sent again; another write under its key is a conflict, and an outcome reads
// cannot establish is outcome_unknown. Otherwise the write is admitted and sent. A call that entered as a read
// (ReadOnly) reads such a receipt back the same way but never admits a new write, so one an administrator
// settled as not applied, or restart recovery released, since the call read it answers conflict and stays as
// it is.
//
// A write that fails before its transmission started releases its receipt as failed; one the provider
// certainly refused after transmission started (a commit past its limits) fails as refused and holds no later
// write back. Any other failure after transmission started leaves the receipt unknown until a read
// establishes the outcome; the write is never sent again.
func Perform[T any](ctx context.Context, a *Actions, w Write[T]) (T, error) {
	var zero T
	c := a.ctx
	id := ReceiptID(w.ProjectID, w.Kind, w.Key)
	existing, existingRecord, err := a.operation(ctx, id, false)
	if err != nil {
		return zero, err
	}
	if existing != nil && MayHaveApplied(existing) {
		if existing.Fingerprint != w.Fingerprint {
			return zero, fail(domain.Conflict)
		}
		result, found, err := w.Reconcile(ctx)
		if err != nil {
			return zero, err
		}
		if !found {
			return zero, fail(domain.OutcomeUnknown)
		}
		if err := a.confirm(ctx, id, w.json(result)); err != nil {
			return zero, err
		}
		return result, nil
	}
	if w.ReadOnly {
		return zero, fail(domain.Conflict)
	}
	var revision int64
	err = c.Write(ctx, w.Actor.ID, w.ProjectID, "external.admitted", id, func(ctx context.Context) error {
		if err := w.Guard(ctx); err != nil {
			return err
		}
		admitted, expected := existingRecord, 0.0
		if admitted == nil {
			entity, err := c.Entity(w.ProjectID, id)
			if err != nil {
				return err
			}
			admitted = entity.Object()
		} else {
			admitted, expected = admitted.Clone(), existing.Revision
		}
		var intent any
		if w.Intent != nil {
			intent = w.Intent
		}
		admitted.Set("key", w.Key).Set("kind", string(w.Kind)).Set("actorId", w.Actor.ID).Set("targetId", w.TargetID).
			Set("state", string(cstore.OperationStateSent)).Set("fingerprint", w.Fingerprint).Set("result", nil).
			Set("transmissionStarted", false).Set("settlement", nil).Set("intent", intent)
		if w.TierWrite != nil || (existing != nil && jsjson.Truthy(member(existingRecord, "tierWrite"))) {
			var tierWrite any
			if w.TierWrite != nil {
				tierWrite = w.TierWrite
			}
			admitted.Set("tierWrite", tierWrite)
		}
		// When it was admitted, so recovery can tell an admission no invocation can still send.
		admitted.Set("updatedAt", c.Now())
		next, err := a.put(ctx, admitted, expected)
		revision = next
		return err
	})
	if err != nil {
		return zero, err
	}
	transmitted := false
	// Transmission belongs to this admission only: a receipt that restart recovery released as unsent, or that
	// a later admission took over, is never sent by this call.
	authorize := func(ctx context.Context) error {
		return c.Store.Atomic(ctx, func(ctx context.Context) error {
			if err := w.Guard(ctx); err != nil {
				return err
			}
			operation, object, err := a.operation(ctx, id, true)
			if err != nil {
				return err
			}
			if operation.State != cstore.OperationStateSent || int64(operation.Revision) != revision {
				return fail(domain.Conflict)
			}
			if !operation.TransmissionStarted {
				next, err := a.put(ctx, object.Clone().Set("transmissionStarted", true).Set("updatedAt", c.Now()), operation.Revision)
				if err != nil {
					return err
				}
				revision = next
			}
			transmitted = true
			return nil
		})
	}
	result, err := w.Mutate(ctx, authorize)
	if err == nil {
		if err = a.confirm(ctx, id, w.json(result)); err == nil {
			return result, nil
		}
	}
	// A write the provider certainly refused, such as a commit past its limits, applied nothing even after its
	// transmission started: its receipt fails and holds no later write back.
	if transmitted && sourceport.IsCommitLimitExceeded(err) {
		if settle := a.settle(ctx, id, func(operation *cstore.Operation, object *jsjson.Object) *jsjson.Object {
			if int64(operation.Revision) != revision || operation.State != cstore.OperationStateSent {
				return nil
			}
			return object.Set("state", string(cstore.OperationStateFailed)).Set("refused", true)
		}); settle != nil {
			return zero, settle
		}
		return zero, err
	}
	if !transmitted {
		if settle := a.settle(ctx, id, func(operation *cstore.Operation, object *jsjson.Object) *jsjson.Object {
			if int64(operation.Revision) != revision || operation.TransmissionStarted {
				return nil
			}
			return object.Set("state", string(cstore.OperationStateFailed))
		}); settle != nil {
			return zero, settle
		}
		return zero, err
	}
	if settle := a.settle(ctx, id, func(operation *cstore.Operation, object *jsjson.Object) *jsjson.Object {
		if operation.State == cstore.OperationStateConfirmed {
			return nil
		}
		return object.Set("state", string(cstore.OperationStateUnknown))
	}); settle != nil {
		return zero, settle
	}
	// The original write may have committed: a failed read preserves the receipt until a read can establish
	// its outcome.
	if result, found, err := w.Reconcile(ctx); err == nil && found {
		if err := a.confirm(ctx, id, w.json(result)); err == nil {
			return result, nil
		}
	}
	return zero, fail(domain.OutcomeUnknown)
}

// settle writes, in one transaction, the receipt as change makes it from its current record (a copy, with
// updatedAt set after); a nil change leaves it.
func (a *Actions) settle(ctx context.Context, id string, change func(operation *cstore.Operation, object *jsjson.Object) *jsjson.Object) error {
	return a.ctx.Store.Atomic(ctx, func(ctx context.Context) error {
		operation, object, err := a.operation(ctx, id, true)
		if err != nil {
			return err
		}
		next := change(operation, object.Clone())
		if next == nil {
			return nil
		}
		_, err = a.put(ctx, next.Set("updatedAt", a.ctx.Now()), operation.Revision)
		return err
	})
}

// ReadBack reads an admitted write back by its receipt alone, as Perform does for a repeated call, but never
// admits or sends anything: a receipt that may have reached the provider and is not confirmed yet is confirmed
// with what reconcile establishes (a tier write as unrecorded until the caller records it). Answers that result
// and true, or false while reads cannot establish it — also when the receipt is confirmed already or no longer
// may have applied, which it leaves as it is; a settlement or another read that came meanwhile stands. result
// is the JSON value the receipt keeps of a result; nil keeps the result itself.
func ReadBack[T any](ctx context.Context, a *Actions, id string, reconcile func(ctx context.Context) (T, bool, error), result func(T) any) (T, bool, error) {
	var zero T
	existing, _, err := a.operation(ctx, id, false)
	if err != nil || existing == nil || existing.State == cstore.OperationStateConfirmed || !MayHaveApplied(existing) {
		return zero, false, err
	}
	value, found, err := reconcile(ctx)
	if err != nil || !found {
		return zero, false, err
	}
	kept := any(value)
	if result != nil {
		kept = result(value)
	}
	confirmed := false
	err = a.ctx.Store.Atomic(ctx, func(ctx context.Context) error {
		operation, object, err := a.operation(ctx, id, true)
		if err != nil {
			return err
		}
		if operation.State != cstore.OperationStateSent && operation.State != cstore.OperationStateUnknown {
			return nil
		}
		next, err := confirmedRecord(object, kept, a.ctx.Now())
		if err != nil {
			return err
		}
		if _, err := a.put(ctx, next, operation.Revision); err != nil {
			return err
		}
		confirmed = true
		return nil
	})
	if err != nil || !confirmed {
		return zero, false, err
	}
	return value, true, nil
}

func (a *Actions) confirm(ctx context.Context, id string, result any) error {
	return a.ctx.Store.Atomic(ctx, func(ctx context.Context) error {
		operation, object, err := a.operation(ctx, id, true)
		if err != nil || operation.State == cstore.OperationStateConfirmed {
			return err
		}
		next, err := confirmedRecord(object, result, a.ctx.Now())
		if err != nil {
			return err
		}
		_, err = a.put(ctx, next, operation.Revision)
		return err
	})
}

// member is an object's member, Undefined when it has none.
func member(object *jsjson.Object, key string) any {
	if value, ok := object.Get(key); ok {
		return value
	}
	return jsjson.Undefined{}
}

// confirmedRecord is the receipt confirmed with result, kept as its JSON text (null for a result without
// JSON). A tier write stays unrecorded until Milo's pull request record of what it left is written, so a
// record that fails after the provider confirmed the write is read back later.
func confirmedRecord(object *jsjson.Object, result any, now int64) (*jsjson.Object, error) {
	var text any
	if _, undefined := result.(jsjson.Undefined); !undefined {
		encoded, err := jsjson.Stringify(result)
		if err != nil {
			return nil, err
		}
		text = string(encoded)
	}
	next := object.Clone().Set("state", string(cstore.OperationStateConfirmed)).Set("result", text)
	if jsjson.Truthy(member(object, "tierWrite")) {
		next.Set("unrecorded", true)
	}
	return next.Set("updatedAt", now), nil
}

// ReleaseUnsentOperations releases, after a restart, every admitted write that never started transmission as
// failed: nothing reached the provider, so the same write can be admitted again under a fresh
// current-authority check. A write that started transmission keeps its receipt for read-only reconciliation.
// Only an admission older than admittedBefore (milliseconds; +Inf for all) is released: a younger one may
// belong to an invocation that still runs, and that one is left to send or fail on its own (its transmission
// checks the receipt's revision, so even a released admission never sends). Answers the released receipts as
// stored.
func ReleaseUnsentOperations(ctx context.Context, c *platform.Context, admittedBefore float64) ([]json.RawMessage, error) {
	released := []json.RawMessage{}
	err := c.Store.Atomic(ctx, func(ctx context.Context) error {
		raws, err := c.Store.List(ctx, "operations", nil)
		if err != nil {
			return err
		}
		for _, raw := range raws {
			operation, err := decode[cstore.Operation]("operations", raw)
			if err != nil {
				return err
			}
			if operation.State != cstore.OperationStateSent || operation.TransmissionStarted || !(operation.UpdatedAt < admittedBefore) {
				continue
			}
			object, err := record(raw)
			if err != nil {
				return err
			}
			stored, err := c.Store.Put(ctx, "operations",
				jsjson.MustStringify(object.Clone().Set("state", string(cstore.OperationStateFailed)).Set("updatedAt", c.Now())),
				int64(operation.Revision))
			if err != nil {
				return err
			}
			released = append(released, stored)
		}
		return nil
	})
	if err != nil {
		return nil, err
	}
	return released, nil
}

// AllAdmissions is the admittedBefore of ReleaseUnsentOperations that releases every unsent admission.
var AllAdmissions = math.Inf(1)
