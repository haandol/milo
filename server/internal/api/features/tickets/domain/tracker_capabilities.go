package ticketsdomain

import (
	"strings"

	"github.com/haandol/milo/server/internal/domain/ticket"
)

// TrackerCapabilities is what Milo does with the event connections of one tracker, as the tracker's adapter
// declares it.
type TrackerCapabilities = ticket.TrackerCapabilities

// CapabilityReader answers the declared capabilities of a tracker: none at all for a tracker it does not
// serve.
type CapabilityReader interface {
	Capabilities(provider string) TrackerCapabilities
}

// PolledTracker reports whether Milo polls a connection of the tracker: only when its events are taken in as
// work and the tracker can be polled.
func PolledTracker(events CapabilityReader, provider string) bool {
	tracker := events.Capabilities(provider)
	return tracker.Intake && tracker.Poll
}

// OwnAlarmPrefix reports whether a CloudWatch alarm name prefix can match an alarm of the installation itself,
// every one of which is named `<namespace>-…`: the prefix begins with that, or is a beginning of it.
func OwnAlarmPrefix(namespace, prefix string) bool {
	own := namespace + "-"
	return strings.HasPrefix(own, prefix) || strings.HasPrefix(prefix, own)
}
