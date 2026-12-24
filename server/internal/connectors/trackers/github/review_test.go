package github

import (
	"context"
	"encoding/json"
	"net/http"
	"net/url"
	"slices"
	"strings"
	"sync"
	"testing"

	"github.com/haandol/milo/server/internal/connectors/events"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain/ticket"
)

var passedReview = ticket.Shown{
	Status: cstore.TicketTicketReviewStatusPassed,
	Items: cstore.TicketReviewItems{
		Intent: &cstore.TicketReviewItem{Text: "Customers abandon checkout when shipping costs surprise them.", Source: cstore.TicketReviewItemSourceTicket},
		Goal:   &cstore.TicketReviewItem{Text: "Show the shipping cost on the cart page.", Source: cstore.TicketReviewItemSourceTicket},
		Kpi:    &cstore.TicketReviewItem{Text: "Checkout completion +3%p in 4 weeks.", Source: cstore.TicketReviewItemSourceSupplemented},
	},
	Scenarios: []cstore.TicketReviewScenario{{
		ID: "cart-shipping-cost", Criterion: "The cart shows the shipping cost before checkout.",
		Input: "Open the cart with one item to a domestic address.", ExpectedOutcome: "The cart page lists the shipping cost.",
		Behavior: ptr(cstore.Changed), Source: cstore.SourceSupplemented,
		Verification: cstore.TicketReviewScenarioVerification{Source: cstore.SourceSupplemented, Kind: cstore.NewTest, Detail: "src/cart.ts cartSummary()"},
	}},
	Missing:   []cstore.TicketReviewRequiredItem{},
	Questions: []string{},
}

var failedReview = ticket.Shown{
	Status: cstore.TicketTicketReviewStatusFailed,
	Items: cstore.TicketReviewItems{
		Goal: &cstore.TicketReviewItem{Text: "Show the shipping cost on the cart page.", Source: cstore.TicketReviewItemSourceTicket},
	},
	Scenarios: []cstore.TicketReviewScenario{},
	Missing:   []cstore.TicketReviewRequiredItem{cstore.Intent},
	Questions: []string{ticket.MissingQuestions[cstore.Intent]},
}

type sealed struct {
	review ticket.Shown
	seal   string
}

var (
	passed = sealed{passedReview, "0123456789abcdef0123"}
	failed = sealed{failedReview, "fedcba9876543210fedc"}
)

func (s sealed) section() string { return ticket.Section(s.review, s.seal, ticket.Payload(s.review)) }

func (s sealed) read() cstore.TicketReviewSection {
	return cstore.TicketReviewSection{Status: s.review.Status, Seal: s.seal, Payload: ticket.Payload(s.review)}
}

func readSection(t *testing.T, body string) cstore.TicketReviewSection {
	t.Helper()
	got := ticket.ReadSection(body)
	if got == nil {
		t.Fatalf("no section in %q", body)
	}
	return *got
}

func sameSection(a, b cstore.TicketReviewSection) bool {
	return a.Status == b.Status && a.Seal == b.Seal && text(a.Payload) == text(b.Payload)
}

const person = "Show the shipping cost on the cart page.\n\nCustomers abandon checkout otherwise."

// reviewIssue is a GitHub issue the review writes change, and every request other than a read that reached it.
type reviewIssue struct {
	mu     sync.Mutex
	body   *string
	labels []string
	writes []call
	f      *fake
}

func newReviewIssue(t *testing.T, body *string, labels ...string) *reviewIssue {
	issue := &reviewIssue{body: body, labels: labels}
	issue.f = newFake(t, func(c call) answer {
		issue.mu.Lock()
		defer issue.mu.Unlock()
		if c.Method != http.MethodGet {
			issue.writes = append(issue.writes, c)
		}
		path := "/repos/team/repository/issues/7"
		switch {
		case c.Method == http.MethodGet && c.Path == path:
			return ok(issue.view())
		case c.Method == http.MethodGet && c.Path == "/user":
			return ok(map[string]any{"id": 1})
		case c.Method == http.MethodGet && strings.HasPrefix(c.Path, path+"/comments"):
			return ok([]any{})
		case c.Method == http.MethodPatch && c.Path == path:
			var sent struct{ Body string }
			_ = json.Unmarshal([]byte(c.Body), &sent)
			issue.body = &sent.Body
			return ok(issue.view())
		case c.Method == http.MethodPost && c.Path == path+"/labels":
			var sent struct{ Labels []string }
			_ = json.Unmarshal([]byte(c.Body), &sent)
			issue.labels = append(issue.labels, sent.Labels...)
			return ok(issue.view()["labels"])
		case c.Method == http.MethodDelete && strings.HasPrefix(c.Path, path+"/labels/"):
			name, _ := url.PathUnescape(c.Path[strings.LastIndex(c.Path, "/")+1:])
			issue.labels = slices.DeleteFunc(issue.labels, func(label string) bool { return strings.EqualFold(label, name) })
			return ok(nil)
		case c.Method == http.MethodPost && c.Path == path+"/comments":
			return ok(map[string]any{"id": 5})
		}
		return unexpected(t, c)
	})
	return issue
}

func (i *reviewIssue) view() map[string]any {
	labels := []any{}
	for _, name := range i.labels {
		labels = append(labels, map[string]any{"name": name})
	}
	var body any
	if i.body != nil {
		body = *i.body
	}
	return map[string]any{"title": "Checkout shipping cost", "body": body, "labels": labels}
}

func (i *reviewIssue) sent() []string {
	i.mu.Lock()
	defer i.mu.Unlock()
	out := []string{}
	for _, c := range i.writes {
		out = append(out, c.Method+" "+c.Path)
	}
	return out
}

func (i *reviewIssue) clear() {
	i.mu.Lock()
	defer i.mu.Unlock()
	i.writes = nil
}

func (i *reviewIssue) current() string {
	i.mu.Lock()
	defer i.mu.Unlock()
	return text(i.body)
}

func reviewWrite(section *string, label *string, unchanged func(ctx context.Context, title, body string) (bool, error)) events.TicketReviewWrite {
	if unchanged == nil {
		unchanged = func(context.Context, string, string) (bool, error) { return true, nil }
	}
	return events.TicketReviewWrite{ObjectID: "7", URL: ptr("https://github.com/team/repository/issues/7"), Section: section, Label: label, Unchanged: unchanged}
}

var token = events.Credential{Token: "t"}

func TestKeepsThePersonTextPutsOneSectionAtTheEndAndTheLabelOnOnce(t *testing.T) {
	// Both sections carry their machine-readable record, which must survive the provider round trip.
	if ticket.Payload(passedReview) == nil || ticket.Payload(failedReview) == nil {
		t.Fatal("a review has no payload")
	}
	issue := newReviewIssue(t, ptr(person))
	connector, config := issue.f.connector(), issue.f.connection()
	var seen [][2]string
	result, err := connector.TicketReview(background, config, token, reviewWrite(ptr(passed.section()), ptr("add"),
		func(_ context.Context, title, body string) (bool, error) {
			seen = append(seen, [2]string{title, body})
			return true, nil
		}))
	if err != nil || result.Outcome != "written" {
		t.Fatalf("%+v %v", result, err)
	}
	// The check sees the issue as read right before the write.
	if want := [][2]string{{"Checkout shipping cost", person}}; !slices.Equal(seen, want) {
		t.Fatalf("unchanged saw %v", seen)
	}
	if want := []string{"PATCH /repos/team/repository/issues/7", "POST /repos/team/repository/issues/7/labels"}; !slices.Equal(issue.sent(), want) {
		t.Fatalf("writes %v", issue.sent())
	}
	if body := mustJSON(t, map[string]any{"body": person + "\n\n" + passed.section()}); issue.writes[0].Body != body {
		t.Fatalf("patch body %s", issue.writes[0].Body)
	}
	if issue.writes[1].Body != `{"labels":["`+ticket.ReviewLabel+`"]}` {
		t.Fatalf("label body %s", issue.writes[1].Body)
	}
	if ticket.WithoutSection(issue.current()) != person || !sameSection(readSection(t, issue.current()), passed.read()) {
		t.Fatalf("body %q", issue.current())
	}
	// The same marks again write nothing; a new verdict replaces the section and takes the label off.
	issue.clear()
	if _, err := connector.TicketReview(background, config, token, reviewWrite(ptr(passed.section()), ptr("add"), nil)); err != nil || len(issue.sent()) != 0 {
		t.Fatalf("again: %v %v", issue.sent(), err)
	}
	if _, err := connector.TicketReview(background, config, token, reviewWrite(ptr(failed.section()), ptr("remove"), nil)); err != nil {
		t.Fatal(err)
	}
	if want := []string{"PATCH /repos/team/repository/issues/7", "DELETE /repos/team/repository/issues/7/labels/" + ticket.ReviewLabel}; !slices.Equal(issue.sent(), want) {
		t.Fatalf("writes %v", issue.sent())
	}
	if issue.current() != person+"\n\n"+failed.section() || strings.Count(issue.current(), ticket.SectionStart) != 1 ||
		!sameSection(readSection(t, issue.current()), failed.read()) || len(issue.labels) != 0 {
		t.Fatalf("body %q labels %v", issue.current(), issue.labels)
	}
	// A label already off is not taken off again.
	issue.clear()
	if _, err := connector.TicketReview(background, config, token, reviewWrite(nil, ptr("remove"), nil)); err != nil || len(issue.sent()) != 0 {
		t.Fatalf("off again: %v %v", issue.sent(), err)
	}
}

func TestKeepsTextAPersonWroteAfterTheSectionAndWritesABodyThatHadNone(t *testing.T) {
	original := person + "\n\n" + failed.section() + "\n\nAdded later by a person."
	issue := newReviewIssue(t, ptr(original), "Milo-Ticket-Reviewed")
	if _, err := issue.f.connector().TicketReview(background, issue.f.connection(), token, reviewWrite(ptr(passed.section()), ptr("add"), nil)); err != nil {
		t.Fatal(err)
	}
	// The person's text, before and after the old section, is what remains outside the new one.
	if ticket.WithoutSection(issue.current()) != ticket.WithoutSection(original) || !strings.Contains(ticket.WithoutSection(original), "Added later by a person.") {
		t.Fatalf("body %q", issue.current())
	}
	if !strings.HasSuffix(issue.current(), "\n\n"+passed.section()) || !sameSection(readSection(t, issue.current()), passed.read()) {
		t.Fatalf("body %q", issue.current())
	}
	// The label a person already put on, in any case, is not added a second time.
	if want := []string{"PATCH /repos/team/repository/issues/7"}; !slices.Equal(issue.sent(), want) {
		t.Fatalf("writes %v", issue.sent())
	}
	empty := newReviewIssue(t, nil)
	if _, err := empty.f.connector().TicketReview(background, empty.f.connection(), token, reviewWrite(ptr(passed.section()), nil, nil)); err != nil {
		t.Fatal(err)
	}
	if empty.current() != passed.section() {
		t.Fatalf("body %q", empty.current())
	}
}

func TestWritesNothingOnceTheIssueNoLongerHoldsTheReviewedContent(t *testing.T) {
	issue := newReviewIssue(t, ptr(person))
	result, err := issue.f.connector().TicketReview(background, issue.f.connection(), token, reviewWrite(ptr(passed.section()), ptr("add"),
		func(context.Context, string, string) (bool, error) { return false, nil }))
	if err != nil || result.Outcome != "skipped" || len(issue.sent()) != 0 || issue.current() != person || len(issue.labels) != 0 {
		t.Fatalf("%+v %v %v", result, err, issue.sent())
	}
}

func TestShowsAPassedReviewStageOnTheCommentOnlyNeverAsAProgressLabel(t *testing.T) {
	issue := newReviewIssue(t, ptr(person))
	result, err := issue.f.connector().TicketWrite(background, issue.f.connection(), token, events.TicketWrite{
		ObjectID: "7", URL: ptr("https://github.com/team/repository/issues/7"), Body: "Milo marker", Marker: "marker",
		Stage: ptr(cstore.TicketReviewed), States: cstore.ProfileFactoryTrackerStates{TicketReviewed: ptr("Ready")},
	}, nil)
	if err != nil || result.CommentID != "5" || result.Transitioned || result.State.Present {
		t.Fatalf("%+v %v", result, err)
	}
	if want := []string{"POST /repos/team/repository/issues/7/comments"}; !slices.Equal(issue.sent(), want) {
		t.Fatalf("writes %v", issue.sent())
	}
}
