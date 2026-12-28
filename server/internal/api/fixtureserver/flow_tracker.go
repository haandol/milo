package main

import (
	"context"
	"fmt"
	"slices"
	"sync"
	"time"

	"github.com/haandol/milo/server/internal/api/platform"
	"github.com/haandol/milo/server/internal/connectors/events"
	rt "github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/ticket"
)

// The states of the flow's team, as flowDefinition names them. A backlog ticket is out of work.
const (
	stateTodo     = "Todo"
	stateProgress = "In Progress"
	stateReview   = "In Review"
	stateDone     = "Done"
	stateBacklog  = "Backlog"
)

// flowIssue is one ticket as its tracker holds it.
type flowIssue struct {
	id, title, body, state string
	labels                 []string
	comments               map[string]string
	created, updated       float64
}

// flowTracker is a tracker with one team per connection scope that keeps what Milo and people write on its
// tickets: it answers polls and rereads with the tickets as they are, and takes comments, transitions, the
// ticket review section and its label the way the shipped Linear adapter leaves them on an issue.
type flowTracker struct {
	shipped *events.Connector
	now     func() int64
	mu      sync.Mutex
	issues  map[string]*flowIssue // by connection scope
}

var _ platform.EventPort = (*flowTracker)(nil)

func (t *flowTracker) Capabilities(provider string) events.Capabilities {
	return t.shipped.Capabilities(provider)
}

// touch records a change of an issue, which the next poll reads.
func (t *flowTracker) touch(issue *flowIssue) {
	issue.updated = max(float64(t.now()), issue.updated+1)
}

// open has a person file the team's ticket.
func (t *flowTracker) open(scope, title, body string) {
	t.mu.Lock()
	defer t.mu.Unlock()
	at := float64(t.now())
	t.issues[scope] = &flowIssue{id: "issue-" + scope, title: title, body: body, state: stateTodo, labels: []string{},
		comments: map[string]string{}, created: at, updated: at}
}

// edit has a person change the team's ticket.
func (t *flowTracker) edit(scope string, change func(issue *flowIssue)) {
	t.mu.Lock()
	defer t.mu.Unlock()
	issue := t.issues[scope]
	change(issue)
	t.touch(issue)
}

// read is a copy of the team's ticket as it is.
func (t *flowTracker) read(scope string) flowIssue {
	t.mu.Lock()
	defer t.mu.Unlock()
	issue := *t.issues[scope]
	issue.labels = slices.Clone(issue.labels)
	comments := map[string]string{}
	for id, body := range issue.comments {
		comments[id] = body
	}
	issue.comments = comments
	return issue
}

func (t *flowTracker) event(scope string, issue *flowIssue) events.IncomingEvent {
	kind := rt.Updated
	switch {
	case issue.state == stateDone:
		kind = rt.EventKindClosed
	case issue.created == issue.updated:
		kind = rt.EventKindCreated
	}
	state, created := issue.state, issue.created
	return events.IncomingEvent{
		IncomingEvent: rt.IncomingEvent{ObjectID: issue.id, Revision: fmt.Sprint(int64(issue.updated)), OccurredAt: issue.updated,
			Kind: kind, Title: issue.title, Body: issue.body, URL: text("https://linear.app/fixture/issue/" + scope + "-1")},
		Ticket: &events.Ticket{Identifier: text(scope + "-1"), State: &state, Labels: slices.Clone(issue.labels), CreatedAt: &created},
	}
}

func (t *flowTracker) Poll(_ context.Context, connection cstore.EventConnection, _ events.Credential, _ events.PollOptions) (*events.PollResult, error) {
	t.mu.Lock()
	defer t.mu.Unlock()
	result := &events.PollResult{Events: []events.IncomingEvent{}}
	if issue := t.issues[connection.Scope]; issue != nil {
		result.Events = append(result.Events, t.event(connection.Scope, issue))
		result.Cursor = text(time.UnixMilli(int64(issue.updated)).UTC().Format("2006-01-02T15:04:05.000Z"))
	}
	return result, nil
}

func (t *flowTracker) FetchIssues(_ context.Context, connection cstore.EventConnection, _ events.Credential, ids []string,
	_ map[string]string, _ *float64) ([]events.IncomingEvent, error) {
	t.mu.Lock()
	defer t.mu.Unlock()
	found := []events.IncomingEvent{}
	if issue := t.issues[connection.Scope]; issue != nil && slices.Contains(ids, issue.id) {
		found = append(found, t.event(connection.Scope, issue))
	}
	return found, nil
}

func (t *flowTracker) TicketAccess(context.Context, cstore.EventConnection, events.Credential) (events.TicketAccess, error) {
	return events.TicketAccess{State: "confirmed"}, nil
}

// issue is the connection's ticket objectID, under the lock.
func (t *flowTracker) issue(connection cstore.EventConnection, objectID string) (*flowIssue, error) {
	issue := t.issues[connection.Scope]
	if issue == nil || issue.id != objectID {
		return nil, domain.NewError(domain.NotFound)
	}
	return issue, nil
}

func (t *flowTracker) TicketWrite(ctx context.Context, connection cstore.EventConnection, _ events.Credential, input events.TicketWrite,
	sending events.TicketTransitionSending) (events.TicketWriteOutcome, error) {
	t.mu.Lock()
	issue, err := t.issue(connection, input.ObjectID)
	if err != nil {
		t.mu.Unlock()
		return events.TicketWriteOutcome{}, err
	}
	id := "comment-" + input.ObjectID
	if input.CommentID != nil {
		id = *input.CommentID
	}
	issue.comments[id] = input.Body
	current := issue.state
	t.mu.Unlock()
	outcome := events.TicketWriteOutcome{CommentID: id}
	if input.Stage == nil {
		return outcome, nil
	}
	target := map[cstore.TicketStatusRecordStage]*string{"started": input.States.Started, "review": input.States.Review,
		"done": input.States.Done}[*input.Stage]
	// Milo's transitions only go forward.
	order := []string{stateBacklog, stateTodo, stateProgress, stateReview, stateDone}
	if target == nil || slices.Index(order, *target) <= slices.Index(order, current) {
		return outcome, nil
	}
	if sending != nil {
		if err := sending(ctx, *target); err != nil {
			return outcome, err
		}
	}
	t.mu.Lock()
	issue.state = *target
	t.touch(issue)
	t.mu.Unlock()
	outcome.Transitioned, outcome.State = true, cstore.Of(*target)
	return outcome, nil
}

func (t *flowTracker) TicketReview(ctx context.Context, connection cstore.EventConnection, _ events.Credential,
	input events.TicketReviewWrite) (events.TicketReviewWriteResult, error) {
	t.mu.Lock()
	issue, err := t.issue(connection, input.ObjectID)
	if err != nil {
		t.mu.Unlock()
		return events.TicketReviewWriteResult{}, err
	}
	title, body := issue.title, issue.body
	t.mu.Unlock()
	unchanged, err := input.Unchanged(ctx, title, body)
	if err != nil {
		return events.TicketReviewWriteResult{}, err
	}
	t.mu.Lock()
	defer t.mu.Unlock()
	if !unchanged || issue.title != title || issue.body != body {
		return events.TicketReviewWriteResult{Outcome: "skipped"}, nil
	}
	if input.Section != nil {
		issue.body = ticket.WithSection(body, *input.Section)
	}
	if input.Label != nil {
		issue.labels = slices.DeleteFunc(issue.labels, func(label string) bool { return label == ticket.ReviewLabel })
		if *input.Label == "add" {
			issue.labels = append(issue.labels, ticket.ReviewLabel)
		}
	}
	t.touch(issue)
	return events.TicketReviewWriteResult{Outcome: "written"}, nil
}
