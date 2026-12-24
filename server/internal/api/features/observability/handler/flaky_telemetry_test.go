package observabilityhandler

import (
	"testing"

	"github.com/haandol/milo/server/internal/api/platform"
	"github.com/haandol/milo/server/internal/api/platform/telemetry"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	metrics "github.com/haandol/milo/server/internal/domain/telemetry"
)

// recording is a port that keeps every batch it is given.
type recording struct {
	flushing
	batches []telemetry.Batch
}

func (p *recording) Emit(batch telemetry.Batch) { p.batches = append(p.batches, batch) }

// The flaky CI records a read added are counted once, as one delta-sum point of their number, labelled with the
// project only: a check's name, the repository's, never becomes an attribute.
func TestFlakyCIIsCountedByProjectOnly(t *testing.T) {
	port := &recording{flushing: flushing{enabled: true, flush: func() {}}}
	c, err := platform.NewContext(platform.Dependencies{Telemetry: port, Now: func() int64 { return 1_000 }})
	if err != nil {
		t.Fatal(err)
	}
	pull := &cstore.PullsClass{ProjectID: "project-1", CiFlaky: []cstore.PullCiFlaky{{Name: "secret-suite", HeadSHA: "head-1",
		First: cstore.CiCheckStatusFailed, Rerun: cstore.CiCheckStatusPassed, At: 1_000}}}
	NewFactoryTelemetry(c).FlakyCI(pull, 2)
	if len(port.batches) != 1 || len(port.batches[0].Points) != 1 {
		t.Fatalf("batches %+v", port.batches)
	}
	point := port.batches[0].Points[0]
	if point.Name != metrics.MetricFlakyCI || point.Kind != telemetry.Sum || point.Value != 2 || point.At != 1_000 {
		t.Errorf("point %+v", point)
	}
	if len(point.Attributes) != 1 || point.Attributes["milo.project.id"] != "project-1" {
		t.Errorf("attributes %v, want the project only", point.Attributes)
	}
}
