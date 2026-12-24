// Package trackers lists the tracker adapters Milo ships, in the order they are offered. The event connector
// is built over this list, so a tracker is added by writing its adapter and adding its factory here.
package trackers

import (
	"github.com/haandol/milo/server/internal/connectors/events"
	"github.com/haandol/milo/server/internal/connectors/providerhttp"
	"github.com/haandol/milo/server/internal/connectors/trackers/cloudwatch"
	"github.com/haandol/milo/server/internal/connectors/trackers/github"
	"github.com/haandol/milo/server/internal/connectors/trackers/jira"
	"github.com/haandol/milo/server/internal/connectors/trackers/linear"
)

// Adapters are the shipped trackers' factories: GitHub, Jira, Linear and CloudWatch.
func Adapters() []events.AdapterFactory {
	return []events.AdapterFactory{github.New, jira.New, linear.New, cloudwatch.New}
}

// NewConnector is the event connector over the shipped trackers.
func NewConnector(http *providerhttp.Client) (*events.Connector, error) {
	return events.NewConnector(http, Adapters())
}
