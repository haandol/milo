package observabilitydomain

import (
	"strings"
	"testing"
	"time"

	cstore "github.com/haandol/milo/server/internal/contract/store"
)

func at(value string) int64 {
	parsed, err := time.Parse(time.RFC3339, value)
	if err != nil {
		panic(err)
	}
	return parsed.UnixMilli()
}

func TestTheCanaryDayIsTheUTCDate(t *testing.T) {
	for instant, want := range map[string]string{
		"2026-12-08T00:00:00Z":      "2026-12-08",
		"2026-12-08T23:59:59Z":      "2026-12-08",
		"2026-12-09T08:30:00+09:00": "2026-12-08",
	} {
		if got := CanaryDay(at(instant)); got != want {
			t.Errorf("CanaryDay(%s) = %s, want %s", instant, got, want)
		}
	}
}

func TestTheCanaryRequestIsFixedButForItsDay(t *testing.T) {
	title, body := CanaryRequest("2026-12-08")
	again, same := CanaryRequest("2026-12-08")
	if title != again || body != same {
		t.Fatal("the same day's canary request differs")
	}
	if title != CanaryTitlePrefix+"2026-12-08" || !strings.Contains(body, "milo-canary/2026-12-08.txt") {
		t.Fatalf("title %q body %q", title, body)
	}
	next, nextBody := CanaryRequest("2026-12-09")
	if strings.ReplaceAll(next, "12-09", "12-08") != title || strings.ReplaceAll(nextBody, "12-09", "12-08") != body {
		t.Fatal("canary requests differ in more than their day")
	}
}

func TestTheBoundLeavesTheActiveAllowanceAndItsWaitsWithinADay(t *testing.T) {
	if CanaryBoundMS != 6*60*60*1000 || CanaryBoundMS <= 240*60*1000 || CanaryBoundMS >= 24*60*60*1000 {
		t.Fatalf("bound %d ms", CanaryBoundMS)
	}
}

func canaryPull(edit func(pull *cstore.PullsClass)) *cstore.PullsClass {
	head, base := "h1", "b1"
	pull := &cstore.PullsClass{DevelopmentPassed: true, TestedHeadSHA: &head, Remote: cstore.RemotePull{
		State: cstore.Open, HeadSHA: head, BaseSHA: base,
		Checks: []cstore.CiCheck{{Name: "test", HeadSHA: head, BaseSHA: &base, Status: cstore.CiCheckStatusPassed, Trusted: true, Enforced: true}},
	}}
	if edit != nil {
		edit(pull)
	}
	return pull
}

func TestACanaryPassesWithAnOpenPullRequestWhoseChecksPassed(t *testing.T) {
	required := []string{"test"}
	if !CanaryPassed(canaryPull(nil), required) {
		t.Fatal("a pull request whose registered checks and required CI passed does not pass")
	}
	if !CanaryPassed(canaryPull(func(p *cstore.PullsClass) { p.Remote.Checks = nil }), nil) {
		t.Fatal("without required CI the registered checks alone do not pass")
	}
	for name, edit := range map[string]func(*cstore.PullsClass){
		"draft":                   func(p *cstore.PullsClass) { p.Remote.Draft = true },
		"closed":                  func(p *cstore.PullsClass) { p.Remote.State = cstore.RemotePullStateClosed },
		"checks failed":           func(p *cstore.PullsClass) { p.DevelopmentPassed = false },
		"another head tested":     func(p *cstore.PullsClass) { other := "h0"; p.TestedHeadSHA = &other },
		"required CI pending":     func(p *cstore.PullsClass) { p.Remote.Checks[0].Status = cstore.CiCheckStatusPending },
		"required CI failed":      func(p *cstore.PullsClass) { p.Remote.Checks[0].Status = cstore.CiCheckStatusFailed },
		"required CI on old head": func(p *cstore.PullsClass) { p.Remote.Checks[0].HeadSHA = "h0" },
	} {
		if CanaryPassed(canaryPull(edit), required) {
			t.Errorf("a pull request whose %s passes", name)
		}
	}
	// Approvals and a merge are no part of it.
	if !CanaryPassed(canaryPull(func(p *cstore.PullsClass) { p.MergeState = cstore.ReviewWaiting }), required) {
		t.Fatal("a pull request waiting for review does not pass")
	}
}

func canary(day string, outcome cstore.WorkRequestCanaryOutcome, deadline int64) *cstore.WorkRequest {
	return &cstore.WorkRequest{Canary: &cstore.WorkRequestCanary{Day: day, Deadline: float64(deadline), Outcome: outcome}}
}

func TestTheCanaryGauge(t *testing.T) {
	morning := at("2026-12-08T03:00:00Z")
	later := morning + 60*60*1000
	cases := []struct {
		name     string
		requests []*cstore.WorkRequest
		now      int64
		want     float64
	}{
		{"today's canary is still missing within the grace", nil, at("2026-12-08T00:14:00Z"), 0},
		{"today's canary is missing past the grace", nil, at("2026-12-08T00:15:00Z"), 1},
		{"today's canary runs after yesterday's passed",
			[]*cstore.WorkRequest{canary("2026-12-07", cstore.WorkRequestCanaryOutcomePassed, 0), canary("2026-12-08", cstore.WorkRequestCanaryOutcomeRunning, later)}, morning, 0},
		{"today's canary runs after yesterday's failed",
			[]*cstore.WorkRequest{canary("2026-12-07", cstore.WorkRequestCanaryOutcomeFailed, 0), canary("2026-12-08", cstore.WorkRequestCanaryOutcomeRunning, later)}, morning, 1},
		{"today's canary passed after yesterday's failed",
			[]*cstore.WorkRequest{canary("2026-12-07", cstore.WorkRequestCanaryOutcomeFailed, 0), canary("2026-12-08", cstore.WorkRequestCanaryOutcomePassed, later)}, morning, 0},
		{"today's canary reached its deadline unjudged",
			[]*cstore.WorkRequest{canary("2026-12-07", cstore.WorkRequestCanaryOutcomePassed, 0), canary("2026-12-08", cstore.WorkRequestCanaryOutcomeRunning, morning)}, morning, 1},
		{"requests that are not canaries are left out",
			[]*cstore.WorkRequest{{}, canary("2026-12-08", cstore.WorkRequestCanaryOutcomeRunning, later)}, morning, 0},
	}
	for _, c := range cases {
		if got := CanaryFailing(c.requests, c.now); got != c.want {
			t.Errorf("%s: %v, want %v", c.name, got, c.want)
		}
	}
}
