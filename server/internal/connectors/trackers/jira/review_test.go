package jira

import (
	"context"
	"encoding/json"
	"reflect"
	"strings"
	"sync"
	"testing"

	"github.com/haandol/milo/server/internal/connectors/events"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain/ticket"
	"github.com/haandol/milo/server/internal/jsjson"
)

// The ticket reviews of ticket-review-connectors: a passed and a failed one, with their records and seals.
var (
	passedReview = ticket.Shown{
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
	failedReview = ticket.Shown{
		Status:    cstore.TicketTicketReviewStatusFailed,
		Items:     cstore.TicketReviewItems{Goal: &cstore.TicketReviewItem{Text: "Show the shipping cost on the cart page.", Source: cstore.TicketReviewItemSourceTicket}},
		Scenarios: []cstore.TicketReviewScenario{},
		Missing:   []cstore.TicketReviewRequiredItem{cstore.Intent},
		Questions: []string{ticket.MissingQuestions[cstore.Intent]},
	}
	passedSeal, failedSeal = "0123456789abcdef0123", "fedcba9876543210fedc"
	passedSection          = ticket.Section(passedReview, passedSeal, ticket.Payload(passedReview))
	failedSection          = ticket.Section(failedReview, failedSeal, ticket.Payload(failedReview))
)

func sectionOf(seal string, review ticket.Shown) *cstore.TicketReviewSection {
	return &cstore.TicketReviewSection{Status: review.Status, Seal: seal, Payload: ticket.Payload(review)}
}

func para(text string) map[string]any {
	content := []any{}
	if text != "" {
		content = append(content, map[string]any{"type": "text", "text": text})
	}
	return map[string]any{"type": "paragraph", "content": content}
}

// jiraIssueState is a Jira issue whose description is an Atlassian document, as reads, edits and the search
// answer it, with every edit sent.
type jiraIssueState struct {
	mu          sync.Mutex
	description any
	labels      []any
	edits       []any
}

func reviewed(t *testing.T, content []any, labels ...string) (*events.Connector, *jiraIssueState) {
	t.Helper()
	issue := &jiraIssueState{labels: []any{}}
	for _, name := range labels {
		issue.labels = append(issue.labels, name)
	}
	if content != nil {
		issue.description = map[string]any{"type": "doc", "version": 1, "content": content}
	}
	connector, _ := serve(t, func(r request) (int, any) {
		issue.mu.Lock()
		defer issue.mu.Unlock()
		fields := func() map[string]any {
			return map[string]any{"summary": "Checkout shipping cost", "description": issue.description, "labels": issue.labels}
		}
		switch {
		case r.Method == "GET" && r.Path == "/rest/api/3/issue/10001?fields=summary,description,labels":
			return 200, map[string]any{"id": "10001", "fields": fields()}
		case r.Method == "PUT" && r.Path == "/rest/api/3/issue/10001":
			issue.edits = append(issue.edits, r.Body)
			body := r.Body.(map[string]any)
			if _, ok := body["fields"]; ok {
				// The description is kept as sent, in its key order, as the provider keeps the document.
				parsed, _ := jsjson.Parse(string(r.Raw))
				f, _ := parsed.(*jsjson.Object).Object("fields")
				d, _ := f.Get("description")
				issue.description = json.RawMessage(jsjson.MustStringify(d))
			}
			if u, ok := body["update"].(map[string]any); ok {
				for _, change := range u["labels"].([]any) {
					c := change.(map[string]any)
					if add, ok := c["add"]; ok {
						issue.labels = append(issue.labels, add)
					} else {
						kept := []any{}
						for _, l := range issue.labels {
							if l != c["remove"] {
								kept = append(kept, l)
							}
						}
						issue.labels = kept
					}
				}
			}
			return 204, nil
		case r.Method == "GET" && strings.HasPrefix(r.Path, "/rest/api/3/search/jql"):
			f := fields()
			f["created"], f["updated"] = "2026-11-03T01:00:00.000Z", "2026-11-04T01:00:00.000Z"
			f["status"] = map[string]any{"name": "To Do", "statusCategory": map[string]any{"key": "new"}}
			f["priority"] = nil
			return 200, map[string]any{"isLast": true, "issues": []any{map[string]any{"id": "10001", "key": "ORD-1", "fields": f}}}
		case r.Method == "GET" && strings.HasSuffix(r.Path, "/comment?maxResults=100"):
			return 200, map[string]any{"comments": []any{}}
		case r.Method == "GET" && r.Path == "/rest/api/3/myself":
			return 200, map[string]any{"accountId": "me"}
		case r.Method == "POST" && strings.HasSuffix(r.Path, "/comment"):
			return 200, map[string]any{"id": "10"}
		case r.Method == "GET" && strings.HasSuffix(r.Path, "/transitions"):
			return 200, map[string]any{"transitions": []any{map[string]any{"id": "21", "to": map[string]any{"name": "In Progress", "statusCategory": map[string]any{"key": "indeterminate"}}}}}
		}
		t.Errorf("unexpected %s %s", r.Method, r.Path)
		return 500, nil
	})
	return connector, issue
}

var person = []any{
	para("Show the shipping cost on the cart page."),
	map[string]any{"type": "bulletList", "content": []any{map[string]any{"type": "listItem", "content": []any{para("Customers abandon checkout.")}}}},
}

func reviewWrite(section string, label string, unchanged func(context.Context, string, string) (bool, error)) events.TicketReviewWrite {
	if unchanged == nil {
		unchanged = func(context.Context, string, string) (bool, error) { return true, nil }
	}
	return events.TicketReviewWrite{
		ObjectID: "10001", URL: ptr("https://github.com/team/repository/issues/7"), Section: &section, Label: &label, Unchanged: unchanged,
	}
}

var config = connection("ORD")

func TestKeepsThePersonNodesPutsOneSectionAtTheEndAndAddsTheLabelInOneEdit(t *testing.T) {
	connector, issue := reviewed(t, person)
	ctx, credential := context.Background(), events.Credential{Token: "t"}
	var title, body string
	unchanged := func(_ context.Context, gotTitle, gotBody string) (bool, error) {
		title, body = gotTitle, gotBody
		return true, nil
	}
	if _, err := connector.TicketReview(ctx, config, credential, reviewWrite(passedSection, "add", unchanged)); err != nil {
		t.Fatal(err)
	}
	if title != "Checkout shipping cost" || body != "Show the shipping cost on the cart page.\nCustomers abandon checkout." {
		t.Fatalf("read %q %q", title, body)
	}
	if len(issue.edits) != 1 {
		t.Fatalf("%d edits", len(issue.edits))
	}
	edit := issue.edits[0].(map[string]any)
	if !reflect.DeepEqual(edit["update"], map[string]any{"labels": []any{map[string]any{"add": ticket.ReviewLabel}}}) {
		t.Fatalf("update %v", edit["update"])
	}
	content := edit["fields"].(map[string]any)["description"].(map[string]any)["content"].([]any)
	if !reflect.DeepEqual(normalize(content[:2]), normalize(person)) {
		t.Fatalf("person nodes %v", content[:2])
	}
	// The section's markers are bold text, its other lines plain paragraphs.
	want := map[string]any{"type": "paragraph", "content": []any{map[string]any{"type": "text", "text": "Milo 티켓 리뷰 · 자동 작성", "marks": []any{map[string]any{"type": "strong"}}}}}
	if !reflect.DeepEqual(content[2], want) {
		t.Fatalf("start %v", content[2])
	}
	// What Milo reads back from the issue is the person's text and the review it wrote.
	read, err := connector.FetchIssues(ctx, config, credential, []string{"10001"}, nil, nil)
	if err != nil {
		t.Fatal(err)
	}
	if got := ticket.WithoutSection(read[0].Body); got != "Show the shipping cost on the cart page.\nCustomers abandon checkout." {
		t.Fatalf("person text %q", got)
	}
	if got := ticket.ReadSection(read[0].Body); !reflect.DeepEqual(got, sectionOf(passedSeal, passedReview)) {
		t.Fatalf("section %+v", got)
	}
	if !reflect.DeepEqual(read[0].Ticket.Labels, []string{ticket.ReviewLabel}) {
		t.Fatalf("labels %v", read[0].Ticket.Labels)
	}
	// The same marks again send no edit; a new verdict replaces the section and takes the label off.
	if _, err := connector.TicketReview(ctx, config, credential, reviewWrite(passedSection, "add", nil)); err != nil || len(issue.edits) != 1 {
		t.Fatalf("%d edits, %v", len(issue.edits), err)
	}
	if _, err := connector.TicketReview(ctx, config, credential, reviewWrite(failedSection, "remove", nil)); err != nil || len(issue.edits) != 2 {
		t.Fatalf("%d edits, %v", len(issue.edits), err)
	}
	if update := issue.edits[1].(map[string]any)["update"]; !reflect.DeepEqual(update, map[string]any{"labels": []any{map[string]any{"remove": ticket.ReviewLabel}}}) {
		t.Fatalf("update %v", update)
	}
	again, err := connector.FetchIssues(ctx, config, credential, []string{"10001"}, nil, nil)
	if err != nil {
		t.Fatal(err)
	}
	if got := ticket.ReadSection(again[0].Body); !reflect.DeepEqual(got, sectionOf(failedSeal, failedReview)) {
		t.Fatalf("section %+v", got)
	}
	if n := len(strings.Split(again[0].Body, "Milo 티켓 리뷰 · 자동 작성")); n != 2 {
		t.Fatalf("%d sections", n-1)
	}
	var stored map[string]any
	_ = json.Unmarshal(issue.description.(json.RawMessage), &stored)
	kept := stored["content"].([]any)
	if !reflect.DeepEqual(normalize(kept[:2]), normalize(person)) || len(issue.labels) != 0 {
		t.Fatalf("issue %v %v", kept[:2], issue.labels)
	}
}

// normalize reads a value as the JSON a request carried, so built and decoded values compare alike.
func normalize(v any) any {
	switch x := v.(type) {
	case []any:
		out := make([]any, len(x))
		for i, item := range x {
			out[i] = normalize(item)
		}
		return out
	case map[string]any:
		out := map[string]any{}
		for k, item := range x {
			out[k] = normalize(item)
		}
		return out
	}
	return v
}

func TestTakesOffTheLabelAsThePersonSpelledItAndWritesASectionIntoAnEmptyDescription(t *testing.T) {
	connector, issue := reviewed(t, nil, "Milo-Ticket-Reviewed", "backend")
	if _, err := connector.TicketReview(context.Background(), config, events.Credential{Token: "t"}, reviewWrite(passedSection, "remove", nil)); err != nil {
		t.Fatal(err)
	}
	edit := issue.edits[0].(map[string]any)
	if !reflect.DeepEqual(edit["update"], map[string]any{"labels": []any{map[string]any{"remove": "Milo-Ticket-Reviewed"}}}) {
		t.Fatalf("update %v", edit["update"])
	}
	if kind := edit["fields"].(map[string]any)["description"].(map[string]any)["type"]; kind != "doc" {
		t.Fatalf("type %v", kind)
	}
	if !reflect.DeepEqual(issue.labels, []any{"backend"}) {
		t.Fatalf("labels %v", issue.labels)
	}
}

func TestWritesNoReviewMarksOnceTheIssueNoLongerHoldsTheReviewedContent(t *testing.T) {
	connector, issue := reviewed(t, person)
	result, err := connector.TicketReview(context.Background(), config, events.Credential{Token: "t"},
		reviewWrite(passedSection, "add", func(context.Context, string, string) (bool, error) { return false, nil }))
	if err != nil || result.Outcome != "skipped" || len(issue.edits) != 0 || len(issue.labels) != 0 {
		t.Fatalf("%+v %v %v", result, err, issue.edits)
	}
}

func TestMovesAPassedReviewOnlyToTheStatusTheDefinitionNamesForIt(t *testing.T) {
	connector, _ := reviewed(t, person)
	stage := cstore.TicketReviewed
	result, err := connector.TicketWrite(context.Background(), config, events.Credential{Token: "t"}, events.TicketWrite{
		ObjectID: "10001", Body: "Milo marker", Marker: "marker", Stage: &stage,
	}, nil)
	// Without a named status no transition of any category is taken.
	if err != nil || result.CommentID != "10" || result.Transitioned || result.State.Present {
		t.Fatalf("%+v %v", result, err)
	}
}
