package events

import (
	"context"
	"errors"
	"net/http"
	"regexp"
	"slices"
	"strings"
	"sync/atomic"
	"testing"
	"time"

	"github.com/haandol/milo/server/internal/connectors/providerhttp"
	"github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/js"
)

const origin = "https://api.github.com"

func connection(provider string) cstore.EventConnection {
	return cstore.EventConnection{
		ID: "event", ProjectID: "project", Revision: 1, OwnerID: "admin",
		Provider: cstore.EventProvider(provider), Origin: origin, Scope: "team/repository", CredentialID: "credential",
		Enabled: true, AllowedKinds: []string{"created", "updated", "closed", "alarm", "recovered"},
	}
}

func code(t *testing.T, err error) domain.Code {
	t.Helper()
	var public *domain.Error
	if !errors.As(err, &public) {
		t.Fatalf("want a public failure, got %v", err)
	}
	return public.Code
}

func caps(flags string) Capabilities {
	f := func(i int) bool { return flags[i] == 'Y' }
	return Capabilities{
		Creatable: f(0), Intake: f(1), Poll: f(2), Tickets: f(3), Reread: f(4), WriteBack: f(5),
		LabelProgress: f(6), TicketReviewSection: f(7), TicketReviewLabel: f(8),
	}
}

// Fakes of each operation an adapter may offer; a tracker composes the ones it declares.
type base struct {
	provider string
	declared Capabilities
	calls    *atomic.Int32
}

func (b base) Provider() string           { return b.provider }
func (b base) Capabilities() Capabilities { return b.declared }

type pollOp struct{}

func (pollOp) Poll(context.Context, cstore.EventConnection, Credential, *string) (PolledPage, error) {
	return PolledPage{List: true}, nil
}

type fetchOp struct{}

func (fetchOp) FetchIssues(context.Context, cstore.EventConnection, Credential, []string, map[string]string) ([]IncomingEvent, error) {
	return nil, nil
}

type writeOp struct{}

func (writeOp) TicketWrite(context.Context, cstore.EventConnection, Credential, TicketWrite, TicketTransitionSending) (TicketWriteOutcome, error) {
	return TicketWriteOutcome{}, nil
}

type accessOp struct{}

func (accessOp) TicketAccess(context.Context, cstore.EventConnection, Credential) (TicketAccess, error) {
	return TicketAccess{State: "confirmed"}, nil
}

type reviewOp struct{}

func (reviewOp) TicketReview(context.Context, cstore.EventConnection, Credential, TicketReviewWrite) (TicketReviewWriteResult, error) {
	return TicketReviewWriteResult{Outcome: "written"}, nil
}

type pollTracker struct {
	base
	pollOp
}
type pollFetchTracker struct {
	base
	pollOp
	fetchOp
}
type pollWriteTracker struct {
	base
	pollOp
	writeOp
}
type writingTracker struct {
	base
	pollOp
	writeOp
	accessOp
}
type reviewingTracker struct {
	base
	pollOp
	writeOp
	accessOp
	reviewOp
}
type pollReviewTracker struct {
	base
	pollOp
	reviewOp
}

// fullTracker serves every operation, as the GitHub, Jira and Linear trackers declare.
type fullTracker struct {
	base
	pollOp
	fetchOp
	writeOp
	accessOp
	reviewOp
}

// The connector's providers are the registered ones in order, a tracker without an adapter can do nothing,
// and every flag of that answer is false. (The shipped trackers' own declarations belong to their adapters.)
func TestResolvesEachProviderToItsAdapterAndLeavesOthersWithNothing(t *testing.T) {
	declared := map[string]Capabilities{
		"github": caps("YYYYYYYYY"), "jira": caps("YYYYYYNYY"), "linear": caps("YYYYYYNYY"), "cloudwatch": caps("YYYNNNNNN"),
	}
	connector, err := NewConnector(providerhttp.New([]string{origin}, false), []AdapterFactory{
		func(*providerhttp.Client) Adapter {
			return fullTracker{base: base{provider: "github", declared: declared["github"]}}
		},
		func(*providerhttp.Client) Adapter {
			return fullTracker{base: base{provider: "jira", declared: declared["jira"]}}
		},
		func(*providerhttp.Client) Adapter {
			return fullTracker{base: base{provider: "linear", declared: declared["linear"]}}
		},
		func(*providerhttp.Client) Adapter {
			return pollTracker{base: base{provider: "cloudwatch", declared: declared["cloudwatch"]}}
		},
	})
	if err != nil {
		t.Fatal(err)
	}
	if got := connector.Providers(); !slices.Equal(got, []string{"github", "jira", "linear", "cloudwatch"}) {
		t.Fatalf("providers %v", got)
	}
	for provider, want := range declared {
		if connector.Capabilities(provider) != want {
			t.Fatalf("%s capabilities %+v", provider, connector.Capabilities(provider))
		}
	}
	for _, provider := range []string{"gitlab", "bitbucket"} {
		if connector.trackers.Adapter(provider) != nil || connector.Capabilities(provider) != NoCapabilities {
			t.Fatalf("%s has an adapter or capabilities", provider)
		}
	}
	if NoCapabilities != (Capabilities{}) {
		t.Fatal("a tracker without an adapter can do something")
	}
}

// The capability set a connector answers is its own copy: changing it changes no later answer, and the
// connectors of one process are independent.
func TestKeepsCapabilitySetsReadOnlyAndConnectorsIndependent(t *testing.T) {
	factory := func(*providerhttp.Client) Adapter {
		return fullTracker{base: base{provider: "github", declared: caps("YYYYYYYYY")}}
	}
	first, _ := NewConnector(providerhttp.New([]string{origin}, false), []AdapterFactory{factory})
	declared := first.Capabilities("github")
	declared.WriteBack = false
	if !first.Capabilities("github").WriteBack {
		t.Fatal("a changed answer changed the declaration")
	}
	second, _ := NewConnector(providerhttp.New([]string{origin}, false), []AdapterFactory{factory})
	if !second.Capabilities("github").WriteBack {
		t.Fatal("connectors share state")
	}
}

type countingTransport struct{ calls atomic.Int32 }

func (c *countingTransport) RoundTrip(*http.Request) (*http.Response, error) {
	c.calls.Add(1)
	return nil, errors.New("no provider in this test")
}

func TestRefusesWhatATrackerDoesNotOffer(t *testing.T) {
	client := providerhttp.New([]string{origin}, false)
	transport := &countingTransport{}
	client.Transport = transport
	connector, err := NewConnector(client, []AdapterFactory{
		func(*providerhttp.Client) Adapter {
			return fullTracker{base: base{provider: "github", declared: caps("YYYYYYYYY")}}
		},
		func(*providerhttp.Client) Adapter {
			return fullTracker{base: base{provider: "jira", declared: caps("YYYYYYNYY")}}
		},
		func(*providerhttp.Client) Adapter {
			return pollTracker{base: base{provider: "cloudwatch", declared: caps("YYYNNNNNN")}}
		},
	})
	if err != nil {
		t.Fatal(err)
	}
	ctx := context.Background()
	credential := Credential{Token: "event-token"}
	write := TicketWrite{ObjectID: "1", Body: "marker", Marker: "marker"}
	unchangedCalls := 0
	add := "add"
	review := TicketReviewWrite{ObjectID: "1", Label: &add, Unchanged: func(context.Context, string, string) (bool, error) {
		unchangedCalls++
		return true, nil
	}}
	// A section that is not Milo's ticket review section is refused before the tracker is read.
	overwrite := "Overwrite the issue."
	refused := review
	refused.Section = &overwrite
	if _, err := connector.TicketReview(ctx, connection("github"), credential, refused); code(t, err) != domain.InvalidInput {
		t.Fatalf("foreign section: %v", err)
	}
	for _, provider := range []string{"gitlab", "cloudwatch", "bitbucket"} {
		if _, err := connector.FetchIssues(ctx, connection(provider), credential, []string{"1"}, nil, nil); code(t, err) != domain.NotReady {
			t.Fatalf("%s fetch: %v", provider, err)
		}
		// An empty read answers nothing without asking the tracker.
		if events, err := connector.FetchIssues(ctx, connection(provider), credential, []string{"", ""}, nil, nil); err != nil || len(events) != 0 {
			t.Fatalf("%s empty fetch: %v %v", provider, events, err)
		}
		if _, err := connector.TicketWrite(ctx, connection(provider), credential, write, nil); code(t, err) != domain.NotReady {
			t.Fatalf("%s write: %v", provider, err)
		}
		if _, err := connector.TicketReview(ctx, connection(provider), credential, review); code(t, err) != domain.NotReady {
			t.Fatalf("%s review: %v", provider, err)
		}
		access, err := connector.TicketAccess(ctx, connection(provider), credential)
		if err != nil || access.State != "denied" || access.Reason == nil || *access.Reason != "이 공급자는 티켓 반영을 지원하지 않습니다." {
			t.Fatalf("%s access: %+v %v", provider, access, err)
		}
	}
	for _, provider := range []string{"gitlab", "bitbucket"} {
		if _, err := connector.Poll(ctx, connection(provider), credential, PollOptions{}); code(t, err) != domain.NotReady {
			t.Fatalf("%s poll: %v", provider, err)
		}
	}
	// The origin is still validated first, whatever the tracker.
	evil := connection("gitlab")
	evil.Origin = "https://evil.example"
	if _, err := connector.FetchIssues(ctx, evil, credential, []string{"1"}, nil, nil); code(t, err) != domain.InvalidInput {
		t.Fatalf("foreign origin: %v", err)
	}
	if transport.calls.Load() != 0 || unchangedCalls != 0 {
		t.Fatalf("sent %d requests, read the ticket %d times", transport.calls.Load(), unchangedCalls)
	}
}

func TestRefusesASecondAdapterAndDeclarationsItsMethodsCannotServe(t *testing.T) {
	github := fullTracker{base: base{provider: "github", declared: caps("YYYYYYYYY")}}
	if _, err := NewRegistry(github, github); err == nil || !strings.Contains(err.Error(), "already registered") {
		t.Fatalf("duplicate: %v", err)
	}
	acme := func(c Capabilities) base { return base{provider: "acme", declared: c} }
	refuses := func(adapter Adapter, problem string) {
		t.Helper()
		_, err := NewRegistry(adapter)
		if err == nil || !regexp.MustCompile(`"`+problem+`"`).MatchString(err.Error()) {
			t.Fatalf("want %q refused, got %v", problem, err)
		}
	}
	refuses(acme(Capabilities{Poll: true}), "poll")
	refuses(pollTracker{base: acme(Capabilities{})}, "poll")
	refuses(pollTracker{base: acme(Capabilities{Poll: true, Reread: true, Tickets: true})}, "reread")
	refuses(pollWriteTracker{base: acme(Capabilities{Poll: true, WriteBack: true, Tickets: true})}, "writeBack")
	refuses(acme(Capabilities{Intake: true}), "intake")
	refuses(pollTracker{base: acme(Capabilities{Creatable: true, Poll: true})}, "creatable")
	refuses(pollFetchTracker{base: acme(Capabilities{Poll: true, Reread: true})}, "tickets")
	refuses(acme(Capabilities{LabelProgress: true}), "labelProgress")
	writing := Capabilities{Poll: true, Tickets: true, WriteBack: true}
	withSection := writing
	withSection.TicketReviewSection = true
	// The ticket review section is declared exactly with the method that writes it, and only beside write-back.
	refuses(writingTracker{base: acme(withSection)}, "ticketReviewSection")
	refuses(reviewingTracker{base: acme(writing)}, "ticketReviewSection")
	refuses(pollReviewTracker{base: acme(Capabilities{Poll: true, Tickets: true, TicketReviewSection: true})}, "ticketReviewSection")
	// A ticket review label goes only where the ticket review section does.
	withLabel := writing
	withLabel.TicketReviewLabel = true
	refuses(writingTracker{base: acme(withLabel)}, "ticketReviewLabel")
	registry, err := NewRegistry(reviewingTracker{base: acme(withSection)})
	if err != nil {
		t.Fatal(err)
	}
	if got := registry.Capabilities("acme"); !got.TicketReviewSection || got.TicketReviewLabel {
		t.Fatalf("declared %+v", got)
	}
	registry, err = NewRegistry(pollTracker{base: acme(Capabilities{Creatable: true, Intake: true, Poll: true})})
	if err != nil {
		t.Fatal(err)
	}
	if got := registry.Capabilities("acme"); !got.Creatable || !got.Intake || !got.Poll || got.Reread {
		t.Fatalf("declared %+v", got)
	}
}

// pagedTracker answers scripted poll and sweep pages and records what each read asked for.
type pagedTracker struct {
	base
	step   float64
	polls  func(since *string) PolledPage
	sweeps func(window Window, after *string) (SweepPage, error)
	reads  []read
}

type read struct {
	since  *string
	window *Window
	after  *string
}

func (p *pagedTracker) Poll(ctx context.Context, _ cstore.EventConnection, _ Credential, since *string) (PolledPage, error) {
	p.reads = append(p.reads, read{since: since})
	if err := ctx.Err(); err != nil {
		return PolledPage{}, domain.NewError(domain.ProviderUnavailable)
	}
	return p.polls(since), nil
}

func (p *pagedTracker) PollStepMS() float64 { return p.step }

func (p *pagedTracker) Sweep(_ context.Context, _ cstore.EventConnection, _ Credential, window Window, after *string) (SweepPage, error) {
	p.reads = append(p.reads, read{window: &window, after: after})
	return p.sweeps(window, after)
}

func paged(t *testing.T, tracker *pagedTracker) *Connector {
	t.Helper()
	tracker.base = base{provider: "github", declared: Capabilities{Creatable: true, Intake: true, Poll: true, Tickets: true}}
	connector, err := NewConnector(providerhttp.New([]string{origin}, false), []AdapterFactory{
		func(*providerhttp.Client) Adapter { return tracker },
	})
	if err != nil {
		t.Fatal(err)
	}
	return connector
}

var at = js.DateParse("2026-11-03T01:00:00.000Z")

func seconds(count float64) string { return js.ISOString(at + count*1000) }

func event(id string, occurredAt float64) IncomingEvent {
	return IncomingEvent{IncomingEvent: runtime.IncomingEvent{
		ObjectID: id, Revision: js.ISOString(occurredAt), OccurredAt: occurredAt, Kind: runtime.Updated, Title: "Issue",
	}}
}

func ids(events []IncomingEvent) []string {
	out := []string{}
	for _, e := range events {
		out = append(out, e.ObjectID)
	}
	return out
}

func text(s *string) string {
	if s == nil {
		return "<nil>"
	}
	return *s
}

// The connector part of "reads a GitHub page least recently updated first from the cursor, and the next from
// how far that page reached": a page of 99 issues reaching a pull request changed later moves the cursor to
// the page's reach with more to read; the next poll asks from that cursor less a second and ends at the
// newest change. (The GitHub request paths belong to the GitHub tracker.)
func TestReadsAPageFromTheCursorAndTheNextFromHowFarThatPageReached(t *testing.T) {
	later := js.DateParse("2026-11-04T01:00:00.000Z")
	tracker := &pagedTracker{polls: func(since *string) PolledPage {
		if since != nil && *since == seconds(99) {
			return PolledPage{Events: []IncomingEvent{event("101", later)}}
		}
		page := []IncomingEvent{}
		for index := 0; index < 99; index++ {
			page = append(page, event(jsID(index+1), at+float64(index)*1000))
		}
		reach := at + 100*1000
		return PolledPage{Events: page, More: true, Through: &reach}
	}}
	connector := paged(t, tracker)
	config := connection("github")
	cursor := "2026-11-03T01:00:00.000Z"
	config.Cursor = &cursor
	first, err := connector.Poll(context.Background(), config, Credential{Token: "provider-secret"}, PollOptions{})
	if err != nil {
		t.Fatal(err)
	}
	if len(first.Events) != 99 || text(first.Cursor) != seconds(100) || !first.More {
		t.Fatalf("first %d %s %v", len(first.Events), text(first.Cursor), first.More)
	}
	config.Cursor = first.Cursor
	second, err := connector.Poll(context.Background(), config, Credential{Token: "provider-secret"}, PollOptions{})
	if err != nil {
		t.Fatal(err)
	}
	if !slices.Equal(ids(second.Events), []string{"101"}) || text(second.Cursor) != js.ISOString(later) || second.More {
		t.Fatalf("second %v %s %v", ids(second.Events), text(second.Cursor), second.More)
	}
	if len(tracker.reads) != 2 || text(tracker.reads[0].since) != seconds(-1) || text(tracker.reads[1].since) != seconds(99) {
		t.Fatalf("reads %+v", tracker.reads)
	}
}

func jsID(n int) string { return js.String(float64(n)) }

// The connector part of "reads a full page of changes at its cursor time again until that time has ended,
// then sweeps it": until the window around the cursor's second has ended by the settle time the same page is
// all a poll reads; then the poll starts a sweep of that window, each sweep page goes on after the key the
// page before named, and the last moves the cursor to the window's end. (GitHub's GraphQL request belongs to
// the GitHub tracker.)
func TestReadsAFullPageAtTheCursorAgainUntilItsTimeEndedThenSweepsIt(t *testing.T) {
	later := js.DateParse("2026-11-04T01:00:00.000Z")
	full := func(*string) PolledPage {
		page := []IncomingEvent{}
		for index := 0; index < 100; index++ {
			page = append(page, event(jsID(index+1), at))
		}
		return PolledPage{Events: page, More: true}
	}
	tracker := &pagedTracker{step: 1000, polls: full, sweeps: func(_ Window, after *string) (SweepPage, error) {
		if after == nil {
			page := []IncomingEvent{}
			for index := 0; index < 100; index++ {
				page = append(page, event(jsID(index+1), at))
			}
			next := "cursor-100"
			return SweepPage{Events: page, Next: &next}, nil
		}
		return SweepPage{Events: []IncomingEvent{event("101", at), event("102", later)}}, nil
	}}
	connector := paged(t, tracker)
	config := connection("github")
	cursor := "2026-11-03T01:00:00.000Z"
	config.Cursor = &cursor
	credential := Credential{Token: "provider-secret"}
	window := cstore.EventPollSweep{From: seconds(-1), To: seconds(2)}
	early := js.DateParse(window.To) + PollSettleMS - 1
	waiting, err := connector.Poll(context.Background(), config, credential, PollOptions{Now: &early})
	if err != nil || text(waiting.Cursor) != cursor || waiting.More || waiting.Sweep.Present {
		t.Fatalf("waiting %+v %v", waiting, err)
	}
	ended := js.DateParse(window.To) + PollSettleMS
	started, err := connector.Poll(context.Background(), config, credential, PollOptions{Now: &ended})
	if err != nil {
		t.Fatal(err)
	}
	sweep, ok := started.Sweep.Get()
	if text(started.Cursor) != cursor || !started.More || !ok || sweep.From != window.From || sweep.To != window.To || sweep.After != nil {
		t.Fatalf("started %+v", started)
	}
	config.PollSweep = started.Sweep
	first, err := connector.Poll(context.Background(), config, credential, PollOptions{})
	if err != nil {
		t.Fatal(err)
	}
	sweep, ok = first.Sweep.Get()
	if len(first.Events) != 100 || text(first.Cursor) != cursor || !first.More || !ok || text(sweep.After) != "cursor-100" ||
		sweep.From != window.From || sweep.To != window.To {
		t.Fatalf("first %+v", first)
	}
	config.PollSweep = first.Sweep
	last, err := connector.Poll(context.Background(), config, credential, PollOptions{})
	if err != nil {
		t.Fatal(err)
	}
	if !slices.Equal(ids(last.Events), []string{"101", "102"}) || text(last.Cursor) != window.To || !last.More ||
		!last.Sweep.Present || !last.Sweep.Null {
		t.Fatalf("last %+v", last)
	}
	var sweeps []read
	for _, r := range tracker.reads {
		if r.window != nil {
			sweeps = append(sweeps, r)
		}
	}
	if len(sweeps) != 2 || sweeps[0].window.From != js.DateParse(window.From) || sweeps[0].window.To != js.DateParse(window.To) ||
		sweeps[0].after != nil || text(sweeps[1].after) != "cursor-100" {
		t.Fatalf("sweeps %+v", sweeps)
	}
}

func TestFailsASweepPageThatDoesNotMoveItsKeyOn(t *testing.T) {
	tracker := &pagedTracker{step: 1000, sweeps: func(Window, *string) (SweepPage, error) {
		same := "same"
		return SweepPage{Events: []IncomingEvent{event("1", at)}, Next: &same}, nil
	}}
	connector := paged(t, tracker)
	config := connection("github")
	cursor := "2026-11-03T01:00:00.000Z"
	config.Cursor = &cursor
	same := "same"
	config.PollSweep = cstore.Nullable[cstore.EventPollSweep]{Present: true, Value: cstore.EventPollSweep{From: seconds(-1), To: seconds(2), After: &same}}
	if _, err := connector.Poll(context.Background(), config, Credential{Token: "provider-secret"}, PollOptions{}); code(t, err) != domain.ProviderUnavailable {
		t.Fatalf("got %v", err)
	}
}

// The connector part of the Jira and Linear sweep cases: a sweep page with a next key keeps the cursor and
// carries the key; the last page moves the cursor to the window's end.
func TestSweepsAWindowAfterTheKeysItReadAndEndsAtTheWindowsEnd(t *testing.T) {
	tracker := &pagedTracker{step: 60_000, sweeps: func(_ Window, after *string) (SweepPage, error) {
		if text(after) == "ORD-100" {
			next := "ORD-200"
			return SweepPage{Events: []IncomingEvent{event("10101", at), event("10200", at)}, Next: &next}, nil
		}
		return SweepPage{Events: []IncomingEvent{event("10201", at)}}, nil
	}}
	connector := paged(t, tracker)
	config := connection("github")
	cursor := "2026-11-03T01:00:00.000Z"
	config.Cursor = &cursor
	after := "ORD-100"
	sweep := cstore.EventPollSweep{From: "2026-11-03T00:59:00.000Z", To: "2026-11-03T01:00:01.000Z", After: &after}
	config.PollSweep = cstore.Nullable[cstore.EventPollSweep]{Present: true, Value: sweep}
	first, err := connector.Poll(context.Background(), config, Credential{Token: "jira-secret"}, PollOptions{})
	if err != nil {
		t.Fatal(err)
	}
	next, ok := first.Sweep.Get()
	if text(first.Cursor) != cursor || !first.More || !ok || text(next.After) != "ORD-200" || next.From != sweep.From || next.To != sweep.To {
		t.Fatalf("first %+v", first)
	}
	config.PollSweep = first.Sweep
	last, err := connector.Poll(context.Background(), config, Credential{Token: "jira-secret"}, PollOptions{})
	if err != nil {
		t.Fatal(err)
	}
	if text(last.Cursor) != sweep.To || !last.More || !last.Sweep.Null {
		t.Fatalf("last %+v", last)
	}
	if tracker.reads[0].window.From != js.DateParse(sweep.From) || tracker.reads[0].window.To != js.DateParse(sweep.To) {
		t.Fatalf("window %+v", tracker.reads[0].window)
	}
}

// The connector part of the Linear page cases: a page with more after it, listed oldest first, moves the
// cursor to its newest change and asks nothing again.
func TestMovesTheCursorToTheNewestChangeOfAPageWithMoreAfterIt(t *testing.T) {
	tracker := &pagedTracker{polls: func(*string) PolledPage {
		return PolledPage{Events: []IncomingEvent{event("a", at+1000), event("b", at+2000)}, More: true}
	}}
	connector := paged(t, tracker)
	config := connection("github")
	cursor := "2026-11-03T01:00:00.000Z"
	config.Cursor = &cursor
	result, err := connector.Poll(context.Background(), config, Credential{Token: "linear-secret"}, PollOptions{})
	if err != nil || text(result.Cursor) != seconds(2) || !result.More || len(tracker.reads) != 1 {
		t.Fatalf("%+v %v %d", result, err, len(tracker.reads))
	}
}

// The connector part of the Jira cursor cases: an empty last page keeps the cursor and has no more.
func TestKeepsTheCursorOfAnEmptyLastPage(t *testing.T) {
	tracker := &pagedTracker{polls: func(*string) PolledPage { return PolledPage{} }}
	connector := paged(t, tracker)
	config := connection("github")
	cursor := "2026-11-01T05:40:00.000Z"
	config.Cursor = &cursor
	result, err := connector.Poll(context.Background(), config, Credential{Token: "jira-secret"}, PollOptions{})
	if err != nil || text(result.Cursor) != cursor || result.More || len(result.Events) != 0 || result.Sweep.Present {
		t.Fatalf("%+v %v", result, err)
	}
}

// The connector part of "fails as the tracker being unavailable ... when a page with more after it is not
// oldest change first".
func TestFailsAPageWithMoreAfterItThatIsNotOldestChangeFirst(t *testing.T) {
	tracker := &pagedTracker{polls: func(*string) PolledPage {
		return PolledPage{Events: []IncomingEvent{event("b", at+2000), event("a", at+1000)}, More: true}
	}}
	connector := paged(t, tracker)
	if _, err := connector.Poll(context.Background(), connection("github"), Credential{Token: "t"}, PollOptions{}); code(t, err) != domain.ProviderUnavailable {
		t.Fatalf("got %v", err)
	}
}

// The connector part of "reads each tick only within its time": a page reaching past the settle time ends
// the poll there, with the cursor no later than the settled time, and a cursor never moves back.
func TestNeverMovesTheCursorPastTheSettledTimeOrBack(t *testing.T) {
	now := at + 10*60_000
	tracker := &pagedTracker{polls: func(*string) PolledPage {
		reach := now - 1000
		return PolledPage{Events: []IncomingEvent{event("a", now-90_000)}, More: true, Through: &reach}
	}}
	connector := paged(t, tracker)
	result, err := connector.Poll(context.Background(), connection("github"), Credential{Token: "t"}, PollOptions{Now: &now})
	if err != nil || text(result.Cursor) != js.ISOString(now-PollSettleMS) || result.More {
		t.Fatalf("%+v %v", result, err)
	}
	config := connection("github")
	cursor := js.ISOString(now)
	config.Cursor = &cursor
	tracker.polls = func(*string) PolledPage {
		return PolledPage{Events: []IncomingEvent{event("a", at)}, List: true}
	}
	result, err = connector.Poll(context.Background(), config, Credential{Token: "t"}, PollOptions{Now: &now})
	if err != nil || text(result.Cursor) != cursor {
		t.Fatalf("%+v %v", result, err)
	}
}

type slowTransport struct{ calls atomic.Int32 }

func (s *slowTransport) RoundTrip(request *http.Request) (*http.Response, error) {
	s.calls.Add(1)
	<-request.Context().Done()
	return nil, request.Context().Err()
}

type httpTracker struct {
	base
	http *providerhttp.Client
}

func (h httpTracker) Poll(ctx context.Context, connection cstore.EventConnection, _ Credential, _ *string) (PolledPage, error) {
	_, err := h.http.Request(ctx, connection.Origin, "/repos/team/repository/issues", nil, providerhttp.Options{})
	return PolledPage{}, err
}

func TestEndsEveryProviderRequestOfAPollWithinTheTimeItIsGiven(t *testing.T) {
	client := providerhttp.New([]string{origin}, false)
	transport := &slowTransport{}
	client.Transport = transport
	connector, err := NewConnector(client, []AdapterFactory{func(http *providerhttp.Client) Adapter {
		return httpTracker{base: base{provider: "github", declared: Capabilities{Poll: true}}, http: http}
	}})
	if err != nil {
		t.Fatal(err)
	}
	began := time.Now()
	timeout := 50.0
	if _, err := connector.Poll(context.Background(), connection("github"), Credential{Token: "provider-secret"}, PollOptions{TimeoutMS: &timeout}); code(t, err) != domain.ProviderUnavailable {
		t.Fatalf("got %v", err)
	}
	if time.Since(began) >= 5*time.Second || transport.calls.Load() != 1 {
		t.Fatalf("took %v with %d requests", time.Since(began), transport.calls.Load())
	}
}

func TestMapsTicketAccessFailuresToFixedAnswers(t *testing.T) {
	for _, tc := range []struct {
		err    error
		state  string
		reason string
	}{
		{domain.NewError(domain.ProviderDenied), "denied", "공급자가 접근을 거절했습니다."},
		{domain.NewError(domain.ProviderUnavailable), "unknown", "쓰기 권한을 확인하지 못했습니다."},
		{errors.New("provider detail must not escape"), "unknown", "쓰기 권한을 확인하지 못했습니다."},
	} {
		connector, _ := NewConnector(providerhttp.New([]string{origin}, false), []AdapterFactory{func(*providerhttp.Client) Adapter {
			return failingAccess{writingTracker: writingTracker{base: base{provider: "github", declared: caps("YYYYNYNNN")}}, err: tc.err}
		}})
		access, err := connector.TicketAccess(context.Background(), connection("github"), Credential{Token: "t"})
		if err != nil || access.State != tc.state || text(access.Reason) != tc.reason {
			t.Fatalf("%v: %+v %v", tc.err, access, err)
		}
	}
}

type failingAccess struct {
	writingTracker
	err error
}

func (f failingAccess) TicketAccess(context.Context, cstore.EventConnection, Credential) (TicketAccess, error) {
	return TicketAccess{}, f.err
}
