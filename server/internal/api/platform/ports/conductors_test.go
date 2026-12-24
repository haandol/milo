package ports

import (
	"context"
	"testing"
)

type conductors struct{}

func (conductors) Start(context.Context, string, string) error { return nil }
func (conductors) Live(context.Context) (map[string]struct{}, bool, error) {
	return map[string]struct{}{}, true, nil
}

type slowConductors struct{ conductors }

func (slowConductors) FirstStepMS() int64 { return 45_000 }

func TestFirstStepMSDefaultsToTheConductorFirstStep(t *testing.T) {
	if got := FirstStepMS(conductors{}); got != ConductorFirstStepMS {
		t.Fatalf("FirstStepMS = %d, want %d", got, ConductorFirstStepMS)
	}
	if got := FirstStepMS(slowConductors{}); got != 45_000 {
		t.Fatalf("FirstStepMS of a port that states its own = %d, want 45000", got)
	}
}

func TestStoppedAdmissionOutlastsTheLambdaLimit(t *testing.T) {
	if StoppedAdmissionMS != 16*60_000 || StoppedAdmissionMS <= 15*60_000 {
		t.Fatalf("StoppedAdmissionMS = %d", StoppedAdmissionMS)
	}
	if ControlEventSource != "milo.control" || ControlEventType != "Milo state changed" {
		t.Fatalf("control event = %q %q", ControlEventSource, ControlEventType)
	}
}
