// Package linear is the Linear tracker: issues are taken in by poll, read again by id and
// written back by comment and workflow state, all through Linear's GraphQL API. Milo's ticket review section
// goes at the end of the issue's description and its ticket review label on the issue.
package linear

import (
	"context"
	"errors"
	"math"
	"regexp"
	"slices"
	"sort"
	"strings"

	"github.com/haandol/milo/server/internal/connectors/events"
	"github.com/haandol/milo/server/internal/connectors/providerhttp"
	"github.com/haandol/milo/server/internal/connectors/trackers/tracker"
	"github.com/haandol/milo/server/internal/connectors/values"
	"github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/ticket"
	"github.com/haandol/milo/server/internal/js"
	"github.com/haandol/milo/server/internal/jsjson"
)

// Capabilities: issues are taken in, read again and written back by comment and workflow state; progress is
// not shown as labels.
var Capabilities = events.Capabilities{
	Creatable: true, Intake: true, Poll: true, Tickets: true, Reread: true, WriteBack: true,
	LabelProgress: false, TicketReviewSection: true, TicketReviewLabel: true,
}

const (
	issueFields  = "id identifier title description url priority createdAt updatedAt state { type name } labels(first: 100) { nodes { name } }"
	teamQuery    = "query MiloTeam($team: String!) { teams(filter: {key: {eq: $team}}) { nodes { id } } }"
	issueQuery   = "query MiloIssue($id: String!) { issue(id: $id) { id team { states { nodes { id name type position } } } comments(first: 100) { nodes { id body user { id } } } } }"
	viewerQuery  = "query MiloViewer { viewer { id } }"
	reviewIssue  = "query MiloReviewIssue($id: String!) { issue(id: $id) { id title description team { id } labels(first: 100) { nodes { id name } } } }"
	reviewLabels = "query MiloReviewLabels($name: String!) { issueLabels(filter: {name: {eqIgnoreCase: $name}}, first: 50) { nodes { id name isGroup team { id } } } }"
	labelCreate  = "mutation MiloReviewLabelCreate($name: String!, $team: String!) { issueLabelCreate(input: {name: $name, teamId: $team}) { success issueLabel { id } } }"
	reviewMarks  = "mutation MiloReviewMarks($id: String!, $input: IssueUpdateInput!) { issueUpdate(id: $id, input: $input) { success } }"
	commentEdit  = "mutation MiloCommentUpdate($id: String!, $body: String!) { commentUpdate(id: $id, input: {body: $body}) { success } }"
	commentMake  = "mutation MiloCommentCreate($issue: String!, $body: String!) { commentCreate(input: {issueId: $issue, body: $body}) { success comment { id } } }"
	issueState   = "mutation MiloIssueState($id: String!, $state: String!) { issueUpdate(id: $id, input: {stateId: $state}) { success } }"
	byIDQuery    = "query MiloIssuesById($team: String!, $ids: [ID!], $after: String) { issues(first: 100, after: $after, filter: {team: {key: {eq: $team}}, id: {in: $ids}}) { nodes { " + issueFields + " } pageInfo { hasNextPage endCursor } } }"
)

// Tracker is the Linear adapter over the connector's provider HTTP client.
type Tracker struct {
	http *providerhttp.Client
}

// New is the Linear adapter.
func New(http *providerhttp.Client) events.Adapter { return &Tracker{http: http} }

// Provider is `linear`.
func (*Tracker) Provider() string { return "linear" }

// Capabilities are Linear's declared capabilities.
func (*Tracker) Capabilities() events.Capabilities { return Capabilities }

// PollStepMS: `updatedAt` filters tell changes apart to the millisecond.
func (*Tracker) PollStepMS() float64 { return 1 }

var reviewPattern = regexp.MustCompile(`(?i)review`)

func isReviewLabel(label *jsjson.Object) bool {
	name, ok := label.String("name")
	return ok && domain.NormalizeName(name) == ticket.ReviewLabel
}

func linearTicket(row *jsjson.Object) (*events.Ticket, error) {
	state, err := values.Child(row, "state")
	if err != nil {
		return nil, err
	}
	labels := values.Member(row, "labels")
	var list any = []any{}
	switch v := labels.(type) {
	case []any:
		list = v
	case *jsjson.Object:
		if v != nil {
			list = values.Member(v, "nodes")
		}
	}
	var priority *float64
	if p, ok := values.Member(row, "priority").(float64); ok && p == math.Trunc(p) && p >= 1 && p <= 4 {
		priority = &p
	}
	return &events.Ticket{
		Identifier: tracker.NameOrNull(values.Member(row, "identifier")),
		State:      tracker.NameOrNull(values.Member(state, "name")),
		Labels:     tracker.LabelsOf(list),
		Priority:   priority,
		CreatedAt:  tracker.CreatedTime(values.Member(row, "createdAt")),
	}, nil
}

func closedState(value *jsjson.Object) (bool, error) {
	state, err := values.Child(value, "state")
	if err != nil {
		return false, err
	}
	kind := js.String(values.Member(state, "type"))
	return kind == "completed" || kind == "canceled", nil
}

func linearIssue(row *jsjson.Object) (events.IncomingEvent, error) {
	objectID, err := values.String(values.Member(row, "id"))
	if err != nil {
		return events.IncomingEvent{}, err
	}
	occurredAt, err := tracker.Timestamp(values.Member(row, "updatedAt"))
	if err != nil {
		return events.IncomingEvent{}, err
	}
	closed, err := closedState(row)
	if err != nil {
		return events.IncomingEvent{}, err
	}
	kind := runtime.Updated
	if closed {
		kind = runtime.EventKindClosed
	} else if js.StrictEqual(values.Member(row, "createdAt"), values.Member(row, "updatedAt")) {
		kind = runtime.EventKindCreated
	}
	title, err := values.String(values.Member(row, "title"))
	if err != nil {
		return events.IncomingEvent{}, err
	}
	body, _ := row.String("description")
	url, err := values.String(values.Member(row, "url"))
	if err != nil {
		return events.IncomingEvent{}, err
	}
	ticketOf, err := linearTicket(row)
	if err != nil {
		return events.IncomingEvent{}, err
	}
	return tracker.Normalized(tracker.Event{ObjectID: objectID, OccurredAt: occurredAt, Kind: kind, Title: title, Body: body, URL: &url, Ticket: ticketOf})
}

func linearIssues(rows []*jsjson.Object) ([]events.IncomingEvent, error) {
	out := make([]events.IncomingEvent, 0, len(rows))
	for _, row := range rows {
		event, err := linearIssue(row)
		if err != nil {
			return nil, err
		}
		out = append(out, event)
	}
	return out, nil
}

func headers(credential events.Credential) map[string]string {
	return map[string]string{"authorization": credential.Token}
}

// deniedTypes are the GraphQL error types (extensions.type) and codes (extensions.code) Linear refuses an
// operation with when the credential is not authenticated or may not perform it.
var deniedTypes = []string{"forbidden", "authentication error", "FORBIDDEN", "AUTHENTICATION_ERROR"}

// refusedCredential reports whether a GraphQL answer's errors include Linear refusing the credential.
func refusedCredential(answer any) bool {
	result, _ := answer.(*jsjson.Object)
	list, _ := values.Member(result, "errors").([]any)
	for _, item := range list {
		entry, _ := item.(*jsjson.Object)
		extensions, _ := values.Member(entry, "extensions").(*jsjson.Object)
		for _, key := range []string{"type", "code"} {
			if text, ok := values.Member(extensions, key).(string); ok && slices.Contains(deniedTypes, text) {
				return true
			}
		}
	}
	return false
}

// linear sends one GraphQL request and answers its data. An error refusing the credential (not authenticated,
// or forbidden the operation) is provider_denied, whether Linear answers it with 200 or 400. Any other GraphQL
// error names a missing or refused object: conflict for a mutation, never a confirmed write, and
// provider_unavailable for a read.
func (t *Tracker) linear(ctx context.Context, connection cstore.EventConnection, credential events.Credential, query string, variables *jsjson.Object, mutating bool) (*jsjson.Object, error) {
	answer, err := t.http.Request(ctx, connection.Origin, "/graphql", headers(credential), providerhttp.Options{
		Method: "POST", Mutating: &mutating, Body: jsjson.Obj("query", query, "variables", variables), Denied: refusedCredential,
	})
	if err != nil {
		return nil, err
	}
	result, err := values.Object(answer)
	if err != nil {
		return nil, err
	}
	if refusedCredential(result) {
		return nil, domain.NewError(domain.ProviderDenied)
	}
	if jsjson.Truthy(values.Member(result, "errors")) {
		if mutating {
			return nil, domain.NewError(domain.Conflict)
		}
		return nil, domain.NewError(domain.ProviderUnavailable)
	}
	return values.Child(result, "data")
}

type page struct {
	rows []*jsjson.Object
	more bool
}

// linearPage is the first page of 100 (`last` from the end) of the team's issues filter matches, in order.
func (t *Tracker) linearPage(ctx context.Context, connection cstore.EventConnection, credential events.Credential, order string, filter *jsjson.Object, last bool) (page, error) {
	query := "query MiloIssues($filter: IssueFilter!, $first: Int, $last: Int) { issues(first: $first, last: $last, orderBy: " + order +
		", filter: $filter) { nodes { " + issueFields + " } pageInfo { hasNextPage hasPreviousPage } } }"
	full := jsjson.Obj("team", jsjson.Obj("key", jsjson.Obj("eq", connection.Scope)))
	for _, key := range filter.Keys() {
		value, _ := filter.Get(key)
		full.Set(key, value)
	}
	variables := jsjson.Obj("filter", full)
	if last {
		variables.Set("last", 100.0)
	} else {
		variables.Set("first", 100.0)
	}
	mutating := false
	answer, err := t.http.Request(ctx, connection.Origin, "/graphql", headers(credential), providerhttp.Options{
		Method: "POST", Mutating: &mutating, Body: jsjson.Obj("query", query, "variables", variables), Denied: refusedCredential,
	})
	if err != nil {
		return page{}, err
	}
	result, err := values.Object(answer)
	if err != nil {
		return page{}, err
	}
	if refusedCredential(result) {
		return page{}, domain.NewError(domain.ProviderDenied)
	}
	if jsjson.Truthy(values.Member(result, "errors")) {
		return page{}, domain.NewError(domain.ProviderUnavailable)
	}
	data, err := values.Child(result, "data")
	if err != nil {
		return page{}, err
	}
	issues, err := values.Child(data, "issues")
	if err != nil {
		return page{}, err
	}
	rows, err := values.Objects(values.Member(issues, "nodes"))
	if err != nil {
		return page{}, err
	}
	info, err := values.Child(issues, "pageInfo")
	if err != nil {
		return page{}, err
	}
	key := "hasNextPage"
	if last {
		slices.Reverse(rows)
		key = "hasPreviousPage"
	}
	return page{rows: rows, more: values.Member(info, key) == true}, nil
}

// oldest is the 100 of the team's issues filter matches that come first in order (`updatedAt` or
// `createdAt`), oldest first, and whether more follow. Linear does not document the direction of either
// order, so it is read only from times that differ: when the first page has more after it and lists its
// newest issue first, the oldest are the last page of the same query, which is asked for instead. A first
// page whose issues all share one time tells neither, so the last page is asked for as well: an earlier time
// there shows the newest were listed first, and the last page is the answer; a later one shows the oldest
// were. When both ends share that time the whole query does, and the first page is the answer either way.
func (t *Tracker) oldest(ctx context.Context, connection cstore.EventConnection, credential events.Credential, order string, filter *jsjson.Object) (page, error) {
	first, err := t.linearPage(ctx, connection, credential, order, filter, false)
	if err != nil || !first.more || len(first.rows) == 0 {
		return first, err
	}
	at := func(row *jsjson.Object) (float64, error) {
		text, err := values.String(values.Member(row, order))
		if err != nil {
			return 0, err
		}
		return js.DateParse(text), nil
	}
	head, err := at(first.rows[0])
	if err != nil {
		return page{}, err
	}
	tail, err := at(first.rows[len(first.rows)-1])
	if err != nil {
		return page{}, err
	}
	if head < tail {
		return first, nil
	}
	last, err := t.linearPage(ctx, connection, credential, order, filter, true)
	if err != nil {
		return page{}, err
	}
	if head > tail {
		return last, nil
	}
	for _, row := range last.rows {
		time, err := at(row)
		if err != nil {
			return page{}, err
		}
		if time != head {
			if time < head {
				return last, nil
			}
			return first, nil
		}
	}
	return first, nil
}

// Poll reads the first page of 100 of the team's issues changed since `since`, least recently updated first
// (`orderBy: updatedAt`; see oldest).
func (t *Tracker) Poll(ctx context.Context, connection cstore.EventConnection, credential events.Credential, since *string) (events.PolledPage, error) {
	from := "1970-01-01T00:00:00.000Z"
	if since != nil {
		from = *since
	}
	read, err := t.oldest(ctx, connection, credential, "updatedAt", jsjson.Obj("updatedAt", jsjson.Obj("gte", from)))
	if err != nil {
		return events.PolledPage{}, err
	}
	issues, err := linearIssues(read.rows)
	if err != nil {
		return events.PolledPage{}, err
	}
	return events.PolledPage{Events: issues, More: read.more}, nil
}

type sweepAfter struct {
	createdAt string
	ids       []string
}

// sweepKey reads a Linear sweep key: the creation time of the last issue read, and the ids of those read
// created then.
func sweepKey(key *string) (*sweepAfter, error) {
	if key == nil {
		return nil, nil
	}
	parts := strings.Split(*key, " ")
	createdAt, ids := parts[0], ""
	if len(parts) > 1 {
		ids = parts[1]
	}
	parsed := js.DateParse(createdAt)
	if createdAt == "" || math.IsNaN(parsed) || math.IsInf(parsed, 0) || ids == "" || jsjson.Length(*key) > 100_000 {
		return nil, domain.NewError(domain.ProviderUnavailable)
	}
	return &sweepAfter{createdAt: createdAt, ids: strings.Split(ids, ",")}, nil
}

func stringList(items []string) []any {
	out := make([]any, len(items))
	for i, item := range items {
		out[i] = item
	}
	return out
}

func iso(ms float64) (string, error) {
	if math.IsNaN(ms) || math.IsInf(ms, 0) || math.Abs(ms) > 8.64e15 {
		return "", events.ErrTime
	}
	return js.ISOString(ms), nil
}

// Sweep reads one page of 100 issues of the window in creation order after the key `after` (the creation
// time of the last issue read and the ids of those read that were created then), so no issue moving away
// shifts the rest: the page asks for issues created at that time or later, but for those ids.
func (t *Tracker) Sweep(ctx context.Context, connection cstore.EventConnection, credential events.Credential, window events.Window, after *string) (events.SweepPage, error) {
	key, err := sweepKey(after)
	if err != nil {
		return events.SweepPage{}, err
	}
	from, err := iso(window.From)
	if err != nil {
		return events.SweepPage{}, err
	}
	to, err := iso(window.To)
	if err != nil {
		return events.SweepPage{}, err
	}
	filter := jsjson.Obj("updatedAt", jsjson.Obj("gte", from, "lt", to))
	if key != nil {
		filter.Set("createdAt", jsjson.Obj("gte", key.createdAt))
		filter.Set("id", jsjson.Obj("nin", stringList(key.ids)))
	}
	read, err := t.oldest(ctx, connection, credential, "createdAt", filter)
	if err != nil {
		return events.SweepPage{}, err
	}
	if !read.more || len(read.rows) == 0 {
		issues, err := linearIssues(read.rows)
		if err != nil {
			return events.SweepPage{}, err
		}
		return events.SweepPage{Events: issues}, nil
	}
	last := read.rows[len(read.rows)-1]
	createdAt, err := values.String(values.Member(last, "createdAt"))
	if err != nil {
		return events.SweepPage{}, err
	}
	ids := []string{}
	for _, row := range read.rows {
		if js.StrictEqual(values.Member(row, "createdAt"), createdAt) {
			id, err := values.String(values.Member(row, "id"))
			if err != nil {
				return events.SweepPage{}, err
			}
			ids = append(ids, id)
		}
	}
	if key != nil && js.DateParse(key.createdAt) == js.DateParse(createdAt) {
		ids = append(slices.Clone(key.ids), ids...)
	}
	issues, err := linearIssues(read.rows)
	if err != nil {
		return events.SweepPage{}, err
	}
	next := createdAt + " " + strings.Join(ids, ",")
	return events.SweepPage{Events: issues, Next: &next}, nil
}

// FetchIssues reads the team's issues of ids, in batches, page by page; a hundredth page with more after it
// is provider_unavailable.
func (t *Tracker) FetchIssues(ctx context.Context, connection cstore.EventConnection, credential events.Credential, ids []string, _ map[string]string) ([]events.IncomingEvent, error) {
	return tracker.InBatches(ids, func(batch []string) ([]events.IncomingEvent, error) {
		found := []events.IncomingEvent{}
		var cursor any
		for range 100 {
			data, err := t.linear(ctx, connection, credential, byIDQuery,
				jsjson.Obj("team", connection.Scope, "ids", stringList(batch), "after", cursor), false)
			if err != nil {
				return nil, err
			}
			issues, err := values.Child(data, "issues")
			if err != nil {
				return nil, err
			}
			rows, err := values.Objects(values.Member(issues, "nodes"))
			if err != nil {
				return nil, err
			}
			read, err := linearIssues(rows)
			if err != nil {
				return nil, err
			}
			found = append(found, read...)
			info, err := values.Child(issues, "pageInfo")
			if err != nil {
				return nil, err
			}
			if values.Member(info, "hasNextPage") != true {
				return found, nil
			}
			if cursor, err = values.String(values.Member(info, "endCursor")); err != nil {
				return nil, err
			}
		}
		return nil, domain.NewError(domain.ProviderUnavailable)
	})
}

// TicketAccess is confirmed when the credential sees the connection's team. Linear has no query that answers
// what an API key or OAuth token may do, so this proves read access to the team only: a write Linear then
// refuses for the credential is provider_denied (see linear).
func (t *Tracker) TicketAccess(ctx context.Context, connection cstore.EventConnection, credential events.Credential) (events.TicketAccess, error) {
	data, err := t.linear(ctx, connection, credential, teamQuery, jsjson.Obj("team", connection.Scope), false)
	if err != nil {
		return events.TicketAccess{}, err
	}
	teams, err := values.Child(data, "teams")
	if err != nil {
		return events.TicketAccess{}, err
	}
	nodes, err := values.Objects(values.Member(teams, "nodes"))
	if err != nil {
		return events.TicketAccess{}, err
	}
	if len(nodes) > 0 {
		return events.TicketAccess{State: "confirmed"}, nil
	}
	reason := "팀에 접근할 수 없습니다."
	return events.TicketAccess{State: "denied", Reason: &reason}, nil
}

func stageState(states cstore.ProfileFactoryTrackerStates, stage cstore.TicketStatusRecordStage) *string {
	switch stage {
	case cstore.TicketReviewed:
		return states.TicketReviewed
	case cstore.TicketStatusRecordStageStarted:
		return states.Started
	case cstore.TicketStatusRecordStageReview:
		return states.Review
	case cstore.TicketStatusRecordStageDone:
		return states.Done
	}
	return nil
}

// TicketWrite keeps the one Milo comment and, for a stage, moves the issue to the state the factory
// definition names for it, or else to its team's completed state for done, a started state named for review
// for review, and the first started state for started. A passed review moves the issue only to a named
// state.
func (t *Tracker) TicketWrite(ctx context.Context, connection cstore.EventConnection, credential events.Credential, input events.TicketWrite, sending events.TicketTransitionSending) (events.TicketWriteOutcome, error) {
	data, err := t.linear(ctx, connection, credential, issueQuery, jsjson.Obj("id", input.ObjectID), false)
	if err != nil {
		return events.TicketWriteOutcome{}, err
	}
	issue, err := values.Child(data, "issue")
	if err != nil {
		return events.TicketWriteOutcome{}, err
	}
	commentID, err := tracker.UpsertMarkedComment(ctx, input.CommentID, tracker.MarkedComment{
		Find: func(ctx context.Context) (string, error) {
			viewerData, err := t.linear(ctx, connection, credential, viewerQuery, jsjson.NewObject(), false)
			if err != nil {
				return "", err
			}
			viewer, err := values.Child(viewerData, "viewer")
			if err != nil {
				return "", err
			}
			me := values.Member(viewer, "id")
			comments, err := values.Child(issue, "comments")
			if err != nil {
				return "", err
			}
			nodes, err := values.Objects(values.Member(comments, "nodes"))
			if err != nil {
				return "", err
			}
			for _, comment := range nodes {
				user, err := values.Child(comment, "user")
				if err != nil {
					return "", err
				}
				if !js.StrictEqual(values.Member(user, "id"), me) {
					continue
				}
				if body, ok := comment.String("body"); ok && strings.Contains(body, input.Marker) {
					return values.String(values.Member(comment, "id"))
				}
			}
			return "", nil
		},
		Update: func(ctx context.Context, id string) (bool, error) {
			// A GraphQL error on the update, as for a deleted comment, is a conflict: the comment counts as gone.
			updated, err := t.linear(ctx, connection, credential, commentEdit, jsjson.Obj("id", id, "body", input.Body), true)
			if err != nil {
				var public *domain.Error
				if errors.As(err, &public) && public.Code == domain.Conflict {
					return false, nil
				}
				return false, err
			}
			result, err := values.Child(updated, "commentUpdate")
			if err != nil {
				return false, err
			}
			return values.Member(result, "success") == true, nil
		},
		Create: func(ctx context.Context) (string, error) {
			created, err := t.linear(ctx, connection, credential, commentMake, jsjson.Obj("issue", input.ObjectID, "body", input.Body), true)
			if err != nil {
				return "", err
			}
			result, err := values.Child(created, "commentCreate")
			if err != nil {
				return "", err
			}
			comment, err := values.Child(result, "comment")
			if err != nil {
				return "", err
			}
			return values.String(values.Member(comment, "id"))
		},
	})
	if err != nil {
		return events.TicketWriteOutcome{}, err
	}
	untransitioned := events.TicketWriteOutcome{CommentID: commentID}
	if input.Stage == nil {
		return untransitioned, nil
	}
	stage := *input.Stage
	if stage == cstore.TicketReviewed && (input.States.TicketReviewed == nil || *input.States.TicketReviewed == "") {
		return untransitioned, nil
	}
	team, err := values.Child(issue, "team")
	if err != nil {
		return events.TicketWriteOutcome{}, err
	}
	statesOf, err := values.Child(team, "states")
	if err != nil {
		return events.TicketWriteOutcome{}, err
	}
	states, err := values.Objects(values.Member(statesOf, "nodes"))
	if err != nil {
		return events.TicketWriteOutcome{}, err
	}
	// Array#sort is stable, and a comparison that is not a number keeps the two in place.
	sort.SliceStable(states, func(i, j int) bool {
		return values.JSNumber(values.Member(states[i], "position"))-values.JSNumber(values.Member(states[j], "position")) < 0
	})
	named := ""
	if name := stageState(input.States, stage); name != nil {
		named = js.ToLowerCase(*name)
	}
	var target *jsjson.Object
	for _, state := range states {
		name := js.String(values.Member(state, "name"))
		kind := values.Member(state, "type")
		var match bool
		switch {
		case named != "":
			match = js.ToLowerCase(name) == named
		case stage == cstore.TicketStatusRecordStageDone:
			match = kind == "completed"
		case stage == cstore.TicketStatusRecordStageReview:
			match = kind == "started" && reviewPattern.MatchString(name)
		default:
			match = kind == "started"
		}
		if match {
			target = state
			break
		}
	}
	if target == nil {
		return untransitioned, nil
	}
	name, named2 := target.String("name")
	if named2 && sending != nil {
		if err := sending(ctx, name); err != nil {
			return events.TicketWriteOutcome{}, err
		}
	}
	stateID, err := values.String(values.Member(target, "id"))
	if err != nil {
		return events.TicketWriteOutcome{}, err
	}
	if _, err := t.linear(ctx, connection, credential, issueState, jsjson.Obj("id", input.ObjectID, "state", stateID), true); err != nil {
		return events.TicketWriteOutcome{}, err
	}
	outcome := events.TicketWriteOutcome{CommentID: commentID, Transitioned: true, State: cstore.Nullable[string]{Present: true, Null: true}}
	if named2 {
		outcome.State = cstore.Nullable[string]{Present: true, Value: name}
	}
	return outcome, nil
}

// TicketReview reads the issue, then, while it still holds the reviewed content, keeps Milo's ticket review
// section at the end of its description and puts the ticket review label on or takes it off, in one update.
// Adding uses the workspace's or the team's label of that name, whatever its case, and creates a team label
// only when there is none; Milo never changes or deletes a label itself. A description or label already as
// wanted is not written again.
func (t *Tracker) TicketReview(ctx context.Context, connection cstore.EventConnection, credential events.Credential, input events.TicketReviewWrite) (events.TicketReviewWriteResult, error) {
	data, err := t.linear(ctx, connection, credential, reviewIssue, jsjson.Obj("id", input.ObjectID), false)
	if err != nil {
		return events.TicketReviewWriteResult{}, err
	}
	issue, err := values.Child(data, "issue")
	if err != nil {
		return events.TicketReviewWriteResult{}, err
	}
	issueID, ok := issue.String("id")
	if !ok {
		return events.TicketReviewWriteResult{}, domain.NewError(domain.NotReady)
	}
	description, _ := issue.String("description")
	title, _ := issue.String("title")
	unchanged, err := input.Unchanged(ctx, title, description)
	if err != nil {
		return events.TicketReviewWriteResult{}, err
	}
	if !unchanged {
		return events.TicketReviewWriteResult{Outcome: "skipped"}, nil
	}
	update := jsjson.NewObject()
	if input.Section != nil {
		if next := ticket.WithSection(description, *input.Section); next != description {
			update.Set("description", next)
		}
	}
	labelsOf, err := values.Child(issue, "labels")
	if err != nil {
		return events.TicketReviewWriteResult{}, err
	}
	nodes, err := values.Objects(values.Member(labelsOf, "nodes"))
	if err != nil {
		return events.TicketReviewWriteResult{}, err
	}
	var carried []*jsjson.Object
	for _, label := range nodes {
		if isReviewLabel(label) {
			carried = append(carried, label)
		}
	}
	label := ""
	if input.Label != nil {
		label = *input.Label
	}
	if label == "add" && len(carried) == 0 {
		team, err := values.Child(issue, "team")
		if err != nil {
			return events.TicketReviewWriteResult{}, err
		}
		teamID, err := values.String(values.Member(team, "id"))
		if err != nil {
			return events.TicketReviewWriteResult{}, err
		}
		id, err := t.reviewLabel(ctx, connection, credential, teamID)
		if err != nil {
			return events.TicketReviewWriteResult{}, err
		}
		update.Set("addedLabelIds", []any{id})
	}
	if label == "remove" && len(carried) > 0 {
		ids := []any{}
		for _, item := range carried {
			id, err := values.String(values.Member(item, "id"))
			if err != nil {
				return events.TicketReviewWriteResult{}, err
			}
			ids = append(ids, id)
		}
		update.Set("removedLabelIds", ids)
	}
	if update.Len() > 0 {
		updated, err := t.linear(ctx, connection, credential, reviewMarks, jsjson.Obj("id", issueID, "input", update), true)
		if err != nil {
			return events.TicketReviewWriteResult{}, err
		}
		result, err := values.Child(updated, "issueUpdate")
		if err != nil {
			return events.TicketReviewWriteResult{}, err
		}
		if values.Member(result, "success") != true {
			return events.TicketReviewWriteResult{}, domain.NewError(domain.Conflict)
		}
	}
	return events.TicketReviewWriteResult{Outcome: "written"}, nil
}

// reviewLabel is the id of the ticket review label an issue of team teamID can carry: a workspace label or
// that team's, not a group; a team label is created when none exists.
func (t *Tracker) reviewLabel(ctx context.Context, connection cstore.EventConnection, credential events.Credential, teamID string) (string, error) {
	data, err := t.linear(ctx, connection, credential, reviewLabels, jsjson.Obj("name", ticket.ReviewLabel), false)
	if err != nil {
		return "", err
	}
	labels, err := values.Child(data, "issueLabels")
	if err != nil {
		return "", err
	}
	nodes, err := values.Objects(values.Member(labels, "nodes"))
	if err != nil {
		return "", err
	}
	for _, label := range nodes {
		team, err := values.Child(label, "team")
		if err != nil {
			return "", err
		}
		owner := values.Member(team, "id")
		_, workspace := owner.(jsjson.Undefined)
		if isReviewLabel(label) && values.Member(label, "isGroup") != true && (workspace || js.StrictEqual(owner, teamID)) {
			return values.String(values.Member(label, "id"))
		}
	}
	created, err := t.linear(ctx, connection, credential, labelCreate, jsjson.Obj("name", ticket.ReviewLabel, "team", teamID), true)
	if err != nil {
		return "", err
	}
	result, err := values.Child(created, "issueLabelCreate")
	if err != nil {
		return "", err
	}
	if values.Member(result, "success") != true {
		return "", domain.NewError(domain.Conflict)
	}
	madeLabel, err := values.Child(result, "issueLabel")
	if err != nil {
		return "", err
	}
	return values.String(values.Member(madeLabel, "id"))
}
