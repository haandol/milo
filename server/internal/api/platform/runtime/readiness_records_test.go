package runtimeplatform

import (
	"context"
	"strings"
	"testing"

	rt "github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store/storetest"
)

// storedRevision is the readiness record's stored revision, 0 when there is none.
func (f *runnerFixture) storedRevision() float64 {
	f.t.Helper()
	raw, err := f.store.Get(context.Background(), readinessKind, readinessID)
	if err != nil {
		f.t.Fatal(err)
	}
	if raw == nil {
		return 0
	}
	value, _ := jsjson.ParseBytes(raw)
	revision, _ := value.(*jsjson.Object).Number("revision")
	return revision
}

func (f *runnerFixture) recorded() *CheckedReadiness {
	f.t.Helper()
	checked, err := f.runner.RecordedReadiness(background())
	if err != nil {
		f.t.Fatal(err)
	}
	return checked
}

// The probe that guards an execution records what it reported, for the target's image and when; an unchanged
// report within the refresh time writes nothing, a changed one or a later one does.
func TestAnExecutionsProbeRecordsTheReadinessItReported(t *testing.T) {
	f := newRunnerFixture(t)
	now := &clock{}
	now.now.Store(1_000)
	f.runner = f.newRunner(now.read)
	if f.recorded() != nil {
		t.Fatal("a readiness was recorded before any probe")
	}
	if _, err := f.runner.Perform(background(), fixtureWork("change", 60_000), nil); err != nil {
		t.Fatal(err)
	}
	checked := f.recorded()
	if checked == nil || checked.ImageRevision != imageRevision || checked.ObservedAt != 1_000 || !checked.Readiness.Runtime ||
		!checked.Readiness.ModelConfigured || !equals(checked.Readiness.Codex, rt.CodexVersion) ||
		!equals(checked.Readiness.AdrWriter, rt.ToolVersion) {
		t.Fatalf("recorded = %+v", checked)
	}

	now.advance(1_000)
	if _, err := f.runner.Assess(background(), fixtureReview(nil), nil); err != nil {
		t.Fatal(err)
	}
	if f.storedRevision() != 1 || f.recorded().ObservedAt != 1_000 {
		t.Fatalf("an unchanged report was written again: revision %v", f.storedRevision())
	}

	now.advance(ReadinessRefreshMS)
	if _, err := f.runner.Readiness(background()); err != nil {
		t.Fatal(err)
	}
	if f.storedRevision() != 2 || f.recorded().ObservedAt != 2_000+ReadinessRefreshMS {
		t.Fatalf("an explicit probe after the refresh time was not recorded: revision %v", f.storedRevision())
	}

	// A tool that went missing is recorded at once, though the work it guards is refused.
	probe := fixtureProbe()
	probe.Readiness.AdrWriter = nil
	f.protocol.setHandler(func(call invocation) (Reply, error) {
		if call.control.Operation == rt.Probe {
			return Reply{Probe: probe}, nil
		}
		return f.protocol.normal(call)
	})
	now.advance(1)
	if _, err := f.runner.Perform(background(), fixtureWork("baseline", 60_000), nil); err == nil {
		t.Fatal("work without its tool was started")
	}
	if checked := f.recorded(); checked.Readiness.AdrWriter != nil || checked.ObservedAt != 2_001+ReadinessRefreshMS {
		t.Fatalf("recorded = %+v", checked)
	}
}

// A probe of another image, or one refused because the session is busy, observed nothing about the current
// image's tools and is not recorded; a record of another image is not the current image's readiness.
func TestOnlyAProbeOfTheCurrentImageIsRecorded(t *testing.T) {
	f := newRunnerFixture(t)
	busy := rt.RuntimeErrorNotReady
	for _, probe := range []*rt.RuntimeProbe{
		{Version: 1, Revision: strings.Repeat("b", 40), Model: "fixture-model", Readiness: fixtureProbe().Readiness},
		{Version: 1, Revision: imageRevision, Model: "fixture-model", Error: &busy},
	} {
		f.protocol.setHandler(func(call invocation) (Reply, error) { return Reply{Probe: probe}, nil })
		if _, err := f.runner.Readiness(background()); err != nil {
			t.Fatal(err)
		}
	}
	if f.storedRevision() != 0 {
		t.Fatal("a probe that observed nothing of the current image was recorded")
	}

	other := CheckedReadiness{Readiness: fixtureProbe().Readiness, ImageRevision: strings.Repeat("b", 40), ObservedAt: 5}
	if err := RecordReadiness(background(), f.store, other); err != nil {
		t.Fatal(err)
	}
	if f.recorded() != nil {
		t.Fatal("another image's readiness was answered as the current one's")
	}
}

// A record a later release wrote with a field this one does not know is still read.
func TestAReadinessRecordWithAnUnknownFieldIsRead(t *testing.T) {
	f := newRunnerFixture(t)
	body := jsjson.Obj("id", readinessID, "projectId", installation, "revision", 0, "createdAt", 1, "updatedAt", 1,
		"imageRevision", imageRevision, "runtime", true, "codex", rt.CodexVersion, "adrWriter", nil, "ontologyWriter", nil,
		"modelConfigured", false, "observedAt", 7, "laterField", "kept")
	// A later release wrote the record: this release writes strictly, so the stored item is changed directly.
	if err := RecordReadiness(background(), f.store, CheckedReadiness{Readiness: fixtureProbe().Readiness,
		ImageRevision: imageRevision, ObservedAt: 5}); err != nil {
		t.Fatal(err)
	}
	body.Set("revision", 1)
	f.db.Seed(storetest.State{Documents: []storetest.Document{{Kind: string(readinessKind), ID: readinessID, ProjectID: installation, Revision: 1,
		Body: string(jsjson.MustStringify(body))}}})
	checked := f.recorded()
	if checked == nil || checked.ObservedAt != 7 || !checked.Readiness.Runtime || checked.Readiness.ModelConfigured {
		t.Fatalf("recorded = %+v", checked)
	}
	// Recording over it writes the current contract's fields only.
	if err := RecordReadiness(background(), f.store, CheckedReadiness{Readiness: fixtureProbe().Readiness,
		ImageRevision: imageRevision, ObservedAt: 9}); err != nil {
		t.Fatal(err)
	}
	if f.storedRevision() != 2 || f.recorded().ObservedAt != 9 {
		t.Fatalf("revision %v", f.storedRevision())
	}
}
