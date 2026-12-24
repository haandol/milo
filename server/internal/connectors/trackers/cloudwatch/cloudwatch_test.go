package cloudwatch

import (
	"context"
	"errors"
	"io"
	"net/http"
	"net/http/httptest"
	"net/url"
	"strings"
	"sync"
	"testing"

	"github.com/aws/smithy-go/encoding/cbor"

	"github.com/haandol/milo/server/internal/connectors/events"
	"github.com/haandol/milo/server/internal/connectors/providerhttp"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/js"
)

const (
	origin = "https://monitoring.us-east-1.amazonaws.com"
	at     = "2026-11-03T01:00:00.000Z"
)

// fakeCloudWatch answers DescribeAlarms in the Smithy RPC v2 CBOR protocol the SDK speaks, with `alarms` as
// the metric alarms of every page.
type fakeCloudWatch struct {
	mu      sync.Mutex
	alarms  []map[string]any
	calls   []map[string]any
	hosts   []string
	signers []string
}

func (f *fakeCloudWatch) ServeHTTP(w http.ResponseWriter, r *http.Request) {
	body, _ := io.ReadAll(r.Body)
	input := map[string]any{}
	if decoded, err := cbor.Decode(body); err == nil {
		if m, ok := fromCBOR(decoded).(map[string]any); ok {
			input = m
		}
	}
	f.mu.Lock()
	f.calls = append(f.calls, input)
	f.hosts = append(f.hosts, r.Host)
	f.signers = append(f.signers, r.Header.Get("Authorization"))
	alarms := []any{}
	for _, a := range f.alarms {
		alarms = append(alarms, a)
	}
	f.mu.Unlock()
	if !strings.HasSuffix(r.URL.Path, "/operation/DescribeAlarms") {
		w.WriteHeader(400)
		return
	}
	w.Header().Set("Content-Type", "application/cbor")
	w.Header().Set("Smithy-Protocol", "rpc-v2-cbor")
	_, _ = w.Write(cbor.Encode(toCBOR(map[string]any{"MetricAlarms": alarms})))
}

type epoch float64

func fromCBOR(v cbor.Value) any {
	switch x := v.(type) {
	case cbor.Map:
		m := map[string]any{}
		for k, item := range x {
			m[k] = fromCBOR(item)
		}
		return m
	case cbor.List:
		l := []any{}
		for _, item := range x {
			l = append(l, fromCBOR(item))
		}
		return l
	case cbor.String:
		return string(x)
	case cbor.Uint:
		return float64(x)
	}
	return nil
}

func toCBOR(v any) cbor.Value {
	switch x := v.(type) {
	case map[string]any:
		m := cbor.Map{}
		for k, item := range x {
			m[k] = toCBOR(item)
		}
		return m
	case []any:
		l := cbor.List{}
		for _, item := range x {
			l = append(l, toCBOR(item))
		}
		return l
	case string:
		return cbor.String(x)
	case epoch:
		return &cbor.Tag{ID: 1, Value: cbor.Float64(x)}
	}
	return &cbor.Nil{}
}

// redirect sends every request to the fake, keeping its Host, so the SDK's own endpoint and serialization
// are what is tested.
type redirect struct{ target *url.URL }

func (r redirect) Do(request *http.Request) (*http.Response, error) {
	if request.Host == "" {
		request.Host = request.URL.Host
	}
	request.URL.Scheme, request.URL.Host = r.target.Scheme, r.target.Host
	return http.DefaultTransport.RoundTrip(request)
}

func connector(t *testing.T) (*events.Connector, *fakeCloudWatch) {
	t.Helper()
	fake := &fakeCloudWatch{}
	server := httptest.NewServer(fake)
	t.Cleanup(server.Close)
	target, _ := url.Parse(server.URL)
	adapter := &Tracker{HTTPClient: redirect{target}}
	c, err := events.NewConnector(providerhttp.New([]string{origin}, false), []events.AdapterFactory{
		func(*providerhttp.Client) events.Adapter { return adapter },
	})
	if err != nil {
		t.Fatal(err)
	}
	return c, fake
}

func connection() cstore.EventConnection {
	return cstore.EventConnection{
		ID: "event", ProjectID: "project", Revision: 1, OwnerID: "admin", Provider: cstore.EventProviderCloudwatch,
		Origin: origin, Scope: "orders", CredentialID: "credential", Enabled: true,
		AllowedKinds: []string{"created", "updated", "closed", "alarm", "recovered"},
	}
}

var credential = events.Credential{Token: `{"accessKeyId":"synthetic","secretAccessKey":"synthetic-secret"}`}

func seconds(ms float64) epoch { return epoch(ms / 1000) }

func TestUsesTheAlarmTransitionTimeSoAReasonOnlyUpdateIsTheSameEvent(t *testing.T) {
	c, fake := connector(t)
	moment := js.DateParse(at)
	base := func() map[string]any {
		return map[string]any{
			"AlarmArn": "arn:aws:cloudwatch:us-east-1:000000000000:alarm:orders", "AlarmName": "orders", "StateValue": "ALARM",
			"StateTransitionedTimestamp": seconds(moment), "StateUpdatedTimestamp": seconds(moment), "StateReason": "First reason",
		}
	}
	fake.alarms = []map[string]any{base()}
	first, err := c.Poll(context.Background(), connection(), credential, events.PollOptions{})
	if err != nil {
		t.Fatal(err)
	}
	updated := base()
	updated["StateUpdatedTimestamp"] = seconds(moment + 60000)
	updated["StateReason"] = "Updated evaluation"
	fake.alarms = []map[string]any{updated}
	second, err := c.Poll(context.Background(), connection(), credential, events.PollOptions{})
	if err != nil {
		t.Fatal(err)
	}
	if second.Events[0].Revision != first.Events[0].Revision || first.Events[0].Revision != at {
		t.Fatalf("revisions %q %q", first.Events[0].Revision, second.Events[0].Revision)
	}
	missing := base()
	delete(missing, "StateTransitionedTimestamp")
	fake.alarms = []map[string]any{missing}
	if _, err := c.Poll(context.Background(), connection(), credential, events.PollOptions{}); code(err) != domain.ProviderUnavailable {
		t.Fatalf("got %v", err)
	}
	// Every page asks for metric and composite alarms of the scope's prefix, 100 at a time.
	call := fake.calls[0]
	if call["AlarmNamePrefix"] != "orders" || call["MaxRecords"] != float64(100) ||
		len(call["AlarmTypes"].([]any)) != 2 || call["AlarmTypes"].([]any)[0] != "MetricAlarm" || call["AlarmTypes"].([]any)[1] != "CompositeAlarm" {
		t.Fatalf("request %v", call)
	}
}

func TestSeparatesAlarmAndOKWithTheConnectionsOwnCredential(t *testing.T) {
	c, fake := connector(t)
	moment := seconds(js.DateParse(at))
	alarm := func(state, reason string) map[string]any {
		return map[string]any{
			"AlarmArn": "arn:aws:cloudwatch:us-east-1:000000000000:alarm:orders", "AlarmName": "orders",
			"StateUpdatedTimestamp": moment, "StateTransitionedTimestamp": moment, "StateValue": state, "StateReason": reason,
		}
	}
	fake.alarms = []map[string]any{alarm("ALARM", "Synthetic alarm")}
	result, err := c.Poll(context.Background(), connection(), credential, events.PollOptions{})
	if err != nil || result.Events[0].Kind != "alarm" || result.Events[0].Body != "Synthetic alarm" {
		t.Fatalf("%+v %v", result, err)
	}
	fake.alarms = []map[string]any{alarm("OK", "Recovered"), alarm("INSUFFICIENT_DATA", "")}
	result, err = c.Poll(context.Background(), connection(), credential, events.PollOptions{})
	if err != nil || len(result.Events) != 1 || result.Events[0].Kind != "recovered" {
		t.Fatalf("%+v %v", result, err)
	}
	// The SDK reached its own regional endpoint, signed with the connection's key, never Milo's own.
	for i, host := range fake.hosts {
		if host != "monitoring.us-east-1.amazonaws.com" || !strings.Contains(fake.signers[i], "Credential=synthetic/") {
			t.Fatalf("request %d to %s signed %q", i, host, fake.signers[i])
		}
	}
}

func code(err error) domain.Code {
	var public *domain.Error
	if errors.As(err, &public) {
		return public.Code
	}
	return ""
}
