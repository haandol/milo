package control

import (
	"context"
	"encoding/json"
	"fmt"
	"strings"
	"testing"

	profilehandler "github.com/haandol/milo/server/internal/api/features/profile/handler"
	"github.com/haandol/milo/server/internal/api/platform"
	sourceport "github.com/haandol/milo/server/internal/connectors/source"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/jsjson"
)

// The rubric changes and other input changes that void the judgment of a CodeCommit pull request's head in apply
// mode (tests/dispatch-tick-duties.test.ts, the mediumCodecommit cases from `sibling` on).

const (
	tdAInterval   = 600_000
	tdAVoidedLow  = "a CodeCommit pull request in apply mode judged low whose judgment a rubric change voided"
	tdAVoidsWrite = "a CodeCommit pull request in apply mode whose judgment a rubric change voids while Milo writes its rule"
	tdAUnchanged  = "a CodeCommit pull request in apply mode whose judgment of an unchanged head another input change voids"
)

// tdAExample is the stored example of the remote pull request and purpose.
func tdAExample(tw *tdWorld, remoteID, purpose string) *jsjson.Object {
	tw.t.Helper()
	for _, example := range tw.list("examples") {
		if textAt(example, "remote", "remoteId") == remoteID && textAt(example, "purpose") == purpose {
			return example
		}
	}
	tw.t.Fatalf("no %s example of %s", purpose, remoteID)
	return nil
}

// tdAValidation are the case's validation examples: low (13), medium (11), high (12).
func tdAValidation(tw *tdWorld) (low, medium, high string) {
	return textAt(tdAExample(tw, "13", "validation"), "id"), textAt(tdAExample(tw, "11", "validation"), "id"),
		textAt(tdAExample(tw, "12", "validation"), "id")
}

func tdARevision(record *jsjson.Object) float64 {
	revision, _ := record.Number("revision")
	return revision
}

// tdASibling validates a revision with the active one's rubric, as a sibling of it, on cases (sibling).
func tdASibling(tw *tdWorld, active string, cases []string) *jsjson.Object {
	tw.t.Helper()
	ctx := context.Background()
	policy := tw.record("policies", active)
	rubric, _ := policy.Get("rubric")
	training, _ := policy.Get("trainingIds")
	drafted, err := tw.services.Automation.Draft(ctx, tw.actor, tw.project, jsjson.Obj("name", "Same rules",
		"trainingIds", training, "parentId", active, "rubric", rubric))
	if err != nil {
		tw.t.Fatalf("draft: %v", err)
	}
	validated, err := tw.services.Automation.Validate(ctx, tw.actor, tw.project, drafted.Value.ID,
		tdARevision(drafted.Object), cases, nil)
	if err != nil {
		tw.t.Fatalf("validate: %v", err)
	}
	return validated.Object
}

// tdARemote is the fixtures' remote(id, overrides) with the files given.
func tdARemote(t *testing.T, id string, files any) *cstore.RemotePull {
	t.Helper()
	head := tdSHA("head-" + id)
	value := jsjson.Obj("remoteId", id, "url", "https://example.test/repository/pull/"+id, "branch", "example-"+id,
		"baseBranch", "main", "headSha", head, "baseSha", tdBase, "state", "open", "draft", false, "title", "Fix spelling",
		"files", files, "complete", true, "labels", []any{},
		"checks", []any{jsjson.Obj("name", "test", "headSha", head, "baseSha", tdBase, "status", "passed", "trusted", true, "enforced", true)},
		"approvalsSatisfied", true, "protectionSatisfied", true, "conflict", false, "mergeQueued", false)
	var pull cstore.RemotePull
	if err := json.Unmarshal(jsjson.MustStringify(value), &pull); err != nil {
		t.Fatal(err)
	}
	return &pull
}

// tdAVoiding are the rubric changes that void every judgment of the project's open pull requests; each answers
// the tier the head is judged again at.
var tdAVoiding = map[string]func(tw *tdWorld, active string) string{
	"a validation case of its diff confirmed medium pauses the active revision": func(tw *tdWorld, active string) string {
		tw.t.Helper()
		tw.source.setPull(tdARemote(tw.t, "14", member(tw.pullRecord(), "remote", "files")))
		twin, err := tw.services.Automation.Mark(context.Background(), tw.actor, tw.project, jsjson.Obj("remoteId", "14",
			"tier", "medium", "purpose", "validation", "explanation", "A person reviews this wording change once"))
		if err != nil {
			tw.t.Fatalf("mark: %v", err)
		}
		low, _, high := tdAValidation(tw)
		barred := tdASibling(tw, active, []string{low, twin.Value.ID, high})
		if member(barred, "underTier") != true {
			tw.t.Fatalf("the sibling is %s, want an under-tier", asJSON(barred))
		}
		if status := textAt(tw.record("policies", active), "status"); status != "paused" {
			tw.t.Fatalf("the active revision is %s, want paused", status)
		}
		return "high"
	},
	"an administrator pauses the active revision": func(tw *tdWorld, active string) string {
		tw.pausePolicy(active)
		return "high"
	},
	"an administrator archives the active revision": func(tw *tdWorld, active string) string {
		tw.t.Helper()
		if _, err := tw.services.Automation.Archive(context.Background(), tw.actor, tw.project, active,
			tdARevision(tw.record("policies", active))); err != nil {
			tw.t.Fatalf("archive: %v", err)
		}
		return "high"
	},
	"an administrator activates a new revision": func(tw *tdWorld, active string) string {
		tw.t.Helper()
		low, medium, high := tdAValidation(tw)
		validated := tdASibling(tw, active, []string{low, medium, high})
		if _, err := tw.services.Automation.Activate(context.Background(), tw.actor, tw.project, textAt(validated, "id"),
			tdARevision(validated)); err != nil {
			tw.t.Fatalf("activate: %v", err)
		}
		return "low"
	},
}

var tdAVoidingOrder = []string{
	"a validation case of its diff confirmed medium pauses the active revision",
	"an administrator pauses the active revision",
	"an administrator archives the active revision",
	"an administrator activates a new revision",
}

// tdAAssertCIRunning fails unless the provider's required CI of the case's pull request is running, as the case's
// ciRunning left it before the seeded pass.
func tdAAssertCIRunning(tw *tdWorld) {
	tw.t.Helper()
	for _, check := range tw.source.pull(tw.remote).Checks {
		if check.Status != "pending" {
			tw.t.Fatalf("check %s is %s, want pending", check.Name, check.Status)
		}
	}
}

// tdAUntilJudged runs scheduled passes, each followed by the work it queued, until the head is judged again, holding
// it to two approvals meanwhile (at most 15).
func tdAUntilJudged(tw *tdWorld, passes *tdPassesOf, hold bool) {
	tw.t.Helper()
	for n := 0; n < 15; n++ {
		if tw.judged() {
			break
		}
		if hold {
			tdRequired(tw.t, tw.rule(), 2)
		}
		passes.run(1)
		tw.tick()
	}
}

func tdANoMerge(tw *tdWorld) {
	tw.t.Helper()
	if merges := tw.source.merges(); merges != 0 {
		tw.t.Fatalf("%d merges, want none", merges)
	}
}

func tdAHeldWithin(tw *tdWorld, holds *tdHolds, since, within int64) {
	tw.t.Helper()
	if held := holds.at(tw.t, tw.remote); held-since > within {
		tw.t.Fatalf("held %d ms after the change, want at most %d", held-since, within)
	}
}

// tests/dispatch-tick-duties.test.ts > a CodeCommit pull request in apply mode judged low whose judgment a rubric
// change voided > is held to two approvals by the next scheduled pass and keeps them until judged again when %s
func TestTickDutiesAVoidedLowIsHeldUntilJudgedAgain(t *testing.T) {
	t.Parallel()
	for _, change := range tdAVoidingOrder {
		t.Run(change, func(t *testing.T) {
			tw := tdNew(t, tdAVoidedLow+" > is held to two approvals by the next scheduled pass and keeps them until judged again when "+change, tdOptions{})
			judged := tw.pullRecord()
			tdMatch(t, "the judgment", member(judged, "tierJudgment"), `{"status":"judged","tier":"low","requiredApprovals":0}`)
			if textAt(judged, "ruleFreeHeadSha") != textAt(judged, "remote", "headSha") {
				t.Fatalf("ruleFreeHeadSha %q, want the head", textAt(judged, "ruleFreeHeadSha"))
			}
			// Its required CI is still running, so Milo's own merge waits whatever the tier.
			tdAAssertCIRunning(tw)
			passes := tw.scheduled()
			passes.run(1)
			tdWantRule(t, tw.rule(), nil)
			tier := tdAVoiding[change](tw, textAt(tw.activePolicy(), "id"))
			if !tdNull(member(tw.pullRecord(), "tierJudgment")) {
				t.Fatal("the judgment stands")
			}
			changedAt := tw.clock.Now()
			holds := tw.watchHolds()
			passes.run(1)
			tdWantRule(t, tw.rule(), &tdRule{Required: 2, Members: tdPool})
			tdAHeldWithin(tw, holds, changedAt, tdMinute)
			// The hold stays until the head is judged again, which its project's tick does.
			tdAUntilJudged(tw, passes, true)
			rejudged := tw.pullRecord()
			tdMatch(t, "the judgment", member(rejudged, "tierJudgment"), fmt.Sprintf(`{"status":"judged","tier":%q}`, tier))
			if textAt(rejudged, "tierJudgment", "headSha") != textAt(judged, "remote", "headSha") {
				t.Fatal("another head was judged")
			}
			// The rule then follows the new judgment's tier.
			if tier == "high" {
				tdWantRule(t, tw.rule(), &tdRule{Required: 2, Members: tdPool})
			} else {
				tdWantRule(t, tw.rule(), nil)
			}
			tdANoMerge(tw)
		})
	}
}

// tests/dispatch-tick-duties.test.ts > a CodeCommit pull request in apply mode judged low whose judgment a rubric
// change voided > holds a head whose judged rule needed one approval to two by the next scheduled pass once the
// active revision is paused
func TestTickDutiesAOneApprovalRuleIsHeldOnceTheRevisionIsPaused(t *testing.T) {
	t.Parallel()
	tw := tdNew(t, tdAVoidedLow+" > holds a head whose judged rule needed one approval to two by the next scheduled pass once the active revision is paused", tdOptions{})
	passes := tw.scheduled()
	passes.run(1)
	tdRequired(t, tw.rule(), 1)
	tw.pausePolicy(textAt(tw.activePolicy(), "id"))
	pausedAt := tw.clock.Now()
	holds := tw.watchHolds()
	passes.run(1)
	tdWantRule(t, tw.rule(), &tdRule{Required: 2, Members: tdPool})
	tdAHeldWithin(tw, holds, pausedAt, tdMinute)
	tdANoMerge(tw)
}

// tdAAssertCancelled fails unless the case's request was cancelled before the seeded pass.
func tdAAssertCancelled(tw *tdWorld) {
	tw.t.Helper()
	requests := tw.list("requests")
	if len(requests) != 1 || textAt(requests[0], "state") != "cancelled" {
		tw.t.Fatalf("requests %s, want the one cancelled", asJSON(requests))
	}
}

// tests/dispatch-tick-duties.test.ts > a CodeCommit pull request in apply mode judged low whose judgment a rubric
// change voided > keeps the judged rule of a stopped pull request’s same head when a rubric change voids its judgment
func TestTickDutiesAStoppedPullKeepsItsRuleWhenARubricChangeVoidsIt(t *testing.T) {
	t.Parallel()
	tw := tdNew(t, tdAVoidedLow+" > keeps the judged rule of a stopped pull request’s same head when a rubric change voids its judgment", tdOptions{})
	tdAAssertCancelled(tw)
	passes := tw.scheduled()
	passes.run(1)
	tdMatch(t, "the judgment", member(tw.pullRecord(), "tierJudgment"), `{"status":"stopped"}`)
	tw.pausePolicy(textAt(tw.activePolicy(), "id"))
	holds := tw.watchHolds()
	passes.run(2)
	// A stopped review writes no new rule for the head it stopped on.
	if holds.count() != 0 {
		t.Fatalf("%d rule writes, want none", holds.count())
	}
	tdWantRule(t, tw.rule(), nil)
	tdMatch(t, "the judgment", member(tw.pullRecord(), "tierJudgment"), `{"status":"stopped"}`)
}

var tdAChanges = []string{
	"an administrator pauses the active revision",
	"a validation case of its diff confirmed medium pauses the active revision",
}

var tdAWrites = []struct {
	head     string
	required int
}{
	{"judged low, whose rule Milo removes", 0},
	{"raised to medium, whose one-approval rule Milo writes", 1},
}

// tdAVoidAfterSend runs change once, right after the provider applied Milo's rule write for required approvals
// (voidAfterSend); it answers whether it ran.
func tdAVoidAfterSend(tw *tdWorld, required int, change, active string) *bool {
	voided := new(bool)
	tw.source.wrap("requestReview", func(args []any, next func() (any, error)) (any, error) {
		answer, err := next()
		if err != nil {
			return answer, err
		}
		if request, ok := args[1].(sourceport.ReviewRequest); !*voided && ok && request.Required == required {
			*voided = true
			tdAVoiding[change](tw, active)
		}
		return answer, err
	})
	return voided
}

// tests/dispatch-tick-duties.test.ts > a CodeCommit pull request in apply mode whose judgment a rubric change voids
// while Milo writes its rule > is held to two approvals by the next scheduled pass when a head ${head} is voided by
// the time that write is recorded: %s
func TestTickDutiesAVoidedWhileWritingIsHeld(t *testing.T) {
	t.Parallel()
	for _, write := range tdAWrites {
		for _, change := range tdAChanges {
			t.Run(write.head+": "+change, func(t *testing.T) {
				tw := tdNew(t, tdAVoidsWrite+" > is held to two approvals by the next scheduled pass when a head "+write.head+
					" is voided by the time that write is recorded: "+change, tdOptions{})
				tdAAssertCIRunning(tw)
				active := textAt(tw.activePolicy(), "id")
				passes := tw.scheduled()
				// The first scheduled pass ticks the project, holds the new head to two and queues its review.
				passes.run(1)
				tdRequired(t, tw.rule(), 2)
				voided := tdAVoidAfterSend(tw, write.required, change, active)
				// The review finishes and judges the head low; a raise to medium then asks for one approval.
				tw.tick()
				if write.required == 1 {
					tdMatch(t, "the judgment", member(tw.pullRecord(), "tierJudgment"), `{"tier":"low"}`)
					tw.raise(tw.actor, "medium")
				}
				if !*voided {
					t.Fatal("the change never ran")
				}
				tw.source.wrap("requestReview", nil)
				// The provider has the voided judgment's rule; Milo records it and keeps the head's rule voided.
				record := tw.pullRecord()
				if !tdNull(member(record, "tierJudgment")) {
					t.Fatalf("the judgment %s stands", asJSON(member(record, "tierJudgment")))
				}
				if textAt(record, "voidedRuleHeadSha") != textAt(record, "remote", "headSha") {
					t.Fatalf("voidedRuleHeadSha %q, want the head", textAt(record, "voidedRuleHeadSha"))
				}
				if got := tdRequiredOrZero(tw.rule()); got != write.required {
					t.Fatalf("the rule needs %d, want %d", got, write.required)
				}
				changedAt := tw.clock.Now()
				holds := tw.watchHolds()
				passes.run(1)
				tdWantRule(t, tw.rule(), &tdRule{Required: 2, Members: tdPool})
				tdAHeldWithin(tw, holds, changedAt, tdMinute)
				// The hold stays until the head is judged again, which its project's tick does.
				tdAUntilJudged(tw, passes, true)
				tdMatch(t, "the judgment", member(tw.pullRecord(), "tierJudgment"), `{"status":"judged","tier":"high"}`)
				tdWantRule(t, tw.rule(), &tdRule{Required: 2, Members: tdPool})
				tdANoMerge(tw)
			})
		}
	}
}

// tests/dispatch-tick-duties.test.ts > a CodeCommit pull request in apply mode whose judgment a rubric change voids
// while Milo writes its rule > keeps the rule of a head %s (%i) in later passes once the write is recorded for the
// judgment that stands
func TestTickDutiesAKeepsTheRuleOfTheJudgmentThatStands(t *testing.T) {
	t.Parallel()
	for _, write := range tdAWrites {
		t.Run(write.head, func(t *testing.T) {
			tw := tdNew(t, fmt.Sprintf("%s > keeps the rule of a head %s (%d) in later passes once the write is recorded for the judgment that stands",
				tdAVoidsWrite, write.head, write.required), tdOptions{})
			tdAAssertCIRunning(tw)
			passes := tw.scheduled()
			passes.run(1)
			tw.tick()
			if write.required == 1 {
				tw.raise(tw.actor, "medium")
			}
			judged := tw.pullRecord()
			tdMatch(t, "the judgment", member(judged, "tierJudgment"), fmt.Sprintf(`{"status":"judged","requiredApprovals":%d}`, write.required))
			if !tdNull(member(judged, "voidedRuleHeadSha")) {
				t.Fatalf("voidedRuleHeadSha %v", member(judged, "voidedRuleHeadSha"))
			}
			if got := tdRequiredOrZero(tw.rule()); got != write.required {
				t.Fatalf("the rule needs %d, want %d", got, write.required)
			}
			holds := tw.watchHolds()
			passes.run(3)
			if holds.count() != 0 {
				t.Fatalf("%d rule writes, want none", holds.count())
			}
			if got := tdRequiredOrZero(tw.rule()); got != write.required {
				t.Fatalf("the rule needs %d, want %d", got, write.required)
			}
		})
	}
}

// tests/dispatch-tick-duties.test.ts > a CodeCommit pull request in apply mode whose judgment a rubric change voids
// while Milo writes its rule > clears the voided mark with the rule of the judgment that replaced the voided one,
// holding nothing more
func TestTickDutiesAClearsTheVoidedMarkWithTheReplacingJudgment(t *testing.T) {
	t.Parallel()
	tw := tdNew(t, tdAVoidsWrite+" > clears the voided mark with the rule of the judgment that replaced the voided one, holding nothing more", tdOptions{})
	tdAAssertCIRunning(tw)
	delivered := textAt(tw.pullRecord(), "remote", "headSha")
	passes := tw.scheduled()
	passes.run(1)
	if tier := tdAVoiding["an administrator activates a new revision"](tw, textAt(tw.activePolicy(), "id")); tier != "low" {
		t.Fatalf("tier %s", tier)
	}
	if got := textAt(tw.pullRecord(), "voidedRuleHeadSha"); got != delivered {
		t.Fatalf("voidedRuleHeadSha %q, want the delivered head", got)
	}
	passes.run(1)
	tdRequired(t, tw.rule(), 2)
	tdAUntilJudged(tw, passes, false)
	rejudged := tw.pullRecord()
	tdMatch(t, "the judgment", member(rejudged, "tierJudgment"), `{"status":"judged","tier":"low"}`)
	if !tdNull(member(rejudged, "voidedRuleHeadSha")) {
		t.Fatalf("voidedRuleHeadSha %v", member(rejudged, "voidedRuleHeadSha"))
	}
	tdWantRule(t, tw.rule(), nil)
	holds := tw.watchHolds()
	passes.run(3)
	if holds.count() != 0 {
		t.Fatalf("%d rule writes, want none", holds.count())
	}
	tdWantRule(t, tw.rule(), nil)
}

// tdAJoins adds carol to the project as a viewer.
func tdAJoins(tw *tdWorld) {
	tw.addUser("carol")
	tw.member(tw.actor, "carol", cstore.Viewer)
}

// tdAPolling sets the polling interval of the project's applied factory definition (polling).
func tdAPolling(tw *tdWorld, interval int64) {
	tw.t.Helper()
	id := profilehandler.FactoryDefinitionRecordID(tw.project)
	profile := textAt(tw.record("projects", tw.project), "profileId")
	now := float64(tw.clock.Now())
	tw.edit("factoryDefinitions", id, func(record *jsjson.Object) {
		record.Set("updatedAt", now).Set("goal", "product").Set("path", "MILO.md").Set("commit", tw.source.branchSHA).
			Set("digest", strings.Repeat("b", 64)).Set("status", "applied").Set("problems", []any{}).
			Set("profileId", profile).Set("activeProfileId", profile).Set("observedAt", now).
			Set("operations", jsjson.Obj("pollIntervalMs", float64(interval), "maxConcurrent", nil,
				"maxConcurrentByState", jsjson.NewObject(), "stallMs", nil, "turnTimeoutMs", nil, "readTimeoutMs", nil))
	})
}

// tdAAdoptBaseline adopts a new baseline of the project's current source, as f.baseline does: the fixture runner's
// baseline run of the same source finds the same coverage and changes nothing, so its candidate is the adopted
// baseline's content under a run and record of its own, which the administrator adopts.
func tdAAdoptBaseline(tw *tdWorld) {
	tw.t.Helper()
	var adopted *jsjson.Object
	for _, baseline := range tw.list("baselines") {
		if textAt(baseline, "projectId") == tw.project && textAt(baseline, "status") == "adopted" {
			adopted = baseline
		}
	}
	if adopted == nil {
		tw.t.Fatal("no adopted baseline")
	}
	run := tw.record("runs", textAt(adopted, "runId"))
	runID, err := platform.RandomUUID()
	if err != nil {
		tw.t.Fatal(err)
	}
	baselineID, err := platform.RandomUUID()
	if err != nil {
		tw.t.Fatal(err)
	}
	now := float64(tw.clock.Now())
	newRun := run.Clone().Set("id", runID).Set("revision", float64(0)).Set("createdAt", now).Set("updatedAt", now).
		Set("resultId", baselineID)
	tw.put("runs", newRun)
	candidate := adopted.Clone().Set("id", baselineID).Set("revision", float64(0)).Set("createdAt", now).
		Set("updatedAt", now).Set("status", "candidate").Set("runId", runID).Set("adoptedSha", nil).Set("adoptedBy", nil)
	stored := tw.put("baselines", candidate)
	if _, err := tw.services.Baselines.Adopt(context.Background(), tw.actor, tw.project, baselineID,
		int64(tdARevision(stored))); err != nil {
		tw.t.Fatalf("adopt: %v", err)
	}
}

// tdAOtherInputs are the administrator changes of a judged head's inputs other than its diff and target.
var tdAOtherInputs = map[string]func(tw *tdWorld){
	"a member joins the project": tdAJoins,
	"a reviewer changes their commit emails": func(tw *tdWorld) {
		tw.reviewer("bob", "bob", "bob@example.test", "bob@work.example.test")
	},
	"a new baseline is adopted": tdAAdoptBaseline,
	"another profile is activated": func(tw *tdWorld) {
		tw.t.Helper()
		ctx := context.Background()
		project := tw.record("projects", tw.project)
		profile := tw.record("profiles", textAt(project, "profileId"))
		get := func(key string) any { value, _ := profile.Get(key); return value }
		limits, _ := profile.Object("limits")
		next, err := tw.services.Projects.Revise(ctx, tw.actor, tw.project, jsjson.Obj("name", "Next profile",
			"checks", get("checks"), "requiredCi", get("requiredCi"), "limits", limits.Clone(), "stages", get("stages"),
			"harnessInstructions", get("harnessInstructions"), "extensions", []any{}, "parentId", textAt(profile, "id"),
			"workflow", get("workflow")), int64(tdARevision(project)))
		if err != nil {
			tw.t.Fatalf("revise: %v", err)
		}
		nextID := textAt(parsedObject(tw.t, next), "id")
		if _, err := tw.services.Projects.ActivateProfile(ctx, tw.actor, tw.project, nextID, int64(tdARevision(project))); err != nil {
			tw.t.Fatalf("activate profile: %v", err)
		}
		tdAPolling(tw, tdAInterval)
	},
	// The project's tick clears the judgment the membership change voided before the revision is paused.
	"a member joins, its tier processing clears the judgment, and the active revision is paused": func(tw *tdWorld) {
		tw.t.Helper()
		tdAJoins(tw)
		if _, err := tw.services.Automation.Classify(context.Background(), tw.actor, tw.project, tw.pullID); err != nil {
			tw.t.Fatalf("classify: %v", err)
		}
		if !tdNull(member(tw.pullRecord(), "tierJudgment")) {
			tw.t.Fatal("the judgment stands")
		}
		tw.pausePolicy(textAt(tw.activePolicy(), "id"))
	},
}

var tdAOtherInputsOrder = []string{
	"a member joins the project",
	"a reviewer changes their commit emails",
	"a new baseline is adopted",
	"another profile is activated",
	"a member joins, its tier processing clears the judgment, and the active revision is paused",
}

var tdAHeads = []string{"judged low without a rule", "raised to medium with a one-approval rule"}

// tests/dispatch-tick-duties.test.ts > a CodeCommit pull request in apply mode whose judgment of an unchanged head
// another input change voids > is held to two approvals by the next scheduled pass and keeps them until judged again
// when %s, for a head %s
func TestTickDutiesAOtherInputChangeIsHeldUntilJudgedAgain(t *testing.T) {
	t.Parallel()
	for _, change := range tdAOtherInputsOrder {
		for _, head := range tdAHeads {
			t.Run(change+", for a head "+head, func(t *testing.T) {
				low := head == "judged low without a rule"
				tw := tdNew(t, tdAUnchanged+" > is held to two approvals by the next scheduled pass and keeps them until judged again when "+
					change+", for a head "+head, tdOptions{})
				tdAAssertCIRunning(tw)
				passes := tw.scheduled()
				passes.run(1)
				judged := tw.pullRecord()
				required := 1
				if low {
					required = 0
				}
				tdMatch(t, "the judgment", member(judged, "tierJudgment"), fmt.Sprintf(`{"status":"judged","requiredApprovals":%d}`, required))
				if low {
					tdWantRule(t, tw.rule(), nil)
				} else {
					tdWantRule(t, tw.rule(), &tdRule{Required: 1, Members: tdPool})
				}
				changedAt := tw.clock.Now()
				holds := tw.watchHolds()
				tdAOtherInputs[change](tw)
				passes.run(1)
				tdWantRule(t, tw.rule(), &tdRule{Required: 2, Members: tdPool})
				tdAHeldWithin(tw, holds, changedAt, tdMinute)
				// The hold stays until the head is judged again, which its project's tick does.
				tdAUntilJudged(tw, passes, true)
				rejudged := tw.pullRecord()
				tdMatch(t, "the judgment", member(rejudged, "tierJudgment"),
					fmt.Sprintf(`{"status":"judged","headSha":%q}`, textAt(judged, "remote", "headSha")))
				if !tw.isCurrent() {
					t.Fatal("the judgment is not current")
				}
				// The rule then follows the new judgment.
				approvals, _ := member(rejudged, "tierJudgment", "requiredApprovals").(float64)
				if approvals == 0 {
					tdWantRule(t, tw.rule(), nil)
				} else {
					tdWantRule(t, tw.rule(), &tdRule{Required: int(approvals), Members: tdPool})
				}
				tdANoMerge(tw)
			})
		}
	}
}

// tests/dispatch-tick-duties.test.ts > a CodeCommit pull request in apply mode whose judgment of an unchanged head
// another input change voids > keeps the judged rule of a stopped pull request’s same head when a member joins, for
// a head %s
func TestTickDutiesAStoppedPullKeepsItsRuleWhenAMemberJoins(t *testing.T) {
	t.Parallel()
	for _, head := range tdAHeads {
		t.Run(head, func(t *testing.T) {
			tw := tdNew(t, tdAUnchanged+" > keeps the judged rule of a stopped pull request’s same head when a member joins, for a head "+head, tdOptions{})
			tdAAssertCancelled(tw)
			passes := tw.scheduled()
			passes.run(1)
			tdMatch(t, "the judgment", member(tw.pullRecord(), "tierJudgment"), `{"status":"stopped"}`)
			rule := tw.rule()
			tdAJoins(tw)
			holds := tw.watchHolds()
			// Past the project's tick, which processes the stopped pull request again.
			passes.run(11)
			if holds.count() != 0 {
				t.Fatalf("%d rule writes, want none", holds.count())
			}
			tdWantRule(t, tw.rule(), rule)
			tdMatch(t, "the judgment", member(tw.pullRecord(), "tierJudgment"), `{"status":"stopped"}`)
			tdANoMerge(tw)
		})
	}
}

// tests/dispatch-tick-duties.test.ts > a CodeCommit pull request in apply mode whose judgment of an unchanged head
// another input change voids > holds nothing on a head without a rule once no reviewer remains, showing until it is
// judged again that the provider enforces no approval
func TestTickDutiesAHoldsNothingOnceNoReviewerRemains(t *testing.T) {
	t.Parallel()
	const unenforced = "활성 프로젝트 리뷰어도 Milo의 승인 규칙도 없어"
	tw := tdNew(t, tdAUnchanged+" > holds nothing on a head without a rule once no reviewer remains, showing until it is judged again that the provider enforces no approval", tdOptions{})
	tdAAssertCIRunning(tw)
	passes := tw.scheduled()
	passes.run(1)
	tdWantRule(t, tw.rule(), nil)
	for _, name := range []string{"alice", "bob"} {
		tw.reviewer(name, "")
	}
	holds := tw.watchHolds()
	// Past the project's tick, which voids the judgment and queues the head's review again.
	passes.run(11)
	waiting := tw.pullRecord()
	if !tdNull(member(waiting, "tierJudgment")) {
		t.Fatalf("the judgment %s stands", asJSON(member(waiting, "tierJudgment")))
	}
	if !strings.Contains(tdReasons(waiting), unenforced) {
		t.Fatalf("reasons %q, want the unenforced one", tdReasons(waiting))
	}
	if holds.count() != 0 {
		t.Fatalf("%d rule writes, want none", holds.count())
	}
	tdWantRule(t, tw.rule(), nil)
	for n := 0; n < 4; n++ {
		if tw.judged() {
			break
		}
		tw.tick()
		passes.run(1)
	}
	// Judged low again, the head needs no approval, so nothing goes unenforced.
	judged := tw.pullRecord()
	tdMatch(t, "the judgment", member(judged, "tierJudgment"), `{"status":"judged","requiredApprovals":0}`)
	if strings.Contains(tdReasons(judged), unenforced) {
		t.Fatalf("reasons %q still hold the unenforced one", tdReasons(judged))
	}
	if holds.count() != 0 {
		t.Fatalf("%d rule writes, want none", holds.count())
	}
	tdWantRule(t, tw.rule(), nil)
	tdANoMerge(tw)
}
