// Package github is the GitHub issues tracker: issues are taken in by poll, read again by
// number and written back by one Milo comment, progress labels and closing. Milo's ticket review section goes
// at the end of the issue's body and its ticket review label on the issue.
package github

import (
	"container/list"
	"context"
	"regexp"
	"slices"
	"strconv"
	"strings"
	"sync"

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

// Capabilities: issues are taken in, read again and written back; progress shows as labels, completion closes
// the issue; the ticket review section and label are kept on the issue.
var Capabilities = events.Capabilities{
	Creatable: true, Intake: true, Poll: true, Tickets: true, Reread: true, WriteBack: true,
	LabelProgress: true, TicketReviewSection: true, TicketReviewLabel: true,
}

const (
	// scanPages is how far recent issues are scanned for ids whose number is not known: GitHub has no read by
	// issue id.
	scanPages = 10
	// numbersMax bounds the issue numbers remembered for issue ids.
	numbersMax = 10_000
	// readBatch is how many issues go to one GraphQL read at most, one alias each.
	readBatch = 50
	// numberMax is GraphQL's 32-bit Int: a larger number names no issue.
	numberMax = 2_147_483_647
	// issueFields is what a re-read takes of an issue: what the REST issue gives a ticket, its database id and
	// its repository.
	issueFields = "fullDatabaseId number title body state url createdAt updatedAt repository { nameWithOwner } labels(first: 100) { nodes { name } }"
)

var (
	scopePattern = regexp.MustCompile(`^[\w.-]+/[\w.-]+$`)
	issuePath    = regexp.MustCompile(`/issues/(\d+)(?:$|[?#/])`)
	hintPattern  = regexp.MustCompile(`^#([1-9]\d{0,15})$`)
	digits       = regexp.MustCompile(`^\d+$`)
)

// issueNumber is the issue number of a ticket's GitHub URL; a ticket without one cannot be written (not_ready).
func issueNumber(url *string) (string, error) {
	if url != nil {
		if m := issuePath.FindStringSubmatch(*url); m != nil {
			return m[1], nil
		}
	}
	return "", domain.NewError(domain.NotReady)
}

func scope(connection cstore.EventConnection) (string, error) {
	if !scopePattern.MatchString(connection.Scope) {
		return "", domain.NewError(domain.InvalidInput)
	}
	return connection.Scope, nil
}

func headers(credential events.Credential) map[string]string {
	return map[string]string{"authorization": "Bearer " + credential.Token, "x-github-api-version": "2022-11-28"}
}

// member is row[key] as JavaScript reads a property of an item a provider listed: an object's member
// (Undefined when absent), Undefined for another primitive, and a failure for null.
func member(row any, key string) (any, error) {
	switch v := row.(type) {
	case *jsjson.Object:
		return values.Member(v, key), nil
	case nil, jsjson.Undefined:
		return nil, values.ErrShape
	}
	return jsjson.Undefined{}, nil
}

// child is the json-values child of an item a provider listed, which may not be an object.
func child(row any, key string) (*jsjson.Object, error) {
	switch v := row.(type) {
	case *jsjson.Object:
		return values.Child(v, key)
	case nil, jsjson.Undefined:
		return nil, values.ErrShape
	}
	return jsjson.NewObject(), nil
}

// same is JavaScript's === between JSON values.
func same(a, b any) bool {
	switch x := a.(type) {
	case nil:
		return b == nil
	case jsjson.Undefined:
		_, ok := b.(jsjson.Undefined)
		return ok
	case bool:
		y, ok := b.(bool)
		return ok && x == y
	case float64:
		y, ok := b.(float64)
		return ok && x == y
	case string:
		y, ok := b.(string)
		return ok && x == y
	case *jsjson.Object:
		y, ok := b.(*jsjson.Object)
		return ok && x == y
	}
	return false
}

func ticketOf(row *jsjson.Object) *events.Ticket {
	var identifier *string
	if number, ok := values.Member(row, "number").(float64); ok {
		text := "#" + jsjson.FormatNumber(number)
		identifier = &text
	}
	return &events.Ticket{
		Identifier: identifier,
		State:      tracker.NameOrNull(values.Member(row, "state")),
		Labels:     tracker.LabelsOf(values.Member(row, "labels")),
		CreatedAt:  tracker.CreatedTime(values.Member(row, "created_at")),
	}
}

// restShape is a GraphQL issue in the shape of a REST issue, with its database id as `id` (null when GitHub
// gives none) and its state in lower case, as a poll spells it.
func restShape(row *jsjson.Object) (*jsjson.Object, error) {
	var id any
	switch v := values.Member(row, "fullDatabaseId").(type) {
	case string, float64:
		id = js.String(v)
	}
	state := values.Member(row, "state")
	if text, ok := state.(string); ok {
		state = js.ToLowerCase(text)
	}
	labels, err := values.Child(row, "labels")
	if err != nil {
		return nil, err
	}
	return jsjson.Obj(
		"id", id,
		"number", values.Member(row, "number"),
		"title", values.Member(row, "title"),
		"body", values.Member(row, "body"),
		"state", state,
		"html_url", values.Member(row, "url"),
		"created_at", values.Member(row, "createdAt"),
		"updated_at", values.Member(row, "updatedAt"),
		"labels", values.Member(labels, "nodes"),
	), nil
}

// Tracker is the GitHub issues tracker of one connector.
type Tracker struct {
	http *providerhttp.Client
	// numbers are the issue numbers seen for issue ids, so a re-read reads a known issue directly; the oldest
	// one seen goes once there are more than numbersMax.
	mu      sync.Mutex
	numbers map[string]*list.Element
	order   *list.List
}

type remembered struct {
	key    string
	number float64
}

// New is the GitHub tracker over the connector's provider HTTP client.
func New(http *providerhttp.Client) events.Adapter {
	return &Tracker{http: http, numbers: map[string]*list.Element{}, order: list.New()}
}

var (
	_ events.Poller         = (*Tracker)(nil)
	_ events.Sweeper        = (*Tracker)(nil)
	_ events.IssueFetcher   = (*Tracker)(nil)
	_ events.TicketAccessor = (*Tracker)(nil)
	_ events.TicketWriter   = (*Tracker)(nil)
	_ events.TicketReviewer = (*Tracker)(nil)
)

// Provider is `github`.
func (t *Tracker) Provider() string { return "github" }

// Capabilities are the tracker's declared capabilities.
func (t *Tracker) Capabilities() events.Capabilities { return Capabilities }

func numberKey(connection cstore.EventConnection, objectID string) string {
	return connection.Origin + "/" + connection.Scope + "#" + objectID
}

func (t *Tracker) remember(connection cstore.EventConnection, objectID string, number float64) {
	t.mu.Lock()
	defer t.mu.Unlock()
	key := numberKey(connection, objectID)
	if element, ok := t.numbers[key]; ok {
		t.order.Remove(element)
	}
	t.numbers[key] = t.order.PushBack(remembered{key: key, number: number})
	if t.order.Len() > numbersMax {
		oldest := t.order.Front()
		t.order.Remove(oldest)
		delete(t.numbers, oldest.Value.(remembered).key)
	}
}

func (t *Tracker) recalled(connection cstore.EventConnection, objectID string) (float64, bool) {
	t.mu.Lock()
	defer t.mu.Unlock()
	if element, ok := t.numbers[numberKey(connection, objectID)]; ok {
		return element.Value.(remembered).number, true
	}
	return 0, false
}

// issue normalizes a REST issue; with a connection, its number is remembered for its id.
func (t *Tracker) issue(row *jsjson.Object, connection *cstore.EventConnection) (events.IncomingEvent, error) {
	objectID, err := values.ProviderIdentifier(values.Member(row, "id"))
	if err != nil {
		return events.IncomingEvent{}, err
	}
	occurredAt, err := tracker.Timestamp(values.Member(row, "updated_at"))
	if err != nil {
		return events.IncomingEvent{}, err
	}
	kind := runtime.Updated
	if same(values.Member(row, "state"), "closed") {
		kind = runtime.EventKindClosed
	} else if same(values.Member(row, "created_at"), values.Member(row, "updated_at")) {
		kind = runtime.EventKindCreated
	}
	title, err := values.String(values.Member(row, "title"))
	if err != nil {
		return events.IncomingEvent{}, err
	}
	body, _ := values.Member(row, "body").(string)
	url, err := values.String(values.Member(row, "html_url"))
	if err != nil {
		return events.IncomingEvent{}, err
	}
	event, err := tracker.Normalized(tracker.Event{
		ObjectID: objectID, OccurredAt: occurredAt, Kind: kind, Title: title, Body: body, URL: &url, Ticket: ticketOf(row),
	})
	if err != nil {
		return events.IncomingEvent{}, err
	}
	if number, ok := values.Member(row, "number").(float64); connection != nil && ok && values.IsSafeInteger(number) && number > 0 {
		t.remember(*connection, event.ObjectID, number)
	}
	return event, nil
}

// Poll reads the first page of 100 issues changed since `since`, least recently updated first; a full page
// has more after it. The pull requests the list also holds are not events, but their change times count
// towards how far the page reached.
func (t *Tracker) Poll(ctx context.Context, connection cstore.EventConnection, credential events.Credential, since *string) (events.PolledPage, error) {
	repository, err := scope(connection)
	if err != nil {
		return events.PolledPage{}, err
	}
	path := "/repos/" + repository + "/issues?state=all&sort=updated&direction=asc"
	if since != nil && *since != "" {
		encoded, err := js.EncodeURIComponent(*since)
		if err != nil {
			return events.PolledPage{}, err
		}
		path += "&since=" + encoded
	}
	rows, err := t.http.PageRange(ctx, connection.Origin, path, headers(credential), 1, 1)
	if err != nil {
		return events.PolledPage{}, err
	}
	page := events.PolledPage{Events: []events.IncomingEvent{}, More: len(rows) >= 100}
	for _, row := range rows {
		pull, err := member(row, "pull_request")
		if err != nil {
			return events.PolledPage{}, err
		}
		if jsjson.Truthy(pull) {
			continue
		}
		object, err := values.Object(row)
		if err != nil {
			object = jsjson.NewObject()
		}
		event, err := t.issue(object, &connection)
		if err != nil {
			return events.PolledPage{}, err
		}
		page.Events = append(page.Events, event)
	}
	if len(rows) > 0 {
		updated, err := member(rows[len(rows)-1], "updated_at")
		if err != nil {
			return events.PolledPage{}, err
		}
		through, err := tracker.Timestamp(updated)
		if err != nil {
			return events.PolledPage{}, err
		}
		page.Through = &through
	}
	return page, nil
}

// PollStepMS: `since` tells changes apart to the second.
func (t *Tracker) PollStepMS() float64 { return 1000 }

// Sweep reads one page of 100 issues of the window by a nonmutating GraphQL query of the repository's issues
// changed since the window began, least recently updated first, after GitHub's own cursor `after` (which
// names the last issue read by its change time and id, so no issue moving away shifts the rest). The page goes
// on while its last issue is inside the window.
func (t *Tracker) Sweep(ctx context.Context, connection cstore.EventConnection, credential events.Credential, window events.Window, after *string) (events.SweepPage, error) {
	if after != nil {
		if n := jsjson.Length(*after); n == 0 || n > 1000 {
			return events.SweepPage{}, domain.NewError(domain.ProviderUnavailable)
		}
	}
	repository, err := scope(connection)
	if err != nil {
		return events.SweepPage{}, err
	}
	owner, name, _ := strings.Cut(repository, "/")
	query := "query MiloSweep($owner: String!, $name: String!, $since: DateTime!, $after: String) { repository(owner: $owner, name: $name) { issues(first: 100, after: $after, orderBy: {field: UPDATED_AT, direction: ASC}, filterBy: {since: $since}) { nodes { " + issueFields + " } pageInfo { hasNextPage endCursor } } } }"
	var afterValue any
	if after != nil {
		afterValue = *after
	}
	notMutating := false
	answer, err := t.http.Request(ctx, connection.Origin, "/graphql", headers(credential), providerhttp.Options{
		Method: "POST", Mutating: &notMutating,
		Body: jsjson.Obj("query", query, "variables", jsjson.Obj("owner", owner, "name", name, "since", js.ISOString(window.From), "after", afterValue)),
	})
	if err != nil {
		return events.SweepPage{}, err
	}
	result, err := values.Object(answer)
	if err != nil {
		return events.SweepPage{}, err
	}
	if result.Has("errors") {
		return events.SweepPage{}, domain.NewError(domain.ProviderUnavailable)
	}
	data, err := values.Child(result, "data")
	if err != nil {
		return events.SweepPage{}, err
	}
	repo, err := values.Child(data, "repository")
	if err != nil {
		return events.SweepPage{}, err
	}
	issues, err := values.Child(repo, "issues")
	if err != nil {
		return events.SweepPage{}, err
	}
	nodes, err := values.Objects(values.Member(issues, "nodes"))
	if err != nil {
		return events.SweepPage{}, err
	}
	rows := make([]*jsjson.Object, 0, len(nodes))
	for _, node := range nodes {
		row, err := restShape(node)
		if err != nil {
			return events.SweepPage{}, err
		}
		rows = append(rows, row)
	}
	info, err := values.Child(issues, "pageInfo")
	if err != nil {
		return events.SweepPage{}, err
	}
	page := events.SweepPage{Events: []events.IncomingEvent{}}
	for _, row := range rows {
		event, err := t.issue(row, &connection)
		if err != nil {
			return events.SweepPage{}, err
		}
		page.Events = append(page.Events, event)
	}
	if same(values.Member(info, "hasNextPage"), true) && len(rows) > 0 {
		updated, err := tracker.Timestamp(values.Member(rows[len(rows)-1], "updated_at"))
		if err != nil {
			return events.SweepPage{}, err
		}
		if updated < window.To {
			next, err := values.String(values.Member(info, "endCursor"))
			if err != nil {
				return events.SweepPage{}, err
			}
			page.Next = &next
		}
	}
	return page, nil
}

type known struct {
	id     string
	number float64
}

// FetchIssues reads the issues whose numbers are known (seen by this tracker, else the persisted `#12` key)
// together, up to fifty per GraphQL query, so one re-read costs the same however many tickets it covers. An
// issue answers an id only when its database id is that id; a deleted, transferred or no longer visible issue
// is omitted. Ids whose number is not known, or names another issue, are looked for among the recently updated
// issues.
func (t *Tracker) FetchIssues(ctx context.Context, connection cstore.EventConnection, credential events.Credential, ids []string, identifiers map[string]string) ([]events.IncomingEvent, error) {
	requestHeaders := headers(credential)
	repository, err := scope(connection)
	if err != nil {
		return nil, err
	}
	base := "/repos/" + repository
	found := newOrdered()
	var numbered []known
	var unknown []string
	for _, id := range ids {
		number, ok := t.recalled(connection, id)
		if !ok {
			if hinted := hintPattern.FindStringSubmatch(identifiers[id]); hinted != nil {
				number, _ = strconv.ParseFloat(hinted[1], 64)
				ok = true
			}
		}
		if ok && number != 0 && values.IsSafeInteger(number) && number <= numberMax {
			numbered = append(numbered, known{id: id, number: number})
		} else {
			unknown = append(unknown, id)
		}
	}
	for index := 0; index < len(numbered); index += readBatch {
		batch := numbered[index:min(len(numbered), index+readBatch)]
		numbers := make([]float64, len(batch))
		for i, item := range batch {
			numbers[i] = item.number
		}
		rows, err := t.issuesByNumber(ctx, connection, credential, numbers)
		if err != nil {
			return nil, err
		}
		for position, item := range batch {
			row := rows[position]
			if row == nil {
				continue
			}
			if same(values.Member(row, "id"), item.id) {
				event, err := t.issue(row, &connection)
				if err != nil {
					return nil, err
				}
				found.set(item.id, event)
			} else {
				unknown = append(unknown, item.id)
			}
		}
	}
	missing := map[string]bool{}
	for _, id := range unknown {
		missing[id] = true
	}
	for page := 1; len(missing) > 0 && page <= scanPages; page++ {
		answer, err := t.http.Request(ctx, connection.Origin, base+"/issues?state=all&sort=updated&direction=desc&per_page=100&page="+strconv.Itoa(page), requestHeaders, providerhttp.Options{})
		if err != nil {
			return nil, err
		}
		rows, ok := answer.([]any)
		if !ok {
			return nil, domain.NewError(domain.ProviderUnavailable)
		}
		for _, row := range rows {
			pull, err := member(row, "pull_request")
			if err != nil {
				return nil, err
			}
			if jsjson.Truthy(pull) {
				continue
			}
			rawID, _ := member(row, "id")
			id, err := values.ProviderIdentifier(rawID)
			if err != nil {
				return nil, err
			}
			if !missing[id] {
				continue
			}
			delete(missing, id)
			object, err := values.Object(row)
			if err != nil {
				object = jsjson.NewObject()
			}
			event, err := t.issue(object, &connection)
			if err != nil {
				return nil, err
			}
			found.set(id, event)
		}
		if len(rows) < 100 {
			break
		}
	}
	return found.list(), nil
}

// issuesByNumber reads the issues numbered `numbers` in the connection's repository by one nonmutating
// GraphQL query, each in the shape of a REST issue. An issue is nil when the repository has no such issue the
// credential can see (deleted, not visible, a pull request's number, or the repository itself gone), which
// GitHub answers with null and a NOT_FOUND error, or when it now belongs to another repository. Any other
// error, or an answer it cannot read, fails the whole read.
func (t *Tracker) issuesByNumber(ctx context.Context, connection cstore.EventConnection, credential events.Credential, numbers []float64) ([]*jsjson.Object, error) {
	repository, err := scope(connection)
	if err != nil {
		return nil, err
	}
	owner, name, _ := strings.Cut(repository, "/")
	declarations := make([]string, len(numbers))
	selections := make([]string, len(numbers))
	variables := jsjson.Obj("owner", owner, "name", name)
	for index, number := range numbers {
		n := strconv.Itoa(index)
		declarations[index] = "$n" + n + ": Int!"
		selections[index] = "i" + n + ": issue(number: $n" + n + ") { " + issueFields + " }"
		variables.Set("n"+n, number)
	}
	query := "query MiloIssuesByNumber($owner: String!, $name: String!, " + strings.Join(declarations, ", ") +
		") { repository(owner: $owner, name: $name) { " + strings.Join(selections, " ") + " } }"
	notMutating := false
	answer, err := t.http.Request(ctx, connection.Origin, "/graphql", headers(credential), providerhttp.Options{
		Method: "POST", Mutating: &notMutating, Body: jsjson.Obj("query", query, "variables", variables),
	})
	if err != nil {
		return nil, err
	}
	result, err := values.Object(answer)
	if err != nil {
		return nil, err
	}
	if errs, ok := result.Get("errors"); ok {
		list, isList := errs.([]any)
		if !isList {
			return nil, domain.NewError(domain.ProviderUnavailable)
		}
		for _, item := range list {
			object, isObject := item.(*jsjson.Object)
			if !isObject || object == nil || !same(values.Member(object, "type"), "NOT_FOUND") {
				return nil, domain.NewError(domain.ProviderUnavailable)
			}
		}
	}
	data := values.Member(result, "data")
	switch data.(type) {
	case *jsjson.Object, []any:
	default:
		return nil, domain.NewError(domain.ProviderUnavailable)
	}
	if data, ok := data.(*jsjson.Object); ok && data == nil {
		return nil, domain.NewError(domain.ProviderUnavailable)
	}
	repositoryValue, _ := member(data, "repository")
	out := make([]*jsjson.Object, len(numbers))
	if repositoryValue == nil {
		return out, nil
	}
	issues, err := values.Object(repositoryValue)
	if err != nil {
		return nil, err
	}
	for index := range numbers {
		issue, ok := issues.Get("i" + strconv.Itoa(index))
		if !ok {
			return nil, domain.NewError(domain.ProviderUnavailable)
		}
		if issue == nil {
			continue
		}
		row, err := values.Object(issue)
		if err != nil {
			return nil, err
		}
		holder, err := values.Child(row, "repository")
		if err != nil {
			return nil, err
		}
		// A transferred issue the query still resolves is in another repository: the connection no longer
		// has it.
		if js.ToLowerCase(js.String(values.Member(holder, "nameWithOwner"))) != js.ToLowerCase(repository) {
			continue
		}
		if out[index], err = restShape(row); err != nil {
			return nil, err
		}
	}
	return out, nil
}

// TicketAccess is confirmed when the credential may admin, maintain, push to or triage the repository.
func (t *Tracker) TicketAccess(ctx context.Context, connection cstore.EventConnection, credential events.Credential) (events.TicketAccess, error) {
	repository, err := scope(connection)
	if err != nil {
		return events.TicketAccess{}, err
	}
	answer, err := t.http.Request(ctx, connection.Origin, "/repos/"+repository, headers(credential), providerhttp.Options{})
	if err != nil {
		return events.TicketAccess{}, err
	}
	object, err := values.Object(answer)
	if err != nil {
		return events.TicketAccess{}, err
	}
	permissions := values.Member(object, "permissions")
	switch permissions.(type) {
	case *jsjson.Object, []any:
	default:
		return events.TicketAccess{State: "unknown", Reason: reason("저장소 권한을 확인할 수 없습니다.")}, nil
	}
	granted, err := values.Object(permissions)
	if err != nil {
		return events.TicketAccess{}, err
	}
	for _, key := range []string{"admin", "maintain", "push", "triage"} {
		if same(values.Member(granted, key), true) {
			return events.TicketAccess{State: "confirmed"}, nil
		}
	}
	return events.TicketAccess{State: "denied", Reason: reason("이슈에 쓸 권한이 없습니다.")}, nil
}

func reason(text string) *string { return &text }

// TicketWrite keeps the one Milo comment on the issue (found again by its marker among the credential's own
// account's comments when its id is lost) and shows the stage: `started` and `review` as one progress label
// (the other is removed), `done` by closing the issue as completed. A passed review shows as the ticket review
// label instead (see TicketReview), never as a progress label.
func (t *Tracker) TicketWrite(ctx context.Context, connection cstore.EventConnection, credential events.Credential, input events.TicketWrite, sending events.TicketTransitionSending) (events.TicketWriteOutcome, error) {
	requestHeaders := headers(credential)
	repository, err := scope(connection)
	if err != nil {
		return events.TicketWriteOutcome{}, err
	}
	base := "/repos/" + repository
	number, err := issueNumber(input.URL)
	if err != nil {
		return events.TicketWriteOutcome{}, err
	}
	commentID, err := tracker.UpsertMarkedComment(ctx, input.CommentID, tracker.MarkedComment{
		Accepts: digits.MatchString,
		Find: func(ctx context.Context) (string, error) {
			answer, err := t.http.Request(ctx, connection.Origin, "/user", requestHeaders, providerhttp.Options{})
			if err != nil {
				return "", err
			}
			viewer, err := values.Object(answer)
			if err != nil {
				return "", err
			}
			me := values.Member(viewer, "id")
			comments, err := t.http.Pages(ctx, connection.Origin, base+"/issues/"+number+"/comments", requestHeaders)
			if err != nil {
				return "", err
			}
			for _, comment := range comments {
				user, err := child(comment, "user")
				if err != nil {
					return "", err
				}
				if !same(values.Member(user, "id"), me) {
					continue
				}
				body, _ := member(comment, "body")
				if text, ok := body.(string); ok && strings.Contains(text, input.Marker) {
					id, _ := member(comment, "id")
					return values.ProviderIdentifier(id)
				}
			}
			return "", nil
		},
		Update: func(ctx context.Context, id string) (bool, error) {
			answer, err := t.http.Request(ctx, connection.Origin, base+"/issues/comments/"+id, requestHeaders, providerhttp.Options{
				Method: "PATCH", Body: jsjson.Obj("body", input.Body), Missing: true,
			})
			return answer != nil, err
		},
		Create: func(ctx context.Context) (string, error) {
			answer, err := t.http.Request(ctx, connection.Origin, base+"/issues/"+number+"/comments", requestHeaders, providerhttp.Options{
				Method: "POST", Body: jsjson.Obj("body", input.Body),
			})
			if err != nil {
				return "", err
			}
			created, err := values.Object(answer)
			if err != nil {
				return "", err
			}
			return values.ProviderIdentifier(values.Member(created, "id"))
		},
	})
	if err != nil {
		return events.TicketWriteOutcome{}, err
	}
	if input.Stage == nil || *input.Stage == cstore.TicketReviewed {
		return events.TicketWriteOutcome{CommentID: commentID}, nil
	}
	labels := map[cstore.TicketStatusRecordStage]string{cstore.TicketStatusRecordStageStarted: "milo: in progress", cstore.TicketStatusRecordStageReview: "milo: in review"}
	if input.States.Started != nil {
		labels[cstore.TicketStatusRecordStageStarted] = *input.States.Started
	}
	if input.States.Review != nil {
		labels[cstore.TicketStatusRecordStageReview] = *input.States.Review
	}
	// Progress is a label; the other Milo label is removed so the ticket shows one stage.
	for _, stage := range []cstore.TicketStatusRecordStage{cstore.TicketStatusRecordStageStarted, cstore.TicketStatusRecordStageReview} {
		if stage == *input.Stage {
			continue
		}
		encoded, err := js.EncodeURIComponent(labels[stage])
		if err != nil {
			return events.TicketWriteOutcome{}, err
		}
		if _, err := t.http.Request(ctx, connection.Origin, base+"/issues/"+number+"/labels/"+encoded, requestHeaders, providerhttp.Options{
			Method: "DELETE", Missing: true,
		}); err != nil {
			return events.TicketWriteOutcome{}, err
		}
	}
	if *input.Stage == cstore.TicketStatusRecordStageDone {
		if _, err := t.http.Request(ctx, connection.Origin, base+"/issues/"+number, requestHeaders, providerhttp.Options{
			Method: "PATCH", Body: jsjson.Obj("state", "closed", "state_reason", "completed"),
			BeforeSend: func(ctx context.Context) error {
				if sending == nil {
					return nil
				}
				return sending(ctx, "closed")
			},
		}); err != nil {
			return events.TicketWriteOutcome{}, err
		}
		return events.TicketWriteOutcome{CommentID: commentID, Transitioned: true, State: cstore.Nullable[string]{Present: true, Value: "closed"}}, nil
	}
	// Progress labels leave the issue's own state as it was.
	if _, err := t.http.Request(ctx, connection.Origin, base+"/issues/"+number+"/labels", requestHeaders, providerhttp.Options{
		Method: "POST", Body: jsjson.Obj("labels", []any{labels[*input.Stage]}),
	}); err != nil {
		return events.TicketWriteOutcome{}, err
	}
	return events.TicketWriteOutcome{CommentID: commentID, Transitioned: true}, nil
}

// TicketReview reads the issue, then, while it still holds the reviewed content, keeps Milo's ticket review
// section at the end of its body and puts the ticket review label on or takes it off. A body or label already
// as wanted is not written again; GitHub creates the label the first time it is added to an issue of the
// repository.
func (t *Tracker) TicketReview(ctx context.Context, connection cstore.EventConnection, credential events.Credential, input events.TicketReviewWrite) (events.TicketReviewWriteResult, error) {
	requestHeaders := headers(credential)
	repository, err := scope(connection)
	if err != nil {
		return events.TicketReviewWriteResult{}, err
	}
	number, err := issueNumber(input.URL)
	if err != nil {
		return events.TicketReviewWriteResult{}, err
	}
	path := "/repos/" + repository + "/issues/" + number
	answer, err := t.http.Request(ctx, connection.Origin, path, requestHeaders, providerhttp.Options{})
	if err != nil {
		return events.TicketReviewWriteResult{}, err
	}
	issue, err := values.Object(answer)
	if err != nil {
		return events.TicketReviewWriteResult{}, err
	}
	body, _ := values.Member(issue, "body").(string)
	title, _ := values.Member(issue, "title").(string)
	unchanged, err := input.Unchanged(ctx, title, body)
	if err != nil {
		return events.TicketReviewWriteResult{}, err
	}
	if !unchanged {
		return events.TicketReviewWriteResult{Outcome: "skipped"}, nil
	}
	if input.Section != nil {
		if next := ticket.WithSection(body, *input.Section); next != body {
			if _, err := t.http.Request(ctx, connection.Origin, path, requestHeaders, providerhttp.Options{
				Method: "PATCH", Body: jsjson.Obj("body", next),
			}); err != nil {
				return events.TicketReviewWriteResult{}, err
			}
		}
	}
	labeled := slices.Contains(tracker.LabelsOf(values.Member(issue, "labels")), ticket.ReviewLabel)
	if input.Label != nil && *input.Label == "add" && !labeled {
		if _, err := t.http.Request(ctx, connection.Origin, path+"/labels", requestHeaders, providerhttp.Options{
			Method: "POST", Body: jsjson.Obj("labels", []any{ticket.ReviewLabel}),
		}); err != nil {
			return events.TicketReviewWriteResult{}, err
		}
	}
	if input.Label != nil && *input.Label == "remove" && labeled {
		encoded, err := js.EncodeURIComponent(ticket.ReviewLabel)
		if err != nil {
			return events.TicketReviewWriteResult{}, err
		}
		if _, err := t.http.Request(ctx, connection.Origin, path+"/labels/"+encoded, requestHeaders, providerhttp.Options{
			Method: "DELETE", Missing: true,
		}); err != nil {
			return events.TicketReviewWriteResult{}, err
		}
	}
	return events.TicketReviewWriteResult{Outcome: "written"}, nil
}

// ordered is a JavaScript Map of events by object id: an id set again keeps its first place.
type ordered struct {
	keys   []string
	events map[string]events.IncomingEvent
}

func newOrdered() *ordered { return &ordered{events: map[string]events.IncomingEvent{}} }

func (o *ordered) set(key string, event events.IncomingEvent) {
	if _, ok := o.events[key]; !ok {
		o.keys = append(o.keys, key)
	}
	o.events[key] = event
}

func (o *ordered) list() []events.IncomingEvent {
	out := make([]events.IncomingEvent, 0, len(o.keys))
	for _, key := range o.keys {
		out = append(out, o.events[key])
	}
	return out
}
