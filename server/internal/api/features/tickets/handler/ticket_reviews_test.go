package ticketshandler

import (
	"context"
	"errors"
	"strings"
	"testing"

	"github.com/haandol/milo/server/internal/api/apitest"
	"github.com/haandol/milo/server/internal/api/platform"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/ticket"
	"github.com/haandol/milo/server/internal/jsjson"
)

func codeOf(err error) domain.Code {
	var public *domain.Error
	if errors.As(err, &public) {
		return public.Code
	}
	return ""
}

func shown(t *testing.T, value any) ticket.Shown {
	t.Helper()
	return ticket.Shown{
		Status:    cstore.TicketTicketReviewStatus(text(value, "status")),
		Items:     unmarshal[cstore.TicketReviewItems](t, at(value, "items")),
		Scenarios: unmarshal[[]cstore.TicketReviewScenario](t, at(value, "scenarios")),
		Missing:   unmarshal[[]cstore.TicketReviewRequiredItem](t, at(value, "missing")),
		Questions: unmarshal[[]string](t, at(value, "questions")),
	}
}

// testdata/typescript-ticket-reviews.json `digests` and `seals`: the content digest, the review id and the seal
// under the installation key are the TypeScript ones for every text, a lone surrogate included.
func TestDigestsIDsAndSealsAreTheTypeScriptOnes(t *testing.T) {
	fixture := recorded(t)
	for _, item := range at(fixture, "digests").([]any) {
		digest := TicketReviewDigest(text(item, "title"), text(item, "body"))
		if digest != text(item, "digest") || TicketReviewID("connection-1:701", digest) != text(item, "id") {
			t.Errorf("%q: digest %s id %s", text(item, "title"), digest, TicketReviewID("connection-1:701", digest))
		}
	}
	c, err := platform.NewContext(platform.Dependencies{Store: apitest.NewDatabase(t).Store()})
	if err != nil {
		t.Fatal(err)
	}
	for _, item := range at(fixture, "seals").([]any) {
		sealed := at(item, "sealed")
		var payload *string
		if value, ok := at(sealed, "payload").(string); ok {
			payload = &value
		}
		seal := TicketReviewSeal(c, TicketReviewSealed{Digest: text(sealed, "digest"),
			Status: cstore.TicketTicketReviewStatus(text(sealed, "status")), Payload: payload,
			ConnectionID: text(sealed, "connectionId"), ObjectID: text(sealed, "objectId"), ProjectID: text(sealed, "projectId")})
		if seal != text(item, "seal") {
			t.Errorf("seal of %s: %s, want %s", asJSON(sealed), seal, text(item, "seal"))
		}
	}
}

// settleCases are the recorded requests in the order the generator settled them.
var settleCases = []string{"plain", "recovered", "recoveredFailure", "otherTicket", "unlabelled"}

// testdata/typescript-ticket-reviews.json `settled` and `recorded` (tests/ticket-review.test.ts, ticket review
// recovery): run in the generator's order on one store, settling recovers a pass from the ticket's section and
// Milo's label with the label confirmed, recovers a failure and moves its request to clarification, takes no
// section sealed for another ticket and no pass whose label is gone, and recording a verdict writes the
// TypeScript record with the project's secrets removed — each record byte for byte.
func TestSettleAndRecordAreTheTypeScriptWrites(t *testing.T) {
	w := newWorld(t, nil)
	for _, name := range settleCases {
		t.Run(name, func(t *testing.T) {
			want := at(w.fixture, "settled", name)
			request := w.request(t, name)
			var review *cstore.TicketReview
			if err := w.atomic(t, func(ctx context.Context) error {
				var err error
				review, err = SettleTicketReview(ctx, w.ctx, request)
				return err
			}); err != nil {
				t.Fatal(err)
			}
			got := "null"
			if review != nil {
				got = asJSON(w.object(t, "ticketReviews", review.ID))
			}
			if wanted := asJSON(at(want, "review")); got != wanted {
				t.Fatalf("review\n got %s\nwant %s", got, wanted)
			}
			if got, wanted := asJSON(w.object(t, "requests", request.ID)), asJSON(at(want, "request")); got != wanted {
				t.Fatalf("request\n got %.500s\nwant %.500s", got, wanted)
			}
		})
	}
	if len(w.logged) != 2 || w.logged[0].Event != "ticket_review_recovered" || w.logged[0].RequestID != w.id("recovered") {
		t.Fatalf("logged %+v", w.logged)
	}
	var recorded string
	if err := w.atomic(t, func(ctx context.Context) error {
		raw, err := RecordTicketReview(ctx, w.ctx, w.request(t, "plain"), "run-1", shown(t, at(w.fixture, "reviewInput")))
		recorded = string(raw)
		return err
	}); err != nil {
		t.Fatal(err)
	}
	if want := asJSON(at(w.fixture, "recorded")); recorded != want {
		t.Fatalf("recorded\n got %s\nwant %s", recorded, want)
	}
	if strings.Contains(recorded, "fixture-source-secret") {
		t.Fatal("a secret was recorded")
	}
	history, err := w.store.RecentHistory(t.Context(), w.id("project"), 10)
	if err != nil {
		t.Fatal(err)
	}
	var actions []string
	for _, entry := range history {
		if strings.HasPrefix(entry.Action, "ticket_review.") {
			actions = append(actions, entry.ActorID+" "+entry.Action)
		}
	}
	if asJSON(actions) != `["system ticket_review.passed","system ticket_review.recovered","system ticket_review.recovered"]` {
		t.Fatalf("audited %v", actions)
	}
}

// A verdict is written once: recording another one fails and changes nothing, unless a person withdrew the
// first by taking Milo's label off, which the new one replaces.
func TestAVerdictIsWrittenOnceUnlessWithdrawn(t *testing.T) {
	w := newWorld(t, nil)
	input := shown(t, at(w.fixture, "reviewInput"))
	record := func() error {
		return w.atomic(t, func(ctx context.Context) error {
			_, err := RecordTicketReview(ctx, w.ctx, w.request(t, "plain"), "run-2", input)
			return err
		})
	}
	if err := record(); err != nil {
		t.Fatal(err)
	}
	if err := record(); codeOf(err) != domain.Conflict {
		t.Fatalf("second verdict: %v", err)
	}
	review, err := TicketReviewOf(t.Context(), w.ctx, w.request(t, "plain"))
	if err != nil || review == nil || !strings.HasPrefix(asJSON(w.object(t, "ticketReviews", review.ID)), "{") {
		t.Fatalf("review of: %v %v", review, err)
	}
	stored := w.object(t, "ticketReviews", review.ID)
	revision, _ := stored.Number("revision")
	if err := w.atomic(t, func(ctx context.Context) error {
		_, err := w.store.Put(ctx, "ticketReviews", jsjson.MustStringify(stored.Clone().Set("withdrawnAt", 5)), int64(revision))
		return err
	}); err != nil {
		t.Fatal(err)
	}
	if review, err := TicketReviewOf(t.Context(), w.ctx, w.request(t, "plain")); err != nil || review != nil {
		t.Fatalf("withdrawn review: %v %v", review, err)
	}
	input.Status = cstore.TicketTicketReviewStatusFailed
	if err := record(); err != nil {
		t.Fatalf("replacing a withdrawn review: %v", err)
	}
	replaced, _ := TicketReviewOf(t.Context(), w.ctx, w.request(t, "plain"))
	if replaced == nil || replaced.Status != cstore.TicketTicketReviewStatusFailed || replaced.Revision != revision+2 {
		t.Fatalf("replaced %+v", replaced)
	}
}

// tests/ticket-review.test.ts (reviews a section whose record or shown items were edited, or that came from
// another ticket; reviews a passed section again on a label tracker once the label is gone; recovers a passed
// section without the label only where the label is no signal): a section is a basis only with its own seal,
// a readable record, its connection and, where Milo's label is a signal, the label.
func TestRecoversOnlyWhatMiloSealedForThisTicket(t *testing.T) {
	section := func(name string, edit func(section *jsjson.Object)) func(string, *jsjson.Object) {
		return editRequest(t, name, func(record *jsjson.Object) {
			value, _ := record.Object("ticketReviewSection")
			value = value.Clone()
			edit(value)
			record.Set("ticketReviewSection", value)
		})
	}
	for _, c := range []struct {
		name    string
		request string
		edit    func(string, *jsjson.Object)
	}{
		{"an edited record", "recovered", section("recovered", func(s *jsjson.Object) {
			payload, _ := s.String("payload")
			s.Set("payload", payload[:len(payload)-4]+"AAAA")
		})},
		{"another verdict", "recovered", section("recovered", func(s *jsjson.Object) { s.Set("status", "failed") })},
		{"another seal", "recovered", section("recovered", func(s *jsjson.Object) { s.Set("seal", strings.Repeat("0", 32)) })},
		{"no record", "recovered", section("recovered", func(s *jsjson.Object) { s.Set("payload", nil) })},
		{"an unreadable record", "recovered", section("recovered", func(s *jsjson.Object) { s.Set("payload", "!!!") })},
		{"the label gone", "recovered", editRequest(t, "recovered", func(r *jsjson.Object) {
			ticketSnapshot, _ := r.Object("ticket")
			r.Set("ticket", ticketSnapshot.Clone().Set("labels", []any{}))
		})},
		{"the connection gone", "recovered", func(kind string, record *jsjson.Object) {
			if kind == "eventConnections" {
				record.Set("id", "another-connection")
			}
		}},
		{"another content", "recoveredFailure", editRequest(t, "recoveredFailure", func(r *jsjson.Object) { r.Set("title", "Another title") })},
	} {
		t.Run(c.name, func(t *testing.T) {
			w := newWorld(t, c.edit)
			request := w.request(t, c.request)
			var review *cstore.TicketReview
			if err := w.atomic(t, func(ctx context.Context) error {
				var err error
				review, err = SettleTicketReview(ctx, w.ctx, request)
				return err
			}); err != nil || review != nil {
				t.Fatalf("recovered %+v %v", review, err)
			}
			project := w.id("project")
			if reviews, _ := w.store.List(t.Context(), "ticketReviews", &project); len(reviews) != 0 {
				t.Fatalf("%d reviews stored", len(reviews))
			}
			if state := text(w.object(t, "requests", request.ID), "state"); state != "received" {
				t.Fatalf("request is %s", state)
			}
		})
	}
}

// Where Milo's label is no signal — write-back off for the connection or the factory definition, or the
// credential's write permission not confirmed — a passed section is recovered without the label, and that
// label confirms nothing.
func TestRecoversAPassWithoutTheLabelWhereItIsNoSignal(t *testing.T) {
	connection := func(edit func(record *jsjson.Object)) func(string, *jsjson.Object) {
		return func(kind string, record *jsjson.Object) {
			if kind == "eventConnections" {
				edit(record)
			}
		}
	}
	for name, edit := range map[string]func(string, *jsjson.Object){
		"connection write-back off": connection(func(r *jsjson.Object) { r.Set("writeBack", false) }),
		"write permission unknown": connection(func(r *jsjson.Object) {
			r.Set("writeAccess", jsjson.Obj("state", "unknown", "reason", nil, "checkedAt", 1000))
		}),
		"factory write-back off": func(kind string, record *jsjson.Object) {
			if kind == "profiles" {
				record.Set("factory", jsjson.Obj("tracker", jsjson.Obj("writeBack", false)))
			}
		},
	} {
		t.Run(name, func(t *testing.T) {
			w := newWorld(t, edit)
			for _, request := range []string{"unlabelled", "recovered"} {
				var review *cstore.TicketReview
				if err := w.atomic(t, func(ctx context.Context) error {
					var err error
					review, err = SettleTicketReview(ctx, w.ctx, w.request(t, request))
					return err
				}); err != nil {
					t.Fatal(err)
				}
				if review == nil || review.Basis != cstore.TicketReviewBasisTicket || review.LabelConfirmedAt.Present && !review.LabelConfirmedAt.Null {
					t.Fatalf("%s: %+v", request, review)
				}
				if LabelledPass(review) {
					t.Fatalf("%s is a labelled pass", request)
				}
			}
		})
	}
	w := newWorld(t, nil)
	var review *cstore.TicketReview
	if err := w.atomic(t, func(ctx context.Context) error {
		var err error
		review, err = SettleTicketReview(ctx, w.ctx, w.request(t, "recovered"))
		return err
	}); err != nil {
		t.Fatal(err)
	}
	if !LabelledPass(review) {
		t.Fatalf("a pass recovered with the label: %+v", review)
	}
}

// A withdrawn record is no record and its section no basis; a recorded failure waits for the requester's edit
// without another analysis; a recorded pass is answered as it is and writes nothing.
func TestSettlesARecordedContent(t *testing.T) {
	w := newWorld(t, nil)
	settle := func(name string) (*cstore.TicketReview, error) {
		var review *cstore.TicketReview
		err := w.atomic(t, func(ctx context.Context) error {
			var err error
			review, err = SettleTicketReview(ctx, w.ctx, w.request(t, name))
			return err
		})
		return review, err
	}
	recovered, err := settle("recovered")
	if err != nil || recovered == nil {
		t.Fatal(err)
	}
	before := asJSON(w.object(t, "ticketReviews", recovered.ID))
	if again, err := settle("recovered"); err != nil || again == nil || asJSON(w.object(t, "ticketReviews", recovered.ID)) != before {
		t.Fatalf("settled again: %+v %v", again, err)
	}
	stored := w.object(t, "ticketReviews", recovered.ID)
	revision, _ := stored.Number("revision")
	if err := w.atomic(t, func(ctx context.Context) error {
		_, err := w.store.Put(ctx, "ticketReviews", jsjson.MustStringify(stored.Clone().Set("withdrawnAt", 5)), int64(revision))
		return err
	}); err != nil {
		t.Fatal(err)
	}
	if withdrawn, err := settle("recovered"); err != nil || withdrawn != nil {
		t.Fatalf("withdrawn: %+v %v", withdrawn, err)
	}
	if err := w.atomic(t, func(ctx context.Context) error {
		_, err := RecordTicketReview(ctx, w.ctx, w.request(t, "plain"), "run-1", ticket.Shown{
			Status: cstore.TicketTicketReviewStatusFailed, Missing: []cstore.TicketReviewRequiredItem{cstore.Intent},
			Questions: []string{"Why?"}})
		return err
	}); err != nil {
		t.Fatal(err)
	}
	failed, err := settle("plain")
	if err != nil || failed == nil || failed.Status != cstore.TicketTicketReviewStatusFailed {
		t.Fatalf("failed: %+v %v", failed, err)
	}
	if state := text(w.object(t, "requests", w.id("plain")), "state"); state != "needs_clarification" {
		t.Fatalf("request is %s", state)
	}
	// A request that changed since it was read is not moved.
	stale := w.request(t, "recoveredFailure")
	stale.Revision--
	if err := w.atomic(t, func(ctx context.Context) error {
		_, err := SettleTicketReview(ctx, w.ctx, stale)
		return err
	}); codeOf(err) != domain.Conflict {
		t.Fatalf("stale request: %v", err)
	}
}

// tests/ticket-rereview.test.ts: edits recorded while the label gated the ticket become work input again, the
// newest the work revision; a pass after the label came off releases the review holds of the logical request,
// and holds for the ticket's state stay.
func TestAppliesEditsAndReleasesReviewHolds(t *testing.T) {
	w := newWorld(t, edits(
		editRequest(t, "recovered", func(r *jsjson.Object) { r.Set("unapplied", true) }),
		editRequest(t, "plain", func(r *jsjson.Object) { r.Set("hold", jsjson.Obj("reason", "review", "since", 1)) }),
		editRequest(t, "unlabelled", func(r *jsjson.Object) { r.Set("hold", jsjson.Obj("reason", "inactive", "since", 1)) }),
	))
	group := []*cstore.WorkRequest{w.request(t, "plain"), w.request(t, "recovered")}
	if revision := WorkRevision(group); revision == nil || revision.ID != w.id("plain") {
		t.Fatalf("work revision %+v", revision)
	}
	before := w.object(t, "requests", w.id("recovered"))
	var applied bool
	if err := w.atomic(t, func(ctx context.Context) error {
		var err error
		applied, err = ApplyEdits(ctx, w.ctx, group)
		return err
	}); err != nil || !applied {
		t.Fatalf("applied %v %v", applied, err)
	}
	revision, _ := before.Number("revision")
	want := before.Clone().Set("revision", revision+1).Set("unapplied", false).Set("updatedAt", 1_900_000_000_000)
	if got := asJSON(w.object(t, "requests", w.id("recovered"))); got != asJSON(want) {
		t.Fatalf("applied edit\n got %s\nwant %s", got, asJSON(want))
	}
	if err := w.atomic(t, func(ctx context.Context) error {
		applied, err := ApplyEdits(ctx, w.ctx, group)
		if applied {
			t.Error("applied an edit twice")
		}
		return err
	}); err != nil {
		t.Fatal(err)
	}
	// Each revision of the logical request carries its own key here, so the hold of plain alone is released.
	held := w.request(t, "plain")
	if err := w.atomic(t, func(ctx context.Context) error { return ReleaseReviewHold(ctx, w.ctx, held, "admin") }); err != nil {
		t.Fatal(err)
	}
	if hold := at(w.object(t, "requests", w.id("plain")), "hold"); hold != nil {
		t.Fatalf("hold %s", asJSON(hold))
	}
	if hold := asJSON(at(w.object(t, "requests", w.id("unlabelled")), "hold")); hold != `{"reason":"inactive","since":1}` {
		t.Fatalf("state hold %s", hold)
	}
	history, _ := w.store.RecentHistory(t.Context(), w.id("project"), 5)
	if len(history) == 0 || history[0].Action != "request.released" || history[0].TargetID != w.id("plain") || history[0].ActorID != "admin" {
		t.Fatalf("history %+v", history)
	}
}

// The work revision leaves recorded edits aside, and a labelled pass is one whose label Milo confirmed and
// nobody took off.
func TestWorkRevisionAndLabelledPass(t *testing.T) {
	yes := true
	group := []*cstore.WorkRequest{{ID: "a", CreatedAt: 1}, {ID: "b", CreatedAt: 3, Unapplied: &yes}, {ID: "c", CreatedAt: 2}, {ID: "d", CreatedAt: 2}}
	if revision := WorkRevision(group); revision.ID != "c" {
		t.Fatalf("work revision %s", revision.ID)
	}
	if WorkRevision(group[1:2]) != nil || WorkRevision(nil) != nil {
		t.Fatal("a group of recorded edits has a work revision")
	}
	pass := &cstore.TicketReview{Status: cstore.TicketTicketReviewStatusPassed, LabelConfirmedAt: cstore.Of(5.0)}
	if !LabelledPass(pass) {
		t.Fatal("a confirmed pass")
	}
	for name, review := range map[string]*cstore.TicketReview{
		"none":        nil,
		"unconfirmed": {Status: cstore.TicketTicketReviewStatusPassed, LabelConfirmedAt: cstore.Null[float64]()},
		"withdrawn":   {Status: cstore.TicketTicketReviewStatusPassed, LabelConfirmedAt: cstore.Of(5.0), WithdrawnAt: cstore.Of(6.0)},
		"failed":      {Status: cstore.TicketTicketReviewStatusFailed, LabelConfirmedAt: cstore.Of(5.0)},
	} {
		if LabelledPass(review) {
			t.Errorf("%s is a labelled pass", name)
		}
	}
}

// Milo's label is a signal only where it can write it: every condition is needed.
func TestLabelSignalNeedsEveryCondition(t *testing.T) {
	w := newWorld(t, nil)
	if !LabelSignal(w.ctx, w.connection(t), nil) {
		t.Fatal("the recorded connection is a signal")
	}
	no := false
	for name, change := range map[string]func(*cstore.EventConnection, *ticket.Tracker, *platform.Context){
		"disabled":       func(c *cstore.EventConnection, _ *ticket.Tracker, _ *platform.Context) { c.Enabled = false },
		"write-back off": func(c *cstore.EventConnection, _ *ticket.Tracker, _ *platform.Context) { c.WriteBack = &no },
		"factory off":    func(_ *cstore.EventConnection, t *ticket.Tracker, _ *platform.Context) { t.WriteBack = &no },
		"no write access": func(c *cstore.EventConnection, _ *ticket.Tracker, _ *platform.Context) {
			c.WriteAccess = cstore.Null[cstore.EventConnectionWriteAccess]()
		},
		"denied access": func(c *cstore.EventConnection, _ *ticket.Tracker, _ *platform.Context) {
			c.WriteAccess = cstore.Of(cstore.EventConnectionWriteAccess{State: cstore.Denied})
		},
		"another provider": func(c *cstore.EventConnection, _ *ticket.Tracker, _ *platform.Context) { c.Provider = "cloudwatch" },
		"no trackers":      func(_ *cstore.EventConnection, _ *ticket.Tracker, c *platform.Context) { c.Events = nil },
	} {
		t.Run(name, func(t *testing.T) {
			connection := w.connection(t)
			tracker := &ticket.Tracker{}
			c := *w.ctx
			change(connection, tracker, &c)
			if LabelSignal(&c, connection, tracker) {
				t.Fatal("a signal")
			}
		})
	}
	for provider, declared := range w.events.declared {
		if declared.TicketReviewLabel && declared.TicketReviewSection && declared.WriteBack {
			continue
		}
		connection := w.connection(t)
		connection.Provider = cstore.EventProvider(provider)
		if LabelSignal(w.ctx, connection, nil) {
			t.Errorf("%s declares no label and yet is a signal", provider)
		}
	}
}

// Ticket requests are the ones a ticket connection took in; Milo's own subtasks, direct requests and alarms are
// analysed without a review, and only a passed review fixes a re-analysis.
func TestNeedsTicketReviewAndTheFixedReview(t *testing.T) {
	w := newWorld(t, nil)
	request := w.request(t, "recovered")
	if !NeedsTicketReview(w.ctx, request) {
		t.Fatal("a ticket request")
	}
	split := *request
	split.Origin = cstore.Of(cstore.Subtask)
	direct := *request
	direct.Source.Provider = cstore.Direct
	alarm := *request
	alarm.Source.Provider = cstore.RequestSourceProviderCloudwatch
	for name, other := range map[string]*cstore.WorkRequest{"split": &split, "direct": &direct, "alarm": &alarm} {
		if NeedsTicketReview(w.ctx, other) {
			t.Errorf("%s needs a ticket review", name)
		}
		if review, err := PassedTicketReview(t.Context(), w.ctx, other); err != nil || review != nil {
			t.Errorf("%s has a passed review: %v", name, err)
		}
	}
	if fixed, err := PassedTicketReview(t.Context(), w.ctx, request); err != nil || fixed != nil {
		t.Fatalf("fixed before a review: %+v %v", fixed, err)
	}
	if err := w.atomic(t, func(ctx context.Context) error {
		_, err := SettleTicketReview(ctx, w.ctx, request)
		return err
	}); err != nil {
		t.Fatal(err)
	}
	fixed, err := PassedTicketReview(t.Context(), w.ctx, request)
	if err != nil || fixed == nil || fixed.Items.Intent == nil || len(fixed.Scenarios) != 1 || fixed.Scenarios[0].ID != "one-step" {
		t.Fatalf("fixed %+v %v", fixed, err)
	}
	failure := w.request(t, "recoveredFailure")
	if err := w.atomic(t, func(ctx context.Context) error {
		_, err := SettleTicketReview(ctx, w.ctx, failure)
		return err
	}); err != nil {
		t.Fatal(err)
	}
	if fixed, err := PassedTicketReview(t.Context(), w.ctx, failure); err != nil || fixed != nil {
		t.Fatalf("a failure fixes %+v %v", fixed, err)
	}
}

// A review's texts lose the project's secrets; its verdict items, sources and ids stay.
func TestRedactedReviewRemovesSecretsFromEveryText(t *testing.T) {
	redact := func(text string) string { return strings.ReplaceAll(text, "sk-1", "[redacted]") }
	review := shown(t, at(recorded(t), "reviewInput"))
	review.Scenarios[0].Criterion, review.Scenarios[0].ExpectedOutcome = "sk-1 criterion", "sk-1 outcome"
	review.Items.Goal.Text, review.Questions = "goal sk-1", []string{"sk-1?"}
	redacted := RedactedReview(redact, ticket.PayloadRecord{Items: review.Items, Scenarios: review.Scenarios,
		Missing: review.Missing, Questions: review.Questions})
	if text := asJSON(reviewMembers(jsjson.NewObject(), redacted)); strings.Contains(text, "sk-1") || !strings.Contains(text, `"id":"one-step"`) {
		t.Fatalf("redacted %s", text)
	}
	if review.Items.Goal.Text != "goal sk-1" {
		t.Fatal("the review itself changed")
	}
}
