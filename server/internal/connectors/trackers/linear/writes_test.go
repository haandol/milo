package linear

import (
	"context"
	"fmt"
	"reflect"
	"regexp"
	"slices"
	"strings"
	"testing"

	"github.com/haandol/milo/server/internal/connectors/events"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/ticket"
)

const marker = "Milo 상태 코멘트 · 자동 갱신"

// ticket-write-back 'provider ticket writes': 'moves a Linear issue to the started or completed state of its
// team'.
func TestMovesAnIssueToTheStartedOrCompletedStateOfItsTeam(t *testing.T) {
	s := newServer(t, func(request sent) (int, string) {
		switch request.name {
		case "MiloIssue":
			return 200, json(obj("data", obj("issue", obj("id", "issue",
				"team", obj("states", obj("nodes", list(
					obj("id", "s-done", "name", "Done", "type", "completed", "position", 3.0),
					obj("id", "s-progress", "name", "In Progress", "type", "started", "position", 1.0),
					obj("id", "s-review", "name", "In Review", "type", "started", "position", 2.0)))),
				"comments", obj("nodes", list())))))
		case "MiloViewer":
			return 200, json(obj("data", obj("viewer", obj("id", "me"))))
		case "MiloTeam":
			return 200, json(obj("data", obj("teams", obj("nodes", list(obj("id", "team"))))))
		}
		if strings.Contains(request.query, "commentCreate") {
			return 200, json(obj("data", obj("commentCreate", obj("success", true, "comment", obj("id", "c1")))))
		}
		return 200, json(obj("data", obj("issueUpdate", obj("success", true))))
	})
	connector := s.connector(t)
	config := s.connection("ABC")
	config.AllowedKinds = []string{}
	credential := events.Credential{Token: "t"}
	access, err := connector.TicketAccess(ctx, config, credential)
	if err != nil || access.State != "confirmed" || access.Reason != nil {
		t.Fatalf("access %+v %v", access, err)
	}
	write := func(commentID *string, stage cstore.TicketStatusRecordStage) events.TicketWrite {
		return events.TicketWrite{ObjectID: "issue", URL: ptr("https://github.com/team/repository/issues/7"), CommentID: commentID,
			Body: "**Milo 진행 상황**\n- 단계: PR 리뷰 중\n\n" + marker, Marker: marker, Stage: &stage}
	}
	last := func() string { requests := s.requests(); return requests[len(requests)-1].vars() }
	outcome, err := connector.TicketWrite(ctx, config, credential, write(nil, cstore.TicketStatusRecordStageStarted), nil)
	if state, ok := outcome.State.Get(); err != nil || outcome.CommentID != "c1" || !outcome.Transitioned || !ok || state != "In Progress" {
		t.Fatalf("started %+v %v", outcome, err)
	}
	if last() != `{"id":"issue","state":"s-progress"}` {
		t.Fatalf("started sent %s", last())
	}
	if _, err := connector.TicketWrite(ctx, config, credential, write(ptr("c1"), cstore.TicketStatusRecordStageReview), nil); err != nil || last() != `{"id":"issue","state":"s-review"}` {
		t.Fatalf("review sent %s %v", last(), err)
	}
	if _, err := connector.TicketWrite(ctx, config, credential, write(ptr("c1"), cstore.TicketStatusRecordStageDone), nil); err != nil || last() != `{"id":"issue","state":"s-done"}` {
		t.Fatalf("done sent %s %v", last(), err)
	}
}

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

const person = "Show the shipping cost on the cart page.\n\nCustomers abandon checkout otherwise."

type label struct {
	id, name string
	group    bool
	team     *string
}

// linearIssueState is a Linear issue of team `team-1` and the workspace's labels, as GraphQL reads and
// mutations change them.
type linearIssueState struct {
	*linearServer
	description *string
	labelIDs    []string
	labels      []label
}

func reviewFake(t *testing.T, description *string, labels []label, carried []string) *linearIssueState {
	f := &linearIssueState{description: description, labelIDs: append([]string{}, carried...), labels: labels}
	created := 0
	find := func(id string) label {
		for _, l := range f.labels {
			if l.id == id {
				return l
			}
		}
		t.Fatalf("no label %s", id)
		return label{}
	}
	f.linearServer = newServer(t, func(request sent) (int, string) {
		variables := request.variables
		switch request.name {
		case "MiloReviewIssue":
			nodes := []any{}
			for _, id := range f.labelIDs {
				nodes = append(nodes, obj("id", id, "name", find(id).name))
			}
			var description any
			if f.description != nil {
				description = *f.description
			}
			return 200, json(obj("data", obj("issue", obj("id", "issue-1", "title", "Checkout shipping cost",
				"description", description, "team", obj("id", "team-1"), "labels", obj("nodes", nodes)))))
		case "MiloReviewLabels":
			name, _ := variables.String("name")
			nodes := []any{}
			for _, l := range f.labels {
				if strings.EqualFold(l.name, name) {
					var team any
					if l.team != nil {
						team = obj("id", *l.team)
					}
					node := obj("id", l.id, "name", l.name)
					if l.group {
						node.Set("isGroup", true)
					}
					node.Set("team", team)
					nodes = append(nodes, node)
				}
			}
			return 200, json(obj("data", obj("issueLabels", obj("nodes", nodes))))
		case "MiloReviewLabelCreate":
			created++
			name, _ := variables.String("name")
			team, _ := variables.String("team")
			id := "created-" + json(float64(created))
			f.labels = append(f.labels, label{id: id, name: name, team: &team})
			return 200, json(obj("data", obj("issueLabelCreate", obj("success", true, "issueLabel", obj("id", id)))))
		case "MiloReviewMarks":
			input, _ := variables.Object("input")
			if next, ok := input.String("description"); ok {
				f.description = &next
			}
			removed, _ := input.Get("removedLabelIds")
			added, _ := input.Get("addedLabelIds")
			kept := []string{}
			for _, id := range f.labelIDs {
				if list, ok := removed.([]any); !ok || !slices.Contains(list, any(id)) {
					kept = append(kept, id)
				}
			}
			if list, ok := added.([]any); ok {
				for _, id := range list {
					kept = append(kept, id.(string))
				}
			}
			f.labelIDs = kept
			return 200, json(obj("data", obj("issueUpdate", obj("success", true))))
		case "MiloIssue":
			return 200, json(obj("data", obj("issue", obj("id", "issue-1",
				"team", obj("states", obj("nodes", list(
					obj("id", "s1", "name", "Todo", "type", "unstarted", "position", 1.0),
					obj("id", "s2", "name", "Ready", "type", "unstarted", "position", 2.0),
					obj("id", "s3", "name", "In Progress", "type", "started", "position", 3.0)))),
				"comments", obj("nodes", list())))))
		case "MiloViewer":
			return 200, json(obj("data", obj("viewer", obj("id", "me"))))
		case "MiloCommentCreate":
			return 200, json(obj("data", obj("commentCreate", obj("success", true, "comment", obj("id", "c1")))))
		case "MiloIssueState":
			return 200, json(obj("data", obj("issueUpdate", obj("success", true))))
		}
		t.Errorf("unexpected %s", request.name)
		return 500, ""
	})
	return f
}

var mutationName = regexp.MustCompile(`Create|Marks|State`)

func mutations(requests []sent) []string {
	out := []string{}
	for _, r := range requests {
		if mutationName.MatchString(r.name) {
			out = append(out, r.name)
		}
	}
	return out
}

func reviewWrite(overrides func(*events.TicketReviewWrite)) events.TicketReviewWrite {
	write := events.TicketReviewWrite{
		ObjectID: "issue-1", URL: ptr("https://github.com/team/repository/issues/7"), Section: ptr(passedSection), Label: ptr("add"),
		Unchanged: func(context.Context, string, string) (bool, error) { return true, nil },
	}
	if overrides != nil {
		overrides(&write)
	}
	return write
}

func sectionOf(seal string, review ticket.Shown) *cstore.TicketReviewSection {
	return &cstore.TicketReviewSection{Status: review.Status, Seal: seal, Payload: ticket.Payload(review)}
}

// ticket-review-connectors 'Linear review marks': 'creates the team label only when none exists and updates
// the issue once'.
func TestCreatesTheTeamLabelOnlyWhenNoneExistsAndUpdatesTheIssueOnce(t *testing.T) {
	f := reviewFake(t, ptr(person), []label{{id: "other-team", name: ticket.ReviewLabel, team: ptr("team-2")}}, nil)
	connector := f.connector(t)
	config := f.connection("ABC")
	var seen [][2]string
	_, err := connector.TicketReview(ctx, config, events.Credential{Token: "t"}, reviewWrite(func(w *events.TicketReviewWrite) {
		w.Unchanged = func(_ context.Context, title, body string) (bool, error) {
			seen = append(seen, [2]string{title, body})
			return true, nil
		}
	}))
	if err != nil {
		t.Fatal(err)
	}
	if len(seen) != 1 || seen[0] != [2]string{"Checkout shipping cost", person} {
		t.Fatalf("unchanged saw %v", seen)
	}
	requests := f.requests()
	// Another team's label cannot go on this issue, so the team gets its own.
	createdLabel := false
	for _, r := range requests {
		if r.name == "MiloReviewLabelCreate" {
			createdLabel = true
			if r.vars() != json(obj("name", ticket.ReviewLabel, "team", "team-1")) {
				t.Fatalf("label create %s", r.vars())
			}
		}
	}
	if !createdLabel {
		t.Fatal("no team label was created")
	}
	last := requests[len(requests)-1]
	want := json(obj("id", "issue-1", "input", obj("description", person+"\n\n"+passedSection, "addedLabelIds", list("created-1"))))
	if last.name != "MiloReviewMarks" || last.vars() != want {
		t.Fatalf("marks %s %s\nwant %s", last.name, last.vars(), want)
	}
	if got := ticket.ReadSection(*f.description); !reflect.DeepEqual(got, sectionOf(passedSeal, passedReview)) {
		t.Fatalf("section read back %+v", got)
	}
	// Marks already as wanted send no mutation and make no second label.
	f.clear()
	if _, err := connector.TicketReview(ctx, config, events.Credential{Token: "t"}, reviewWrite(nil)); err != nil {
		t.Fatal(err)
	}
	if got := mutations(f.requests()); len(got) != 0 {
		t.Fatalf("mutations %v", got)
	}
	named := 0
	for _, l := range f.labels {
		if l.name == ticket.ReviewLabel {
			named++
		}
	}
	if named != 2 {
		t.Fatalf("%d labels of the name", named)
	}
}

// 'uses an existing workspace or team label of the name, whatever its case, and takes it off again'.
func TestUsesAnExistingWorkspaceOrTeamLabelOfTheNameWhateverItsCaseAndTakesItOffAgain(t *testing.T) {
	f := reviewFake(t, ptr(person+"\n\n"+failedSection), []label{
		{id: "group", name: ticket.ReviewLabel, group: true},
		{id: "workspace", name: "Milo-Ticket-Reviewed"},
	}, nil)
	connector := f.connector(t)
	config := f.connection("ABC")
	if _, err := connector.TicketReview(ctx, config, events.Credential{Token: "t"}, reviewWrite(nil)); err != nil {
		t.Fatal(err)
	}
	if got := mutations(f.requests()); !slices.Equal(got, []string{"MiloReviewMarks"}) {
		t.Fatalf("mutations %v", got)
	}
	if !slices.Equal(f.labelIDs, []string{"workspace"}) || *f.description != person+"\n\n"+passedSection {
		t.Fatalf("issue %v %q", f.labelIDs, *f.description)
	}
	f.clear()
	if _, err := connector.TicketReview(ctx, config, events.Credential{Token: "t"}, reviewWrite(func(w *events.TicketReviewWrite) {
		w.Section, w.Label = nil, ptr("remove")
	})); err != nil {
		t.Fatal(err)
	}
	requests := f.requests()
	if got := requests[len(requests)-1].vars(); got != `{"id":"issue-1","input":{"removedLabelIds":["workspace"]}}` {
		t.Fatalf("remove %s", got)
	}
	if len(f.labelIDs) != 0 || len(f.labels) != 2 {
		t.Fatalf("labels %v %v", f.labelIDs, f.labels)
	}
}

// 'writes nothing once the issue no longer holds the reviewed content'.
func TestWritesNoReviewMarksOnceTheIssueNoLongerHoldsTheReviewedContent(t *testing.T) {
	f := reviewFake(t, ptr(person), nil, nil)
	result, err := f.connector(t).TicketReview(ctx, f.connection("ABC"), events.Credential{Token: "t"}, reviewWrite(func(w *events.TicketReviewWrite) {
		w.Unchanged = func(context.Context, string, string) (bool, error) { return false, nil }
	}))
	if err != nil || result.Outcome != "skipped" {
		t.Fatalf("%+v %v", result, err)
	}
	if got := names(f.requests()); !slices.Equal(got, []string{"MiloReviewIssue"}) {
		t.Fatalf("sent %v", got)
	}
	if *f.description != person || len(f.labelIDs) != 0 {
		t.Fatalf("issue changed: %q %v", *f.description, f.labelIDs)
	}
}

// 'moves a passed review only to the state the definition names for it'.
func TestMovesAPassedReviewOnlyToTheStateTheDefinitionNamesForIt(t *testing.T) {
	f := reviewFake(t, ptr(person), nil, nil)
	connector := f.connector(t)
	config := f.connection("ABC")
	stage := cstore.TicketReviewed
	write := events.TicketWrite{ObjectID: "issue-1", Body: "Milo marker", Marker: "marker", Stage: &stage}
	outcome, err := connector.TicketWrite(ctx, config, events.Credential{Token: "t"}, write, nil)
	if err != nil || outcome.CommentID != "c1" || outcome.Transitioned || outcome.State.Present {
		t.Fatalf("unnamed %+v %v", outcome, err)
	}
	if got := mutations(f.requests()); !slices.Equal(got, []string{"MiloCommentCreate"}) {
		t.Fatalf("mutations %v", got)
	}
	f.clear()
	write.States = cstore.ProfileFactoryTrackerStates{TicketReviewed: ptr("Ready")}
	outcome, err = connector.TicketWrite(ctx, config, events.Credential{Token: "t"}, write, nil)
	if state, ok := outcome.State.Get(); err != nil || outcome.CommentID != "c1" || !outcome.Transitioned || !ok || state != "Ready" {
		t.Fatalf("named %+v %v", outcome, err)
	}
	moved := false
	for _, r := range f.requests() {
		if r.name == "MiloIssueState" {
			moved = true
			if r.vars() != `{"id":"issue-1","state":"s2"}` {
				t.Fatalf("state %s", r.vars())
			}
		}
	}
	if !moved {
		t.Fatal("the issue was not moved")
	}
}

// linearRefusal is Linear's answer to an operation it refuses the credential: a GraphQL error of the type.
func linearRefusal(kind string) string {
	return json(obj("errors", list(obj("message", "raw provider text", "extensions", obj("type", kind)))))
}

// A write Linear refuses the credential, as a read-only API key's, is provider_denied whether Linear answers it
// with 200 or 400: the refused update of Milo's comment is not taken for a deleted comment, so no second
// comment is created, and a refused new comment or state move is denied too. An ordinary 400 stays unclear.
func TestAWriteLinearRefusesTheCredentialIsDeniedAndCreatesNoComment(t *testing.T) {
	for _, status := range []int{200, 400} {
		for _, kind := range []string{"forbidden", "authentication error"} {
			t.Run(fmt.Sprintf("%d %s", status, kind), func(t *testing.T) {
				refuse := map[string]bool{}
				s := newServer(t, func(request sent) (int, string) {
					if refuse[request.name] {
						return status, linearRefusal(kind)
					}
					switch request.name {
					case "MiloIssue":
						return 200, json(obj("data", obj("issue", obj("id", "issue",
							"team", obj("states", obj("nodes", list(obj("id", "s-progress", "name", "In Progress", "type", "started", "position", 1.0)))),
							"comments", obj("nodes", list())))))
					case "MiloViewer":
						return 200, json(obj("data", obj("viewer", obj("id", "me"))))
					case "MiloCommentCreate":
						return 200, json(obj("data", obj("commentCreate", obj("success", true, "comment", obj("id", "c2")))))
					}
					return 200, json(obj("data", obj("issueUpdate", obj("success", true))))
				})
				connector := s.connector(t)
				config := s.connection("ABC")
				credential := events.Credential{Token: "read-only"}
				stage := cstore.TicketStatusRecordStageStarted
				write := func(commentID *string) events.TicketWrite {
					return events.TicketWrite{ObjectID: "issue", CommentID: commentID, Body: "**Milo 진행 상황**\n\n" + marker, Marker: marker, Stage: &stage}
				}

				refuse["MiloCommentUpdate"] = true
				_, err := connector.TicketWrite(ctx, config, credential, write(ptr("c1")), nil)
				if got := code(t, err); got != domain.ProviderDenied {
					t.Fatalf("a refused comment update answered %s", got)
				}
				if sentNames := mutations(s.requests()); len(sentNames) != 0 {
					t.Fatalf("after a refused comment update sent %v", sentNames)
				}

				s.clear()
				refuse["MiloCommentCreate"] = true
				if _, err := connector.TicketWrite(ctx, config, credential, write(nil), nil); code(t, err) != domain.ProviderDenied {
					t.Fatalf("a refused new comment answered %v", err)
				}

				refuse["MiloCommentCreate"], refuse["MiloIssueState"] = false, true
				if _, err := connector.TicketWrite(ctx, config, credential, write(nil), nil); code(t, err) != domain.ProviderDenied {
					t.Fatalf("a refused state move answered %v", err)
				}
			})
		}
	}

	// A 400 that does not refuse the credential says nothing of what the write did.
	s := newServer(t, func(request sent) (int, string) {
		if request.name == "MiloCommentCreate" {
			return 400, json(obj("errors", list(obj("message", "raw provider text", "extensions", obj("type", "invalid input")))))
		}
		return 200, json(obj("data", obj("issue", obj("id", "issue", "team", obj("states", obj("nodes", list())), "comments", obj("nodes", list())))))
	})
	_, err := s.connector(t).TicketWrite(ctx, s.connection("ABC"), events.Credential{Token: "t"},
		events.TicketWrite{ObjectID: "issue", Body: marker, Marker: marker}, nil)
	if got := code(t, err); got != domain.OutcomeUnknown {
		t.Fatalf("an ordinary 400 to a write answered %s", got)
	}
}

// A read Linear refuses the credential is provider_denied, so the connection's write access check reports the
// provider refused access rather than an unknown answer.
func TestAReadLinearRefusesTheCredentialIsDenied(t *testing.T) {
	s := newServer(t, func(sent) (int, string) { return 400, linearRefusal("authentication error") })
	connector := s.connector(t)
	credential := events.Credential{Token: "revoked"}
	access, err := connector.TicketAccess(ctx, s.connection("ABC"), credential)
	if err != nil || access.State != "denied" || access.Reason == nil {
		t.Fatalf("access %+v %v", access, err)
	}
	if _, err := connector.Poll(ctx, s.connection("ABC"), credential, events.PollOptions{}); code(t, err) != domain.ProviderDenied {
		t.Fatalf("a refused poll answered %v", err)
	}
}
