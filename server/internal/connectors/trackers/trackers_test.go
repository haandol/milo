package trackers

import (
	"slices"
	"strings"
	"testing"

	"github.com/haandol/milo/server/internal/connectors/events"
	"github.com/haandol/milo/server/internal/connectors/providerhttp"
)

func caps(flags string) events.Capabilities {
	f := func(i int) bool { return flags[i] == 'Y' }
	return events.Capabilities{
		Creatable: f(0), Intake: f(1), Poll: f(2), Tickets: f(3), Reread: f(4), WriteBack: f(5),
		LabelProgress: f(6), TicketReviewSection: f(7), TicketReviewLabel: f(8),
	}
}

// What the code before the adapters decided by name: creation took github, jira, linear and cloudwatch; state
// selection skipped cloudwatch; github, jira and linear were re-read and written back; and only github showed
// progress by labels. The ticket trackers keep Milo's ticket review section and label; alarms are never reviewed.
// No tracker verifies webhooks any more (requests/intake, 2026-12-08). Columns: creatable intake poll tickets
// reread writeBack labels ticketReviewSection ticketReviewLabel.
var shipped = map[string]events.Capabilities{
	"github":     caps("YYYYYYYYY"),
	"jira":       caps("YYYYYYNYY"),
	"linear":     caps("YYYYYYNYY"),
	"cloudwatch": caps("YYYNNNNNN"),
}

func TestResolvesEveryShippedProviderToItsOwnAdapterAndDeclaredCapabilitySet(t *testing.T) {
	http := providerhttp.New([]string{"https://api.github.com"}, false)
	var adapters []events.Adapter
	for _, create := range Adapters() {
		adapters = append(adapters, create(http))
	}
	registry, err := events.NewRegistry(adapters...)
	if err != nil {
		t.Fatal(err)
	}
	connector, err := NewConnector(http)
	if err != nil {
		t.Fatal(err)
	}
	if !slices.Equal(registry.Providers(), []string{"github", "jira", "linear", "cloudwatch"}) ||
		!slices.Equal(connector.Providers(), registry.Providers()) {
		t.Fatalf("providers %v %v", registry.Providers(), connector.Providers())
	}
	for provider, want := range shipped {
		adapter := registry.Adapter(provider)
		if adapter.Provider() != provider || adapter.Capabilities() != want || registry.Capabilities(provider) != want ||
			connector.Capabilities(provider) != want {
			t.Fatalf("%s declares %+v", provider, adapter.Capabilities())
		}
		// Each operation the adapter offers is exactly the capability it declares.
		_, poll := adapter.(events.Poller)
		_, reread := adapter.(events.IssueFetcher)
		_, write := adapter.(events.TicketWriter)
		_, access := adapter.(events.TicketAccessor)
		_, review := adapter.(events.TicketReviewer)
		if poll != want.Poll || reread != want.Reread || write != want.WriteBack ||
			access != want.WriteBack || review != want.TicketReviewSection {
			t.Fatalf("%s offers poll %v reread %v write %v access %v review %v", provider, poll, reread, write, access, review)
		}
	}
	// A retired or unknown tracker has no adapter and can do nothing.
	for _, provider := range []string{"gitlab", "bitbucket"} {
		if registry.Adapter(provider) != nil || connector.Capabilities(provider) != events.NoCapabilities {
			t.Fatalf("%s is served", provider)
		}
	}
}

// The connector part of "keeps capability sets read-only and the connectors of one process independent" for
// the shipped trackers, and "refuses a second adapter for one provider" with the shipped GitHub tracker.
func TestKeepsShippedDeclarationsPerConnectorAndRefusesASecondGitHubAdapter(t *testing.T) {
	http := providerhttp.New([]string{"https://api.github.com"}, false)
	first, _ := NewConnector(http)
	declared := first.Capabilities("github")
	declared.WriteBack = false
	second, _ := NewConnector(providerhttp.New([]string{"https://api.github.com"}, false))
	if !first.Capabilities("github").WriteBack || !second.Capabilities("github").WriteBack {
		t.Fatal("a changed answer changed a declaration")
	}
	github := Adapters()[0]
	if _, err := events.NewConnector(http, []events.AdapterFactory{github, github}); err == nil || !strings.Contains(err.Error(), "already registered") {
		t.Fatalf("got %v", err)
	}
}
