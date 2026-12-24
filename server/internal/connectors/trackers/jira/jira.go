// Package jira is the Jira tracker: issues are polled, read again and written back by comment and workflow
// transition. Milo's review section goes at the end of the issue's description and its ticket review label on
// the issue.
package jira

import (
	"context"
	"encoding/base64"
	"regexp"
	"strings"
	"sync"
	"time"

	"github.com/haandol/milo/server/internal/connectors/events"
	"github.com/haandol/milo/server/internal/connectors/providerhttp"
	"github.com/haandol/milo/server/internal/connectors/trackers/tracker"
	"github.com/haandol/milo/server/internal/connectors/values"
	"github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/js"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/tz"
)

// Capabilities: polled, re-read and written back by comment and transition, with the review section and
// label; no progress labels.
var Capabilities = events.Capabilities{
	Creatable: true, Intake: true, Poll: true, Tickets: true, Reread: true, WriteBack: true,
	TicketReviewSection: true, TicketReviewLabel: true,
}

const (
	hour = 3_600_000
	// zoneMS is how long the time zone a connection's user reads JQL in is used before /myself is asked again.
	zoneMS   = 10 * 60_000
	zonesMax = 1000
	// stepMS: JQL tells changes apart to the minute.
	stepMS = 60_000
	fields = "summary,description,status,created,updated,labels,priority"
)

var (
	scopePattern = regexp.MustCompile(`(?i)^[A-Z][A-Z0-9_]*$`)
	keyPattern   = regexp.MustCompile(`(?i)^[A-Z][A-Z0-9_]*-\d{1,15}$`)
	digits       = regexp.MustCompile(`^\d+$`)
	review       = regexp.MustCompile(`(?i)review`)
	bold         = regexp.MustCompile(`^\*\*([^\n\r\x{2028}\x{2029}]+)\*\*$`)
	priorities   = map[string]float64{"highest": 1, "high": 2, "medium": 3, "low": 4, "lowest": 5}
)

type zoneEntry struct {
	zone *time.Location
	at   time.Time
}

// Tracker is one Jira adapter over the connector's provider HTTP client.
type Tracker struct {
	http *providerhttp.Client
	mu   sync.Mutex
	// zones are the time zone each connection's user reads JQL in and when /myself answered it, oldest first.
	zones map[string]zoneEntry
	order []string
	// Now is the clock the zone memory ages by; nil uses the system clock.
	Now func() time.Time
}

// New is the tracker's factory.
func New(http *providerhttp.Client) events.Adapter {
	return &Tracker{http: http, zones: map[string]zoneEntry{}}
}

func (*Tracker) Provider() string                  { return "jira" }
func (*Tracker) Capabilities() events.Capabilities { return Capabilities }
func (*Tracker) PollStepMS() float64               { return stepMS }

func headers(credential events.Credential) map[string]string {
	if credential.Username != "" {
		basic := base64.StdEncoding.EncodeToString([]byte(jsjson.WellFormed(credential.Username + ":" + credential.Token)))
		return map[string]string{"authorization": "Basic " + basic}
	}
	return map[string]string{"authorization": "Bearer " + credential.Token}
}

func require(condition bool, code domain.Code) error {
	if condition {
		return nil
	}
	return domain.NewError(code)
}

func (t *Tracker) now() time.Time {
	if t.Now != nil {
		return t.Now()
	}
	return time.Now()
}

// wallClock is the wall-clock time of instant `at` (to the second) in the zone, as the UTC instant with the
// same fields.
func wallClock(at float64, zone *time.Location) float64 {
	local := time.UnixMilli(int64(at)).In(zone)
	return float64(time.Date(local.Year(), local.Month(), local.Day(), local.Hour(), local.Minute(), local.Second(), 0, time.UTC).UnixMilli())
}

func minute(ms float64) string {
	return strings.Replace(js.ISOString(ms)[:16], "T", " ", 1)
}

// jqlTime is the JQL date-time (`YYYY-MM-DD HH:mm`) that names no instant later than `at` for a user of the
// zone: Jira reads a JQL date-time as wall-clock time in its user's zone, to the minute. Before that zone sets
// its clocks back, the wall-clock time recurs and may be read as its later instant, so within three hours of
// that the time three hours earlier is written.
func jqlTime(at float64, zone *time.Location) string {
	offset := func(instant float64) float64 { return wallClock(instant, zone) - instant }
	from := at
	if offset(at+3*hour) < offset(at) {
		from = at - 3*hour
	}
	return minute(wallClock(from, zone))
}

// jqlTimeAfter is the JQL date-time that names no instant earlier than `at` for a user of the zone: the
// wall-clock minute at or after it. Just after that zone set its clocks back, the wall-clock time occurred
// before and may be read as its earlier instant, so within three hours of that the time three hours later is
// written.
func jqlTimeAfter(at float64, zone *time.Location) string {
	offset := func(instant float64) float64 { return wallClock(instant, zone) - instant }
	from := at
	if offset(at-3*hour) > offset(at) {
		from = at + 3*hour
	}
	return minute(wallClock(from+59_999, zone))
}

// zoneOf is the time zone the connection's user reads JQL in, from /myself at most every zoneMS; an answer
// without a known zone is provider_unavailable, as no time could be written for it. Zones come from the
// server's one zone database.
func (t *Tracker) zoneOf(ctx context.Context, connection cstore.EventConnection, credential events.Credential) (*time.Location, error) {
	key := connection.Origin + " " + connection.ID
	t.mu.Lock()
	known, ok := t.zones[key]
	t.mu.Unlock()
	if ok && t.now().Sub(known.at) < zoneMS*time.Millisecond {
		return known.zone, nil
	}
	answer, err := t.http.Request(ctx, connection.Origin, "/rest/api/3/myself", headers(credential), providerhttp.Options{})
	if err != nil {
		return nil, err
	}
	me, err := values.Object(answer)
	if err != nil {
		return nil, err
	}
	name, ok := me.String("timeZone")
	if !ok || name == "" {
		return nil, domain.NewError(domain.ProviderUnavailable)
	}
	zone, err := tz.Load(name)
	if err != nil {
		return nil, domain.NewError(domain.ProviderUnavailable)
	}
	t.mu.Lock()
	defer t.mu.Unlock()
	if _, ok := t.zones[key]; ok {
		for i, k := range t.order {
			if k == key {
				t.order = append(t.order[:i:i], t.order[i+1:]...)
				break
			}
		}
	}
	t.zones[key] = zoneEntry{zone: zone, at: t.now()}
	t.order = append(t.order, key)
	if len(t.order) > zonesMax {
		delete(t.zones, t.order[0])
		t.order = t.order[1:]
	}
	return zone, nil
}

// Poll reads the first page of 100 issues changed since `since`, oldest change first (`ORDER BY updated
// ASC`), the time written in the time zone of the connection's user.
func (t *Tracker) Poll(ctx context.Context, connection cstore.EventConnection, credential events.Credential, since *string) (events.PolledPage, error) {
	if err := require(scopePattern.MatchString(connection.Scope), domain.InvalidInput); err != nil {
		return events.PolledPage{}, err
	}
	jql := `project = "` + connection.Scope + `"`
	if since != nil && *since != "" {
		zone, err := t.zoneOf(ctx, connection, credential)
		if err != nil {
			return events.PolledPage{}, err
		}
		jql += ` AND updated >= "` + jqlTime(js.DateParse(*since), zone) + `"`
	}
	found, more, err := t.search(ctx, connection, credential, jql+" ORDER BY updated ASC")
	if err != nil {
		return events.PolledPage{}, err
	}
	return events.PolledPage{Events: found, More: more}, nil
}

// Sweep reads one page of 100 issues of the window in issue key order after the key `after` (`key >`, which
// JQL compares by number within the project), so no issue moving away shifts the rest. The window's ends are
// written in the user's time zone so that neither names an instant inside the window.
func (t *Tracker) Sweep(ctx context.Context, connection cstore.EventConnection, credential events.Credential, window events.Window, after *string) (events.SweepPage, error) {
	if err := require(scopePattern.MatchString(connection.Scope), domain.InvalidInput); err != nil {
		return events.SweepPage{}, err
	}
	if err := require(after == nil || keyPattern.MatchString(*after), domain.ProviderUnavailable); err != nil {
		return events.SweepPage{}, err
	}
	zone, err := t.zoneOf(ctx, connection, credential)
	if err != nil {
		return events.SweepPage{}, err
	}
	jql := `project = "` + connection.Scope + `" AND updated >= "` + jqlTime(window.From, zone) + `" AND updated < "` + jqlTimeAfter(window.To, zone) + `"`
	if after != nil && *after != "" {
		jql += ` AND key > "` + *after + `"`
	}
	found, more, err := t.search(ctx, connection, credential, jql+" ORDER BY key ASC")
	if err != nil {
		return events.SweepPage{}, err
	}
	var last *string
	if len(found) > 0 && found[len(found)-1].Ticket != nil {
		last = found[len(found)-1].Ticket.Identifier
	}
	if more && last == nil {
		return events.SweepPage{}, domain.NewError(domain.ProviderUnavailable)
	}
	if !more {
		last = nil
	}
	return events.SweepPage{Events: found, Next: last}, nil
}

// search is the first page of 100 issues the JQL finds, and whether more follow it. The page token itself is
// never asked for: the next page is read from the cursor again.
func (t *Tracker) search(ctx context.Context, connection cstore.EventConnection, credential events.Credential, jql string) ([]events.IncomingEvent, bool, error) {
	encoded, err := js.EncodeURIComponent(jql)
	if err != nil {
		return nil, false, err
	}
	answer, err := t.http.Request(ctx, connection.Origin, "/rest/api/3/search/jql?jql="+encoded+"&maxResults=100&fields="+fields, headers(credential), providerhttp.Options{})
	if err != nil {
		return nil, false, err
	}
	result, err := values.Object(answer)
	if err != nil {
		return nil, false, err
	}
	rows, err := values.Objects(values.Member(result, "issues"))
	if err != nil {
		return nil, false, err
	}
	found := make([]events.IncomingEvent, 0, len(rows))
	for _, row := range rows {
		event, err := issue(row, connection)
		if err != nil {
			return nil, false, err
		}
		found = append(found, event)
	}
	_, token := result.String("nextPageToken")
	isLast, _ := values.Member(result, "isLast").(bool)
	return found, token && !isLast, nil
}

func jiraTicket(row, fields *jsjson.Object) (*events.Ticket, error) {
	priorityField, err := values.Child(fields, "priority")
	if err != nil {
		return nil, err
	}
	status, err := values.Child(fields, "status")
	if err != nil {
		return nil, err
	}
	var priority *float64
	if name, ok := priorityField.String("name"); ok {
		if rank, ok := priorities[js.ToLowerCase(jsjson.Trim(name))]; ok {
			priority = &rank
		}
	}
	return &events.Ticket{
		Identifier: tracker.NameOrNull(values.Member(row, "key")),
		State:      tracker.NameOrNull(values.Member(status, "name")),
		Labels:     tracker.LabelsOf(values.Member(fields, "labels")),
		Priority:   priority,
		CreatedAt:  tracker.CreatedTime(values.Member(fields, "created")),
	}, nil
}

func issue(row *jsjson.Object, connection cstore.EventConnection) (events.IncomingEvent, error) {
	fields, err := values.Child(row, "fields")
	if err != nil {
		return events.IncomingEvent{}, err
	}
	id, err := values.String(values.Member(row, "id"))
	if err != nil {
		return events.IncomingEvent{}, err
	}
	occurred, err := tracker.Timestamp(values.Member(fields, "updated"))
	if err != nil {
		return events.IncomingEvent{}, err
	}
	status, err := values.Child(fields, "status")
	if err != nil {
		return events.IncomingEvent{}, err
	}
	category, err := values.Child(status, "statusCategory")
	if err != nil {
		return events.IncomingEvent{}, err
	}
	kind := runtime.Updated
	if js.StrictEqual(values.Member(category, "key"), "done") {
		kind = runtime.EventKindClosed
	} else if js.StrictEqual(values.Member(fields, "created"), values.Member(fields, "updated")) {
		kind = runtime.EventKindCreated
	}
	title, err := values.String(values.Member(fields, "summary"))
	if err != nil {
		return events.IncomingEvent{}, err
	}
	body := tracker.PlainDocument(values.Member(fields, "description"))
	key, err := values.String(values.Member(row, "key"))
	if err != nil {
		return events.IncomingEvent{}, err
	}
	encoded, err := js.EncodeURIComponent(key)
	if err != nil {
		return events.IncomingEvent{}, err
	}
	base, err := values.ParseWebURL(connection.Origin)
	if err != nil {
		return events.IncomingEvent{}, err
	}
	link := values.Origin(base) + "/browse/" + encoded
	snapshot, err := jiraTicket(row, fields)
	if err != nil {
		return events.IncomingEvent{}, err
	}
	return tracker.Normalized(tracker.Event{ObjectID: id, OccurredAt: occurred, Kind: kind, Title: title, Body: body, URL: &link, Ticket: snapshot})
}

// FetchIssues reads the issues by id in batches of 50, every page of each batch, within the project scope.
// An id that is not a Jira issue id is invalid_input before anything is sent.
func (t *Tracker) FetchIssues(ctx context.Context, connection cstore.EventConnection, credential events.Credential, ids []string, _ map[string]string) ([]events.IncomingEvent, error) {
	return tracker.InBatches(ids, func(batch []string) ([]events.IncomingEvent, error) {
		return t.issues(ctx, connection, credential, batch)
	})
}

func (t *Tracker) issues(ctx context.Context, connection cstore.EventConnection, credential events.Credential, ids []string) ([]events.IncomingEvent, error) {
	if err := require(scopePattern.MatchString(connection.Scope), domain.InvalidInput); err != nil {
		return nil, err
	}
	for _, id := range ids {
		if !digits.MatchString(id) {
			return nil, domain.NewError(domain.InvalidInput)
		}
	}
	jql, err := js.EncodeURIComponent(`project = "` + connection.Scope + `" AND id in (` + strings.Join(ids, ",") + `)`)
	if err != nil {
		return nil, err
	}
	found := []events.IncomingEvent{}
	token := ""
	for page := 0; page < 100; page++ {
		path := "/rest/api/3/search/jql?jql=" + jql + "&maxResults=100&fields=" + fields
		if token != "" {
			encoded, err := js.EncodeURIComponent(token)
			if err != nil {
				return nil, err
			}
			path += "&nextPageToken=" + encoded
		}
		answer, err := t.http.Request(ctx, connection.Origin, path, headers(credential), providerhttp.Options{})
		if err != nil {
			return nil, err
		}
		result, err := values.Object(answer)
		if err != nil {
			return nil, err
		}
		rows, err := values.Objects(values.Member(result, "issues"))
		if err != nil {
			return nil, err
		}
		for _, row := range rows {
			event, err := issue(row, connection)
			if err != nil {
				return nil, err
			}
			found = append(found, event)
		}
		token, _ = result.String("nextPageToken")
		if isLast, _ := values.Member(result, "isLast").(bool); token == "" || isLast {
			return found, nil
		}
	}
	return nil, domain.NewError(domain.ProviderUnavailable)
}

func reason(text string) *string { return &text }

// TicketAccess confirms write-back when the credential may add comments in the project.
func (t *Tracker) TicketAccess(ctx context.Context, connection cstore.EventConnection, credential events.Credential) (events.TicketAccess, error) {
	if err := require(scopePattern.MatchString(connection.Scope), domain.InvalidInput); err != nil {
		return events.TicketAccess{}, err
	}
	project, err := js.EncodeURIComponent(connection.Scope)
	if err != nil {
		return events.TicketAccess{}, err
	}
	answer, err := t.http.Request(ctx, connection.Origin, "/rest/api/3/mypermissions?projectKey="+project+"&permissions=ADD_COMMENTS,TRANSITION_ISSUES", headers(credential), providerhttp.Options{})
	if err != nil {
		return events.TicketAccess{}, err
	}
	result, err := values.Object(answer)
	if err != nil {
		return events.TicketAccess{}, err
	}
	permissions, err := values.Child(result, "permissions")
	if err != nil {
		return events.TicketAccess{}, err
	}
	comments, err := values.Child(permissions, "ADD_COMMENTS")
	if err != nil {
		return events.TicketAccess{}, err
	}
	if granted, _ := values.Member(comments, "havePermission").(bool); granted {
		return events.TicketAccess{State: "confirmed"}, nil
	}
	return events.TicketAccess{State: "denied", Reason: reason("이슈에 코멘트를 쓸 권한이 없습니다.")}, nil
}
