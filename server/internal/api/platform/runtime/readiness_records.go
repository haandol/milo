package runtimeplatform

import (
	"context"
	"encoding/json"
	"time"

	rt "github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
)

// readinessKind is the record kind of what the runtime's probe last reported; readinessID is its one record,
// which belongs to the installation.
const (
	readinessKind store.Kind = "runtimeReadiness"
	readinessID              = "runtime"
	installation             = "installation"
)

// ReadinessRefreshMS is how long a recorded readiness stands for an unchanged report: a probe that reports the
// same readiness for the same image within it writes nothing.
const ReadinessRefreshMS = 10 * 60 * 1000

// readinessWriteMS bounds the write that records a probe, which never fails or holds up the work it guards.
const readinessWriteMS = 5000

// CheckedReadiness is a readiness a probe reported: for which runtime image revision and when.
type CheckedReadiness struct {
	Readiness     ToolReadiness
	ImageRevision string
	ObservedAt    int64
}

// ReadinessRecords is a Runner that records what its runtime's probes report and answers the last one recorded
// for its current runtime image without probing: nil when none was recorded for that image.
type ReadinessRecords interface {
	RecordedReadiness(ctx context.Context) (*CheckedReadiness, error)
}

// ReadinessStore is the part of the canonical store readiness records are kept in.
type ReadinessStore interface {
	Get(ctx context.Context, kind store.Kind, id string) (json.RawMessage, error)
	Put(ctx context.Context, kind store.Kind, value json.RawMessage, expected int64) (json.RawMessage, error)
	Atomic(ctx context.Context, operation func(ctx context.Context) error) error
}

// RecordReadiness records checked as the installation's readiness record. The write needs no conductor step:
// it records what a probe observed, whichever step made it.
func RecordReadiness(ctx context.Context, records ReadinessStore, checked CheckedReadiness) error {
	ctx = store.OutsideStep(ctx)
	return records.Atomic(ctx, func(ctx context.Context) error {
		current, err := storedReadiness(ctx, records)
		if err != nil {
			return err
		}
		text := func(value *string) any {
			if value == nil {
				return nil
			}
			return *value
		}
		var expected int64
		createdAt := checked.ObservedAt
		if current != nil {
			expected, createdAt = int64(current.Revision), int64(current.CreatedAt)
		}
		readiness := checked.Readiness
		body := jsjson.MustStringify(jsjson.Obj("id", readinessID, "projectId", installation, "revision", expected,
			"createdAt", createdAt, "updatedAt", checked.ObservedAt, "imageRevision", checked.ImageRevision,
			"runtime", readiness.Runtime, "codex", text(readiness.Codex), "adrWriter", text(readiness.AdrWriter),
			"ontologyWriter", text(readiness.OntologyWriter), "modelConfigured", readiness.ModelConfigured,
			"observedAt", checked.ObservedAt))
		if err := cstore.Validate(string(readinessKind), body); err != nil {
			return err
		}
		_, err = records.Put(ctx, readinessKind, body, expected)
		return err
	})
}

// RecordedReadiness is the installation's readiness record when it is for imageRevision, nil otherwise.
func RecordedReadiness(ctx context.Context, records ReadinessStore, imageRevision string) (*CheckedReadiness, error) {
	current, err := storedReadiness(ctx, records)
	if err != nil || current == nil || current.ImageRevision != imageRevision {
		return nil, err
	}
	return &CheckedReadiness{
		Readiness: ToolReadiness{Runtime: current.Runtime, Codex: current.Codex, AdrWriter: current.AdrWriter,
			OntologyWriter: current.OntologyWriter, ModelConfigured: current.ModelConfigured},
		ImageRevision: current.ImageRevision, ObservedAt: int64(current.ObservedAt),
	}, nil
}

// storedReadiness reads the record tolerantly: a field a later release added is ignored.
func storedReadiness(ctx context.Context, records ReadinessStore) (*cstore.RuntimeReadiness, error) {
	raw, err := records.Get(ctx, readinessKind, readinessID)
	if err != nil || raw == nil {
		return nil, err
	}
	var current cstore.RuntimeReadiness
	if err := json.Unmarshal(raw, &current); err != nil {
		return nil, err
	}
	return &current, nil
}

// observeProbe records the readiness a probe of the target's revision reported, unless the same report was
// recorded within ReadinessRefreshMS. A probe refused because the session is busy (not_ready) observed no
// tools and is not recorded; a failed write is dropped.
func (r *AgentCoreRunner) observeProbe(ctx context.Context, reply Reply) {
	probe := reply.Probe
	if probe == nil || probe.Revision != r.transport.Target().Revision || (probe.Error != nil && *probe.Error == rt.RuntimeErrorNotReady) {
		return
	}
	checked := CheckedReadiness{Readiness: probe.Readiness, ImageRevision: probe.Revision, ObservedAt: r.now()}
	r.mu.Lock()
	last := r.recorded
	r.mu.Unlock()
	if last != nil && last.ImageRevision == checked.ImageRevision && sameReadiness(last.Readiness, checked.Readiness) &&
		checked.ObservedAt-last.ObservedAt < ReadinessRefreshMS {
		return
	}
	write, cancel := bounded(ctx, readinessWriteMS*time.Millisecond)
	defer cancel()
	if RecordReadiness(write, r.store, checked) != nil {
		return
	}
	r.mu.Lock()
	if r.recorded == nil || r.recorded.ObservedAt <= checked.ObservedAt {
		r.recorded = &checked
	}
	r.mu.Unlock()
}

func sameReadiness(a, b ToolReadiness) bool {
	return a.Runtime == b.Runtime && a.ModelConfigured == b.ModelConfigured && sameText(a.Codex, b.Codex) &&
		sameText(a.AdrWriter, b.AdrWriter) && sameText(a.OntologyWriter, b.OntologyWriter)
}

// RecordedReadiness is the readiness last recorded for the runtime's current image; it calls no runtime.
func (r *AgentCoreRunner) RecordedReadiness(ctx context.Context) (*CheckedReadiness, error) {
	return RecordedReadiness(ctx, r.store, r.transport.Target().Revision)
}
