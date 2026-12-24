package ticketshandler

import (
	"context"
	"strconv"
	"testing"

	"github.com/haandol/milo/server/internal/api/platform"
	"github.com/haandol/milo/server/internal/connectors/events"
	"github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
)

const (
	alarmConnection = "alarm-connection"
	alarmArn        = "arn:aws:cloudwatch:ap-northeast-1:000000000000:alarm:orders-5xx"
	alarmOrigin     = "https://monitoring.ap-northeast-1.amazonaws.com"
)

// alarmWorld is the recorded project with a CloudWatch connection of alarms named orders-…, owned by its
// administrator.
func alarmWorld(t *testing.T) *world {
	t.Helper()
	w := newWorld(t, nil)
	github := w.object(t, "eventConnections", w.id("connection"))
	connection := github.Clone().Set("id", alarmConnection).Set("revision", 1.0).Set("provider", "cloudwatch").
		Set("origin", alarmOrigin).Set("scope", "orders-").Set("allowedKinds", []any{"alarm", "recovered"})
	connection.Delete("writeAccess")
	if err := w.atomic(t, func(ctx context.Context) error {
		_, err := w.store.Put(ctx, "eventConnections", jsjson.MustStringify(connection), 0)
		return err
	}); err != nil {
		t.Fatal(err)
	}
	return w
}

// fire takes in one ALARM transition of the alarm at the instant given.
func fire(t *testing.T, w *world, at float64) {
	t.Helper()
	event := events.IncomingEvent{IncomingEvent: runtime.IncomingEvent{ObjectID: alarmArn, Revision: strconv.FormatFloat(at, 'f', -1, 64),
		Kind: runtime.Alarm, OccurredAt: at, Title: "orders-5xx", Body: "Threshold Crossed: 3 datapoints were greater than 1."}}
	if _, err := NewIntake(w.ctx).Receive(t.Context(), alarmConnection, event); err != nil {
		t.Fatal(err)
	}
}

// alarmRequests are the requests and receipts the alarm's connection took in.
func alarmRequests(t *testing.T, w *world) (requests []*cstore.WorkRequest, receipts []*cstore.EventReceipt) {
	t.Helper()
	project := w.id("project")
	all, err := listValues[cstore.WorkRequest](t.Context(), w.ctx, "requests", project)
	if err != nil {
		t.Fatal(err)
	}
	for _, request := range all {
		if request.Source.Provider == cstore.RequestSourceProviderCloudwatch {
			requests = append(requests, request)
		}
	}
	taken, err := listValues[cstore.EventReceipt](t.Context(), w.ctx, "eventReceipts", project)
	if err != nil {
		t.Fatal(err)
	}
	for _, receipt := range taken {
		if receipt.ConnectionID == alarmConnection {
			receipts = append(receipts, receipt)
		}
	}
	return requests, receipts
}

// An alarm that keeps firing while its request is open stays that one request: every ALARM transition is taken
// in and names it. Once the request ended, the next ALARM starts the alarm's next revision.
func TestAnAlarmFiringAgainJoinsItsOpenRequest(t *testing.T) {
	w := alarmWorld(t)
	for _, at := range []float64{1_000, 2_000, 3_000} {
		fire(t, w, at)
	}
	requests, receipts := alarmRequests(t, w)
	if len(requests) != 1 {
		t.Fatalf("%d requests, want the alarm's one", len(requests))
	}
	if len(receipts) != 3 {
		t.Fatalf("%d receipts, want each transition's", len(receipts))
	}
	for _, receipt := range receipts {
		if receipt.RequestID == nil || *receipt.RequestID != requests[0].ID {
			t.Errorf("receipt %s names %v, want the open request %s", receipt.ID, receipt.RequestID, requests[0].ID)
		}
	}
	// The request is cancelled: the alarm firing again is news.
	if err := w.atomic(t, func(ctx context.Context) error {
		object := w.object(t, "requests", requests[0].ID).Set("state", string(cstore.WorkRequestStateCancelled))
		_, err := w.store.Put(ctx, "requests", jsjson.MustStringify(object), int64(requests[0].Revision))
		return err
	}); err != nil {
		t.Fatal(err)
	}
	fire(t, w, 4_000)
	first := requests[0].ID
	requests, _ = alarmRequests(t, w)
	if len(requests) != 2 {
		t.Fatalf("%d requests after the first ended, want a new revision", len(requests))
	}
	for _, request := range requests {
		if request.ID != first && (request.PredecessorID == nil || *request.PredecessorID != first) {
			t.Errorf("request %s does not follow the ended one: %s", request.ID, asJSON(request))
		}
	}
}

// A CloudWatch connection whose prefix can match the installation's own alarms is refused and stores nothing; a
// prefix of other alarms is connected.
func TestAConnectionToTheInstallationsOwnAlarmsIsRefused(t *testing.T) {
	w := newWorld(t, nil)
	c, err := platform.NewContext(platform.Dependencies{Store: w.store, Events: w.events, Origins: []string{alarmOrigin},
		Namespace: "milo", Now: w.ctx.Now})
	if err != nil {
		t.Fatal(err)
	}
	raw, err := w.store.Require(t.Context(), "users", "admin")
	if err != nil {
		t.Fatal(err)
	}
	actor, err := decode[cstore.User]("users", raw)
	if err != nil {
		t.Fatal(err)
	}
	project := w.id("project")
	connections := func() int {
		listed, err := w.store.List(t.Context(), store.Kind("eventConnections"), &project)
		if err != nil {
			t.Fatal(err)
		}
		return len(listed)
	}
	create := func(prefix string) error {
		_, err := NewIntake(c).Create(t.Context(), actor, project, jsjson.Obj("provider", "cloudwatch", "origin", alarmOrigin,
			"scope", prefix, "token", "ambient"))
		return err
	}
	before := connections()
	for _, prefix := range []string{"milo-", "milo", "m", "milo-dispatcher"} {
		if err := create(prefix); codeOf(err) != domain.InvalidInput {
			t.Errorf("prefix %q: %v, want invalid_input", prefix, err)
		}
	}
	if got := connections(); got != before {
		t.Fatalf("%d connections after the refusals, want %d", got, before)
	}
	for _, prefix := range []string{"orders-", "milord-"} {
		if err := create(prefix); err != nil {
			t.Errorf("prefix %q: %v", prefix, err)
		}
	}
	if got := connections(); got != before+2 {
		t.Errorf("%d connections, want the two other prefixes added to %d", got, before)
	}
}
