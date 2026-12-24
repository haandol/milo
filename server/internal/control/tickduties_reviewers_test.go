package control

import (
	"context"
	"errors"
	"slices"
	"strings"
	"sync"
	"sync/atomic"
	"testing"

	controlhandler "github.com/haandol/milo/server/internal/api/features/control/handler"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/jsjson"
)

// The tick-duty cases of tests/dispatch-tick-duties.test.ts on reviewers who stop qualifying, recorded tier floor
// changes, heads no reviewer qualifies for, GitHub pull requests, closed CodeCommit pull requests and a delivering
// administrator who stepped down. Every step a TypeScript case made before its first recorded pass is in the seeded
// store and provider; only the steps after it are re-enacted.

// tdBEqual fails unless a and b are equal JSON values whatever their key order (toEqual).
func tdBEqual(t *testing.T, what string, a, b any) {
	t.Helper()
	if !tdMatches(a, b) || !tdMatches(b, a) {
		t.Fatalf("%s is %s, want %s", what, asJSON(a), asJSON(b))
	}
}

func tdBNoMerge(t *testing.T, tw *tdWorld) {
	t.Helper()
	if merges := tw.source.merges(); merges != 0 {
		t.Fatalf("%d merges, want none", merges)
	}
}

func tdBWithin(t *testing.T, what string, at, since, limit int64) {
	t.Helper()
	if at-since > limit {
		t.Fatalf("%s %d ms after, want at most %d", what, at-since, limit)
	}
}

// tdBUntilJudged runs scheduled passes, each followed by the tier work it queued, until the head is judged again and
// current; the rules seen before each pass (untilJudged).
func tdBUntilJudged(t *testing.T, tw *tdWorld, passes *tdPassesOf) ([]*tdRule, *jsjson.Object) {
	t.Helper()
	var seen []*tdRule
	for range 15 {
		if tw.judged() && tw.isCurrent() {
			break
		}
		seen = append(seen, tw.rule())
		passes.run(1)
		tw.tick()
	}
	rejudged := tw.pullRecord()
	if textAt(rejudged, "tierJudgment", "status") != "judged" || !tw.isCurrent() {
		t.Fatalf("the head is not judged again: %s", asJSON(member(rejudged, "tierJudgment")))
	}
	return seen, rejudged
}

// tdBPool is the instant, from now on, Milo's rule writes first left the rule with members (watchPool).
type tdBPool struct {
	mu sync.Mutex
	at *int64
}

func tdBWatchPool(tw *tdWorld, members []string) *tdBPool {
	pool := &tdBPool{}
	tw.source.wrap("requestReview", func(_ []any, next func() (any, error)) (any, error) {
		answer, err := next()
		if err != nil {
			return answer, err
		}
		pool.mu.Lock()
		defer pool.mu.Unlock()
		if rule := tw.rule(); pool.at == nil && rule != nil && slices.Equal(rule.Members, members) {
			now := tw.clock.Now()
			pool.at = &now
		}
		return answer, err
	})
	return pool
}

func (p *tdBPool) when(t *testing.T) int64 {
	t.Helper()
	p.mu.Lock()
	defer p.mu.Unlock()
	if p.at == nil {
		t.Fatal("no rule write left the expected pool")
	}
	return *p.at
}

// tdBRemovals are the ways a reviewer stops qualifying.
var tdBRemovals = map[string]func(tw *tdWorld, id string){
	"has their reviewer registration removed": func(tw *tdWorld, id string) { tw.reviewer(id, "") },
	"leaves the project":                      func(tw *tdWorld, id string) { tw.member(tw.actor, id, "") },
}

var tdBAll = []string{"user:alice", "user:bob", "user:carol"}

// tdBJudged is the case's world once carol joined as a third reviewer and the head was judged at tier with all
// three in its rule (judged): the seeded state, then the first scheduled pass.
func tdBJudged(t *testing.T, name, tier string) (*tdWorld, *tdPassesOf) {
	t.Helper()
	tw := tdNew(t, name, tdOptions{})
	passes := tw.scheduled()
	passes.run(1)
	tdMatch(t, "judgment", member(tw.pullRecord(), "tierJudgment"), `{"status":"judged","tier":"`+tier+`"}`)
	required := 1
	if tier == "high" {
		required = 2
	}
	tdWantRule(t, tw.rule(), &tdRule{Required: required, Members: tdBAll})
	return tw, passes
}

// tests/dispatch-tick-duties.test.ts > a CodeCommit pull request in apply mode whose rule names a reviewer who stops
// qualifying > names only the reviewers who still qualify by the next scheduled pass, at two approvals until judged
// again, for a head judged %s once a reviewer %s
func TestTickDutiesBNamesOnlyTheReviewersWhoStillQualify(t *testing.T) {
	t.Parallel()
	for _, tier := range []string{"high", "medium"} {
		for _, how := range []string{"has their reviewer registration removed", "leaves the project"} {
			t.Run(tier+" "+how, func(t *testing.T) {
				tw, passes := tdBJudged(t, "names only the reviewers who still qualify by the next scheduled pass, at two approvals until judged again, for a head judged "+tier+" once a reviewer "+how, tier)
				pool := tdBWatchPool(tw, tdPool)
				removedAt := tw.clock.Now()
				tdBRemovals[how](tw, "carol")
				passes.run(1)
				tdWantRule(t, tw.rule(), &tdRule{Required: 2, Members: tdPool})
				tdBWithin(t, "the pool", pool.when(t), removedAt, tdMinute)
				seen, rejudged := tdBUntilJudged(t, tw, passes)
				for _, rule := range seen {
					tdWantRule(t, rule, &tdRule{Required: 2, Members: tdPool})
				}
				tdMatch(t, "judgment", member(rejudged, "tierJudgment"), `{"tier":"`+tier+`"}`)
				required := 1
				if tier == "high" {
					required = 2
				}
				tdWantRule(t, tw.rule(), &tdRule{Required: required, Members: tdPool})
				tdBNoMerge(t, tw)
			})
		}
	}
}

// tests/dispatch-tick-duties.test.ts > a CodeCommit pull request in apply mode whose rule names a reviewer who stops
// qualifying > leaves no reviewer who stopped qualifying in the rule of a head judged high once only one reviewer
// qualifies
func TestTickDutiesBLeavesNoReviewerWhoStoppedQualifying(t *testing.T) {
	t.Parallel()
	tw, passes := tdBJudged(t, "leaves no reviewer who stopped qualifying in the rule of a head judged high once only one reviewer qualifies", "high")
	tdBRemovals["has their reviewer registration removed"](tw, "carol")
	tdBRemovals["leaves the project"](tw, "bob")
	passes.run(1)
	alice := []string{"user:alice"}
	tdWantRule(t, tw.rule(), &tdRule{Required: 2, Members: alice})
	seen, rejudged := tdBUntilJudged(t, tw, passes)
	for _, rule := range seen {
		tdWantRule(t, rule, &tdRule{Required: 2, Members: alice})
	}
	tdMatch(t, "judgment", member(rejudged, "tierJudgment"), `{"tier":"high"}`)
	tdWantRule(t, tw.rule(), &tdRule{Required: 2, Members: alice})
	if want := "자격 리뷰어가 1명으로 필요 승인 2명보다 적습니다."; !strings.Contains(tdReasons(rejudged), want) {
		t.Fatalf("reasons %q, want %q", tdReasons(rejudged), want)
	}
	tdBNoMerge(t, tw)
}

// tests/dispatch-tick-duties.test.ts > a CodeCommit pull request in apply mode whose rule names a reviewer who stops
// qualifying > writes no rule for a head judged high when a member who reviews nothing joins, before or after it is
// judged again
func TestTickDutiesBWritesNoRuleWhenAMemberWhoReviewsNothingJoins(t *testing.T) {
	t.Parallel()
	tw, passes := tdBJudged(t, "writes no rule for a head judged high when a member who reviews nothing joins, before or after it is judged again", "high")
	holds := tw.watchHolds()
	tw.addUser("dave")
	tw.member(tw.actor, "dave", cstore.Viewer)
	seen, rejudged := tdBUntilJudged(t, tw, passes)
	if len(seen) <= 1 {
		t.Fatalf("%d passes before the head was judged again, want more than one", len(seen))
	}
	tdMatch(t, "judgment", member(rejudged, "tierJudgment"), `{"tier":"high"}`)
	if holds.count() != 0 {
		t.Fatalf("%d rule writes, want none", holds.count())
	}
	tdWantRule(t, tw.rule(), &tdRule{Required: 2, Members: tdBAll})
	tdBNoMerge(t, tw)
}

// tdBUnprocessed is the administrator's raise to high or withdrawal: the provider answers the call's own read of
// the pull request and fails the next one, the tier processing's, once. The answered pull request.
func tdBUnprocessed(t *testing.T, tw *tdWorld, change string) *jsjson.Object {
	t.Helper()
	var reads atomic.Int32
	tw.source.wrap("pull", func(_ []any, next func() (any, error)) (any, error) {
		if reads.Add(1) == 2 {
			return nil, errors.New("unavailable")
		}
		return next()
	})
	ctx := context.Background()
	var pull *controlhandler.Pull
	var err error
	if change == "raise" {
		pull, err = tw.services.Automation.Raise(ctx, tw.actor, tw.project, tw.pullID, jsjson.Obj("tier", "high"))
	} else {
		pull, err = tw.services.Automation.Withdraw(ctx, tw.actor, tw.project, tw.pullID)
	}
	tw.source.wrap("pull", nil)
	if reads.Load() != 2 {
		t.Fatalf("%d pull reads, want 2", reads.Load())
	}
	if err != nil {
		t.Fatalf("the %s failed: %v", change, err)
	}
	return pull.Object
}

// tdBUnchanged runs scheduled passes past the project's next tick, writing no rule while the judgment stands as it
// was answered.
func tdBUnchanged(t *testing.T, tw *tdWorld, passes *tdPassesOf, answered *jsjson.Object) {
	t.Helper()
	holds := tw.watchHolds()
	rule := tw.rule()
	passes.run(11)
	if holds.count() != 0 {
		t.Fatalf("%d rule writes, want none", holds.count())
	}
	tdWantRule(t, tw.rule(), rule)
	tdBEqual(t, "judgment", member(tw.pullRecord(), "tierJudgment"), member(answered, "tierJudgment"))
}

// tests/dispatch-tick-duties.test.ts > a CodeCommit pull request in apply mode whose tier floor change was recorded
// while its tier processing could not read the provider > needs the two approvals of its qualified reviewers by the
// next scheduled pass after a raise of a head judged %s to high, writing that rule once
// (The route's 200 answer and its JSON shape belong to the routes; the service's answer is asserted.)
func TestTickDutiesBARaiseRecordedWhileTheProviderWasUnreadable(t *testing.T) {
	t.Parallel()
	for _, row := range []struct {
		tier    string
		earlier *tdRule
	}{{"medium", &tdRule{Required: 1, Members: tdPool}}, {"low", nil}} {
		t.Run(row.tier, func(t *testing.T) {
			tw := tdNew(t, "needs the two approvals of its qualified reviewers by the next scheduled pass after a raise of a head judged "+row.tier+" to high", tdOptions{})
			passes := tw.scheduled()
			passes.run(1)
			tdWantRule(t, tw.rule(), row.earlier)
			raisedAt := tw.clock.Now()
			answered := tdBUnprocessed(t, tw, "raise")
			tdMatch(t, "answer", answered, `{"tierFloor":{"tier":"high","actorId":"admin"},"tierJudgment":{"status":"judged","tier":"high","requiredApprovals":2}}`)
			// Recorded and answered, the raise has not reached the provider's rule yet.
			tdWantRule(t, tw.rule(), row.earlier)
			holds := tw.watchHolds()
			passes.run(1)
			tdWantRule(t, tw.rule(), &tdRule{Required: 2, Members: tdPool})
			tdBWithin(t, "held", holds.at(t, tw.remote), raisedAt, tdMinute)
			if holds.count() != 1 {
				t.Fatalf("%d rule writes, want 1", holds.count())
			}
			tdMatch(t, "pull", tw.pullRecord(), `{"reviewRequest":{"headSha":"`+tw.head+`","tier":"high","identities":["user:alice","user:bob"]},"providerReview":{"identities":["user:alice","user:bob"],"required":2}}`)
			tw.source.wrap("requestReview", nil)
			tdBUnchanged(t, tw, passes, answered)
			tdBNoMerge(t, tw)
		})
	}
}

// tests/dispatch-tick-duties.test.ts > a CodeCommit pull request in apply mode whose tier floor change was recorded
// while its tier processing could not read the provider > leaves a head judged low again without an approval rule by
// the next scheduled pass after a withdrawal of its raise to high, writing that once
// (The route's 200 answer and its JSON shape belong to the routes; the service's answer is asserted.)
func TestTickDutiesBAWithdrawalRecordedWhileTheProviderWasUnreadable(t *testing.T) {
	t.Parallel()
	tw := tdNew(t, "leaves a head judged low again without an approval rule by the next scheduled pass after a withdrawal of its raise to high", tdOptions{})
	tdMatch(t, "floor", member(tw.pullRecord(), "tierFloor"), `{"tier":"high"}`)
	passes := tw.scheduled()
	passes.run(1)
	tdWantRule(t, tw.rule(), &tdRule{Required: 2, Members: tdPool})
	withdrawnAt := tw.clock.Now()
	answered := tdBUnprocessed(t, tw, "withdrawal")
	tdMatch(t, "answer", answered, `{"tierFloor":null,"tierJudgment":{"status":"judged","tier":"low","requiredApprovals":0}}`)
	// Recorded and answered, the withdrawal has not reached the provider's rule yet.
	tdWantRule(t, tw.rule(), &tdRule{Required: 2, Members: tdPool})
	var mu sync.Mutex
	var cleared *int64
	var writes atomic.Int32
	tw.source.wrap("requestReview", func(_ []any, next func() (any, error)) (any, error) {
		writes.Add(1)
		answer, err := next()
		mu.Lock()
		defer mu.Unlock()
		if cleared == nil && tw.rule() == nil {
			now := tw.clock.Now()
			cleared = &now
		}
		return answer, err
	})
	passes.run(1)
	tdWantRule(t, tw.rule(), nil)
	if cleared == nil {
		t.Fatal("no rule write cleared the rule")
	}
	tdBWithin(t, "cleared", *cleared, withdrawnAt, tdMinute)
	if writes.Load() != 1 {
		t.Fatalf("%d rule writes, want 1", writes.Load())
	}
	tdMatch(t, "pull", tw.pullRecord(), `{"reviewRequest":null,"providerReview":null,"ruleFreeHeadSha":"`+tw.head+`"}`)
	tw.source.wrap("requestReview", nil)
	tdBUnchanged(t, tw, passes, answered)
	tdBNoMerge(t, tw)
}

// tdBClassifications counts the control loop's tier processing (a spy on automation.classify).
type tdBClassifications struct {
	controlhandler.Automation
	calls atomic.Int32
}

func (c *tdBClassifications) Classify(ctx context.Context, actor *cstore.User, projectID, id string) (*controlhandler.Pull, error) {
	c.calls.Add(1)
	return c.Automation.Classify(ctx, actor, projectID, id)
}

// tests/dispatch-tick-duties.test.ts > a CodeCommit pull request in apply mode whose judged head no reviewer
// qualifies for > keeps the earlier rule through the scheduled passes before its project’s next tick, reading neither
// its reviews nor the pull request beyond the pass’s own read
func TestTickDutiesBKeepsTheEarlierRuleWhenNoReviewerQualifies(t *testing.T) {
	t.Parallel()
	tw := tdNew(t, "keeps the earlier rule through the scheduled passes before its project’s next tick", tdOptions{})
	passes := tw.scheduled()
	passes.run(1)
	// Both active reviewers push a commit: neither qualifies for the new head.
	alice, aliceEmail, bob, bobEmail := "user:alice", "alice@example.test", "user:bob", "bob@example.test"
	tw.source.pushHuman(tw.remote, &alice, &aliceEmail)
	tw.source.pushHuman(tw.remote, &bob, &bobEmail)
	tw.source.ciRunning(tw.remote)
	head := tw.source.pull(tw.remote).HeadSHA
	for range 20 {
		if textAt(tw.pullRecord(), "remote", "headSha") == head && tw.judged() && tw.isCurrent() {
			break
		}
		passes.run(1)
		tw.tick()
	}
	judged := tw.pullRecord()
	if !tw.isCurrent() {
		t.Fatal("the judgment is not current")
	}
	tdMatch(t, "pull", judged, `{"remote":{"headSha":"`+head+`"},"tierJudgment":{"status":"judged","tier":"medium","requiredApprovals":1},`+
		`"reviewRequest":{"headSha":"`+head+`","tier":"high"},"providerReview":{"identities":["user:alice","user:bob"],"required":2},`+
		`"approvals":{"headSha":"`+head+`","eligible":[]},"mergeState":"reviewer_shortage"}`)
	// The hold's rule the head had before it was judged stays: nobody qualifies for a rule of the judgment.
	kept := tw.rule()
	tdWantRule(t, kept, &tdRule{Required: 2, Members: tdPool})
	spy := &tdBClassifications{}
	tw.rewireLoop(func(loop *controlhandler.LoopServices) {
		spy.Automation = loop.Automation
		loop.Automation = spy
	})
	since := tw.source.mark()
	passes.run(5)
	if spy.calls.Load() != 0 {
		t.Fatalf("%d tier processings, want none", spy.calls.Load())
	}
	if n := tw.source.count(since, "reviewState", nil); n != 0 {
		t.Fatalf("%d review reads, want none", n)
	}
	if n := tw.source.count(since, "pull", tdReadOf(tw.remote)); n != 5 {
		t.Fatalf("%d reads of the pull request, want 5", n)
	}
	if n := tw.source.count(since, "requestReview", nil); n != 0 {
		t.Fatalf("%d rule writes, want none", n)
	}
	tdWantRule(t, tw.rule(), kept)
	tdBEqual(t, "judgment", member(tw.pullRecord(), "tierJudgment"), member(judged, "tierJudgment"))
	tdBNoMerge(t, tw)
}

// tdBMiloLabels are the provider's milo: labels of the pull request.
func tdBMiloLabels(tw *tdWorld) []string {
	var labels []string
	for _, label := range tw.source.pull(tw.remote).Labels {
		if strings.HasPrefix(label, "milo:") {
			labels = append(labels, label)
		}
	}
	return labels
}

func tdBComments(tw *tdWorld) int {
	_, _, _, comments, _, _ := tw.source.counts()
	return comments
}

// tests/dispatch-tick-duties.test.ts > a GitHub pull request in display mode whose judgment a rubric change voided >
// has its tier label withdrawn and its comment say no tier applies by the next scheduled pass
func TestTickDutiesBAGitHubDisplayLabelIsWithdrawn(t *testing.T) {
	t.Parallel()
	tw := tdNew(t, "has its tier label withdrawn and its comment say no tier applies by the next scheduled pass", tdOptions{})
	tdMatch(t, "judgment", member(tw.pullRecord(), "tierJudgment"), `{"tier":"low"}`)
	passes := tw.scheduled()
	passes.run(1)
	if labels := tdBMiloLabels(tw); !slices.Equal(labels, []string{"milo:review-low"}) {
		t.Fatalf("labels %v, want milo:review-low", labels)
	}
	tw.pausePolicy(textAt(tw.activePolicy(), "id"))
	comments := tdBComments(tw)
	passes.run(1)
	if labels := tdBMiloLabels(tw); len(labels) != 0 {
		t.Fatalf("labels %v, want none", labels)
	}
	stored := tw.pullRecord()
	if !tdNull(member(stored, "tierLabel")) {
		t.Fatalf("tier label %s kept", asJSON(member(stored, "tierLabel")))
	}
	tdMatch(t, "tier comment", member(stored, "tierComment"), `{"shows":false}`)
	tw.source.mu.Lock()
	body := tw.source.comments[tw.remote].Body
	tw.source.mu.Unlock()
	if strings.Contains(body, "milo:review-low") {
		t.Fatalf("the comment still shows the tier: %q", body)
	}
	if got := tdBComments(tw); got != comments+1 {
		t.Fatalf("%d comment writes, want %d", got, comments+1)
	}
	// Later passes write nothing more before the project's tick reviews it again.
	passes.run(3)
	if got := tdBComments(tw); got != comments+1 {
		t.Fatalf("%d comment writes, want %d", got, comments+1)
	}
	if labels := tdBMiloLabels(tw); len(labels) != 0 {
		t.Fatalf("labels %v, want none", labels)
	}
}

// tests/dispatch-tick-duties.test.ts > a GitHub pull request in apply mode whose delivering member was made a viewer >
// has its failed required CI run again once for its head by the scheduled passes
func TestTickDutiesBAFailedCIIsRunAgainOnce(t *testing.T) {
	t.Parallel()
	tw := tdNew(t, "has its failed required CI run again once for its head by the scheduled passes", tdOptions{})
	if run := tw.run(textAt(tw.pullRecord(), "runId")); run.ActorID != "dana" {
		t.Fatalf("delivered by %s, want dana", run.ActorID)
	}
	head := tw.source.pull(tw.remote).HeadSHA
	tw.scheduled().run(5)
	tw.source.mu.Lock()
	reruns := slices.Clone(tw.source.reruns)
	tw.source.mu.Unlock()
	if len(reruns) != 1 {
		t.Fatalf("%d re-runs, want 1", len(reruns))
	}
	tdMatch(t, "pull", tw.pullRecord(), `{"ciRerun":{"headSha":"`+head+`"}}`)
}

// tests/dispatch-tick-duties.test.ts > a Milo pull request a person closed on CodeCommit > is read no more by the
// scheduled passes and its project’s ticks once Milo records it closed, writing nothing
func TestTickDutiesBAClosedCodeCommitPullIsReadNoMore(t *testing.T) {
	t.Parallel()
	tw := tdNew(t, "is read no more by the scheduled passes and its project’s ticks once Milo records it closed", tdOptions{})
	passes := tw.scheduled()
	passes.run(1)
	tw.source.edit(tw.remote, func(pull *cstore.RemotePull) { pull.State = "closed" })
	passes.run(1)
	recorded := tw.pullRecord()
	tdMatch(t, "pull", recorded, `{"remote":{"state":"closed"},"mergeState":"not_requested"}`)
	since := tw.source.mark()
	publish, merges, _, comments, requests, _ := tw.source.counts()
	// Past its project's next tick.
	passes.run(11)
	if n := tw.source.count(since, "pull", tdReadOf(tw.remote)); n != 0 {
		t.Fatalf("%d reads of the closed pull request, want none", n)
	}
	publish2, merges2, _, comments2, requests2, _ := tw.source.counts()
	if publish2 != publish || merges2 != merges || comments2 != comments || requests2 != requests {
		t.Fatalf("writes %v, want %v", []int{publish2, merges2, comments2, requests2}, []int{publish, merges, comments, requests})
	}
	tdBEqual(t, "pull", tw.pullRecord(), recorded)
	tdWantRule(t, tw.rule(), &tdRule{Required: 1, Members: tdPool})
}

const tdBNobody = "처리할 권한이 있는 구성원이 없어"

// tdBSteppedDown checks what the case's steppedDown left: the administrator delivered the pull request, then
// stepped down, so the project has no administrator.
func tdBSteppedDown(t *testing.T, tw *tdWorld) {
	t.Helper()
	if run := tw.run(textAt(tw.pullRecord(), "runId")); run.ActorID != tw.actor.ID {
		t.Fatalf("delivered by %s, want the administrator", run.ActorID)
	}
	admin, err := tw.services.Ctx.Administrator(context.Background(), tw.project)
	if err != nil || admin != nil {
		t.Fatalf("administrator %v, %v; want none", admin, err)
	}
}

// tests/dispatch-tick-duties.test.ts > a CodeCommit pull request in apply mode whose delivering administrator stepped
// down > raises the CodeCommit rule to the tier its assignee raised it to
// (The raise by dana and the first tick of the review it queued come before the case's first pass: they are in the
// seeded state, which is checked.)
func TestTickDutiesBRaisesTheRuleToTheAssigneesTier(t *testing.T) {
	t.Parallel()
	tw := tdNew(t, "raises the CodeCommit rule to the tier its assignee raised it to", tdOptions{})
	tdBSteppedDown(t, tw)
	raised := tw.pullRecord()
	tdMatch(t, "floor", member(raised, "tierFloor"), `{"tier":"high","actorId":"dana"}`)
	if strings.Contains(tdReasons(raised), tdBNobody) {
		t.Fatalf("reasons %q", tdReasons(raised))
	}
	tdWantRule(t, tw.rule(), &tdRule{Required: 2, Members: tdPool})
	passes := tw.scheduled()
	for range 15 {
		if tw.judged() {
			break
		}
		tdRequired(t, tw.rule(), 2)
		// The review the raise queued runs, then the next scheduled pass judges the head.
		tw.tick()
		passes.run(1)
	}
	tdMatch(t, "judgment", member(tw.pullRecord(), "tierJudgment"), `{"status":"judged","tier":"high","requiredApprovals":2}`)
	tdWantRule(t, tw.rule(), &tdRule{Required: 2, Members: tdPool})
	tdBNoMerge(t, tw)
}

// tests/dispatch-tick-duties.test.ts > a CodeCommit pull request in apply mode whose delivering administrator stepped
// down > holds a person's new head to two approvals by the next scheduled pass until it is judged again, and records
// the person's merge
func TestTickDutiesBHoldsAPersonsHeadAfterTheAdministratorSteppedDown(t *testing.T) {
	t.Parallel()
	tw := tdNew(t, "holds a person's new head to two approvals by the next scheduled pass until it is judged again, and records the person's merge", tdOptions{})
	tdBSteppedDown(t, tw)
	passes := tw.scheduled()
	passes.run(1)
	pushedAt := tw.clock.Now()
	carol := "user:carol"
	head := tw.source.pushHuman(tw.remote, &carol, nil)
	holds := tw.watchHolds()
	passes.run(1)
	tdWantRule(t, tw.rule(), &tdRule{Required: 2, Members: tdPool})
	tdBWithin(t, "held", holds.at(t, tw.remote), pushedAt, tdMinute)
	recorded := tw.pullRecord()
	if got := textAt(recorded, "remote", "headSha"); got != head {
		t.Fatalf("recorded head %s, want %s", got, head)
	}
	if strings.Contains(tdReasons(recorded), tdBNobody) {
		t.Fatalf("reasons %q", tdReasons(recorded))
	}
	// The head is checked and reviewed under its requester's authority; the hold stays until it is judged.
	for range 15 {
		if tw.judged() {
			break
		}
		tdRequired(t, tw.rule(), 2)
		passes.run(1)
		tw.tick()
	}
	tdMatch(t, "judgment", member(tw.pullRecord(), "tierJudgment"), `{"status":"judged","headSha":"`+head+`"}`)
	tasks := tw.pullTasks(head)
	if len(tasks) == 0 {
		t.Fatal("no task of the new head")
	}
	for _, task := range tasks {
		if actor := textAt(task, "actorId"); actor != "erin" {
			t.Fatalf("a task of the new head under %s, want erin", actor)
		}
	}
	tdBNoMerge(t, tw)
	// A person merges it on the provider: Milo records the merge as theirs.
	tw.source.edit(tw.remote, func(pull *cstore.RemotePull) { pull.State = "merged" })
	passes.run(2)
	tdMatch(t, "pull", tw.pullRecord(), `{"mergeState":"merged","mergeReasons":[],"mergedBy":{"by":"person"}}`)
	tdBNoMerge(t, tw)
}

// tests/dispatch-tick-duties.test.ts > a CodeCommit pull request in apply mode whose delivering administrator stepped
// down > writes nothing under the authority of members who may not work on the request, and shows why
// (erin and dana made viewers and frank's joining come before the case's first pass: they are in the seeded state.)
func TestTickDutiesBWritesNothingWithoutAuthority(t *testing.T) {
	t.Parallel()
	tw := tdNew(t, "writes nothing under the authority of members who may not work on the request, and shows why", tdOptions{})
	tdBSteppedDown(t, tw)
	reconciler, err := tw.services.Automation.Reconciler(context.Background(), tw.pullValue())
	if err != nil || reconciler != nil {
		t.Fatalf("reconciler %v, %v; want none", reconciler, err)
	}
	rule := tw.rule()
	_, merges, _, comments, requests, _ := tw.source.counts()
	// The recorded passes read nothing of the provider, so the seeded provider is the record's: the person's push,
	// which the case made before its first pass, is made on it.
	carol := "user:carol"
	tw.source.pushHuman(tw.remote, &carol, nil)
	tw.scheduled().run(3)
	_, merges2, _, comments2, requests2, _ := tw.source.counts()
	if merges2 != merges || comments2 != comments || requests2 != requests {
		t.Fatalf("writes %v, want %v", []int{requests2, comments2, merges2}, []int{requests, comments, merges})
	}
	tdWantRule(t, tw.rule(), rule)
	stored := tw.pullRecord()
	if got := textAt(stored, "remote", "headSha"); got != tw.head {
		t.Fatalf("recorded head %s, want the delivered %s", got, tw.head)
	}
	if textAt(stored, "mergeState") != "blocked" || !strings.Contains(tdReasons(stored), tdBNobody) {
		t.Fatalf("merge state %s, reasons %q", textAt(stored, "mergeState"), tdReasons(stored))
	}
}
