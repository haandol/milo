package runtimeplatform

import (
	"context"
	"encoding/json"
	"errors"
	"reflect"
	"strings"
	"testing"

	"github.com/aws/aws-sdk-go-v2/aws"
	"github.com/aws/aws-sdk-go-v2/service/eventbridge"
)

type events struct {
	inputs   []*eventbridge.PutEventsInput
	contexts []context.Context
	answer   *eventbridge.PutEventsOutput
	err      error
}

func (e *events) PutEvents(ctx context.Context, input *eventbridge.PutEventsInput, _ ...func(*eventbridge.Options)) (*eventbridge.PutEventsOutput, error) {
	e.inputs = append(e.inputs, input)
	e.contexts = append(e.contexts, ctx)
	return e.answer, e.err
}

type marked struct{}

func TestTheChangeAnnouncementCarriesOnlyItsInstallationAndGrantsNothing(t *testing.T) {
	bus := &events{answer: &eventbridge.PutEventsOutput{}}
	ctx := context.WithValue(context.Background(), marked{}, true)
	if err := ChangeAnnouncer(bus, "milo-prod")(ctx); err != nil {
		t.Fatal(err)
	}
	if len(bus.inputs) != 1 || len(bus.inputs[0].Entries) != 1 {
		t.Fatalf("inputs = %+v", bus.inputs)
	}
	entry := bus.inputs[0].Entries[0]
	if aws.ToString(entry.Source) != "milo.control" || aws.ToString(entry.DetailType) != "Milo state changed" ||
		entry.EventBusName != nil || len(entry.Resources) != 0 {
		t.Fatalf("entry = %+v", entry)
	}
	// The detail names the installation, which its change rule matches, and nothing else.
	var detail map[string]any
	if err := json.Unmarshal([]byte(aws.ToString(entry.Detail)), &detail); err != nil ||
		!reflect.DeepEqual(detail, map[string]any{"version": float64(1), "namespace": "milo-prod"}) {
		t.Fatalf("detail = %s", aws.ToString(entry.Detail))
	}
	// The caller's context bounds the call.
	if bus.contexts[0].Value(marked{}) != true {
		t.Fatal("the announcement ignored the caller's context")
	}
}

func TestAnAnnouncementTheBusDoesNotAcceptFailsWithoutTheProvidersText(t *testing.T) {
	refused := &events{answer: &eventbridge.PutEventsOutput{FailedEntryCount: 1}}
	if err := ChangeAnnouncer(refused, "milo")(context.Background()); !errors.Is(err, ErrNotAnnounced) {
		t.Fatalf("err = %v", err)
	}
	failing := &events{err: errors.New("AccessDeniedException: secret provider detail")}
	err := ChangeAnnouncer(failing, "milo")(context.Background())
	if !errors.Is(err, ErrNotAnnounced) || strings.Contains(err.Error(), "secret provider detail") {
		t.Fatalf("err = %v", err)
	}
}
