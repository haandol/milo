package runtimeplatform

import (
	"context"
	"encoding/json"
	"errors"

	"github.com/aws/aws-sdk-go-v2/aws"
	"github.com/aws/aws-sdk-go-v2/service/eventbridge"
	eventtypes "github.com/aws/aws-sdk-go-v2/service/eventbridge/types"

	"github.com/haandol/milo/server/internal/api/platform/ports"
)

// EventPublisher is the part of the EventBridge client the change announcement uses: a client made from
// awssdk.With(cfg), so its request bodies are sent only through Read.
type EventPublisher interface {
	PutEvents(ctx context.Context, input *eventbridge.PutEventsInput, optFns ...func(*eventbridge.Options)) (*eventbridge.PutEventsOutput, error)
}

// ErrNotAnnounced is a change announcement the event bus did not accept. The provider's answer stays out of it:
// it may carry the provider's detail.
var ErrNotAnnounced = errors.New("the change announcement was not accepted")

// announcement is the detail of a change announcement: its version and the namespace of the installation that
// made it, which that installation's change rule matches, so another installation in the same account and Region
// does not run a pass for it.
type announcement struct {
	Version   int    `json:"version"`
	Namespace string `json:"namespace"`
}

// ChangeAnnouncer announces a committed change of the installation named namespace on the default event bus,
// which that installation's change rule delivers to its conductor step as a pass of one tick. The announcement
// carries no data beyond the namespace and grants nothing: the pass reads what to do from the canonical store. A
// bus that does not accept it is ErrNotAnnounced; a lost announcement loses nothing, since the change is committed
// and the scheduled pass finds it.
func ChangeAnnouncer(client EventPublisher, namespace string) func(ctx context.Context) error {
	detail, _ := json.Marshal(announcement{Version: 1, Namespace: namespace})
	return func(ctx context.Context) error {
		answer, err := client.PutEvents(ctx, &eventbridge.PutEventsInput{Entries: []eventtypes.PutEventsRequestEntry{{
			Source:     aws.String(ports.ControlEventSource),
			DetailType: aws.String(ports.ControlEventType),
			Detail:     aws.String(string(detail)),
		}}})
		if err != nil || answer == nil || answer.FailedEntryCount != 0 {
			return ErrNotAnnounced
		}
		return nil
	}
}
