package approval

import (
	"encoding/json"
	"os"
	"reflect"
	"slices"
	"testing"

	cstore "github.com/haandol/milo/server/internal/contract/store"
)

func ptr[T any](value T) *T { return &value }

func reviewer(userID, identity string, emails ...string) cstore.ProjectReviewer {
	if emails == nil {
		emails = []string{}
	}
	return cstore.ProjectReviewer{
		ID: userID, ProjectID: "p", Revision: 1, UserID: userID, Provider: cstore.ProviderGithub, Identity: identity,
		DisplayName: identity, CommitEmails: emails, Status: cstore.ProjectReviewerStatusActive,
	}
}

func members(ids ...string) map[string]bool {
	out := map[string]bool{}
	for _, id := range ids {
		out[id] = true
	}
	return out
}

func approved(identity, sha string) Review {
	return Review{Identity: identity, State: Approved, SHA: &sha}
}

// tests/automation.test.ts: excludes the requester, bots, removed reviewers and non-members.
func TestExcludesTheRequesterBotsRemovedReviewersAndNonMembers(t *testing.T) {
	removed := reviewer("c", "4")
	removed.Status = cstore.ProjectReviewerStatusRemoved
	bot := approved("3", "h")
	bot.Bot = true
	changes := approved("5", "h")
	changes.State = ChangesRequested
	count := Count(CountInput{
		State: &ReviewState{HeadSHA: "h", Complete: true, Reviews: []Review{
			approved("1", "h"), approved("2", "h"), bot, approved("4", "h"), changes, approved("6", "h"),
		}},
		Required:    2,
		Reviewers:   []cstore.ProjectReviewer{reviewer("requester", "1"), reviewer("a", "2"), reviewer("b", "3"), removed, reviewer("d", "5"), reviewer("outsider", "6")},
		Members:     members("requester", "a", "b", "c", "d"),
		RequesterID: ptr("requester"),
	})
	if !slices.Equal(count.Approvers, []string{"a"}) {
		t.Fatalf("approvers %v", count.Approvers)
	}
}

// tests/provider-wire.test.ts and tests/codecommit-source.test.ts: a dismissed approval or a change request
// never counts.
func TestNeverCountsADismissedReviewOrAChangeRequest(t *testing.T) {
	dismissed, changes := approved("303", "head"), approved("404", "head")
	dismissed.State, changes.State = Dismissed, ChangesRequested
	count := Count(CountInput{
		State:       &ReviewState{HeadSHA: "head", Complete: true, Reviews: []Review{approved("101", "head"), dismissed, changes}},
		Required:    2,
		Reviewers:   []cstore.ProjectReviewer{reviewer("alice", "101"), reviewer("carol", "303"), reviewer("dave", "404")},
		Members:     members("alice", "carol", "dave"),
		MiloCommits: []string{"head"},
	})
	if !slices.Equal(count.Approvers, []string{"alice"}) {
		t.Fatalf("approvers %v", count.Approvers)
	}
}

// tests/codecommit-source.test.ts: a reviewer who authored a commit of the head does not count, and a commit
// whose author maps to no reviewer blocks Milo's merge.
func TestKeepsACommitAuthorFromApprovingAndBlocksAnUnattributedCommit(t *testing.T) {
	arn := func(name string) string { return "arn:aws:iam::123456789012:user/" + name }
	reviewers := []cstore.ProjectReviewer{
		reviewer("bob", arn("bob"), "bob@example.test"), reviewer("carol", arn("carol"), "carol@example.test"),
		reviewer("dave", arn("dave"), "dave@example.test"),
	}
	count := func(email string) cstore.ApprovalCount {
		return Count(CountInput{
			State: &ReviewState{HeadSHA: "merge", Complete: true,
				Reviews: []Review{approved(arn("bob"), "merge"), approved(arn("dave"), "merge")},
				Commits: []Commit{{SHA: "published"}, {SHA: "bobs", AuthorEmail: &email}},
			},
			Required: 2, Reviewers: reviewers, Members: members("bob", "carol", "dave"), MiloCommits: []string{"published"},
		})
	}
	if got := count("bob@example.test"); !slices.Equal(got.Approvers, []string{"dave"}) || len(got.Unattributed) != 0 {
		t.Fatalf("count %+v", got)
	}
	if got := count("stranger@example.test"); !slices.Equal(got.Unattributed, []string{"bobs"}) {
		t.Fatalf("unattributed %v", got.Unattributed)
	}
}

// tests/delivery-contract.test.ts: a person's commit on a Milo pull request is a human commit, not Milo's.
func TestCountsAPersonsCommitAsAnUnattributedHumanCommit(t *testing.T) {
	count := Count(CountInput{
		State:    &ReviewState{HeadSHA: "head", Complete: true, Commits: []Commit{{SHA: "milo"}, {SHA: "head", AuthorEmail: ptr("p@example.test")}}},
		Required: 1, Members: members(), MiloCommits: []string{"milo"},
	})
	if !slices.Equal(count.Unattributed, []string{"head"}) {
		t.Fatalf("unattributed %v", count.Unattributed)
	}
}

// tests/codecommit-source.test.ts: an Identity Center session names its person whatever the permission set,
// and an IAM user stays its own ARN.
func TestNamesThePersonOfAReviewerIdentity(t *testing.T) {
	const role = "AWSReservedSSO_Reviewers_0123456789abcdef"
	session := func(role, name string) string {
		return "arn:aws:sts::123456789012:assumed-role/" + role + "/" + name
	}
	alice := "arn:aws:iam::123456789012:user/engineering/Alice"
	if ReviewerPerson(alice) != "arn:aws:iam::123456789012:user/engineering/alice" {
		t.Fatal("an IAM user is not its own lowercased ARN")
	}
	if ReviewerPerson(session(role, "bob@example.com")) != ReviewerPerson(session("AWSReservedSSO_Admins_1", "BOB@example.com")) {
		t.Fatal("two permission sets name two people")
	}
	if ReviewerPerson("arn:aws:iam::123456789012:user/bob@example.com") == ReviewerPerson(session(role, "bob@example.com")) {
		t.Fatal("an IAM user named like a session is that person")
	}
	other := "arn:aws:sts::999999999999:assumed-role/" + role + "/bob@example.com"
	if ReviewerPerson(other) == ReviewerPerson(session(role, "bob@example.com")) {
		t.Fatal("sessions of two accounts name one person")
	}
}

func TestRequiresTheLargerOfTheTierAndTheProtectionCount(t *testing.T) {
	judgment := &cstore.PullTierJudgment{RequiredApprovals: 1}
	for _, c := range []struct {
		protection cstore.Nullable[float64]
		want       float64
	}{
		{cstore.Nullable[float64]{}, 1}, {cstore.Null[float64](), 1}, {cstore.Of(0.0), 1}, {cstore.Of(2.0), 2},
	} {
		if got := Required(judgment, &cstore.RemotePull{RequiredApprovals: c.protection}); got != c.want {
			t.Fatalf("%+v: %v, want %v", c.protection, got, c.want)
		}
	}
}

// typescriptApprovals is testdata/typescript-approvals.json: what the TypeScript approval rules answered for
// fixed inputs, the recorded TypeScript behavior.
type typescriptApprovals struct {
	Counts []struct {
		Name  string `json:"name"`
		Input struct {
			State struct {
				HeadSHA string `json:"headSha"`
				Reviews []struct {
					Identity string       `json:"identity"`
					State    ReviewStatus `json:"state"`
					SHA      *string      `json:"sha"`
					Bot      bool         `json:"bot"`
				} `json:"reviews"`
				Commits []struct {
					SHA            string   `json:"sha"`
					AuthorIdentity *string  `json:"authorIdentity"`
					AuthorEmail    *string  `json:"authorEmail"`
					Bot            bool     `json:"bot"`
					Parents        []string `json:"parents"`
				} `json:"commits"`
				Requested []string `json:"requested"`
				Complete  bool     `json:"complete"`
			} `json:"state"`
			Required    float64                  `json:"required"`
			Reviewers   []cstore.ProjectReviewer `json:"reviewers"`
			Members     []string                 `json:"members"`
			RequesterID *string                  `json:"requesterId"`
			MiloCommits []string                 `json:"miloCommits"`
		} `json:"input"`
		Count cstore.ApprovalCount `json:"count"`
	} `json:"counts"`
	Persons [][2]string `json:"persons"`
}

func TestCountsAndNamesAsTypeScriptDoes(t *testing.T) {
	raw, err := os.ReadFile("testdata/typescript-approvals.json")
	if err != nil {
		t.Fatal(err)
	}
	var fixture typescriptApprovals
	if err := json.Unmarshal(raw, &fixture); err != nil {
		t.Fatal(err)
	}
	for _, item := range fixture.Counts {
		in := item.Input
		state := &ReviewState{HeadSHA: in.State.HeadSHA, Requested: in.State.Requested, Complete: in.State.Complete}
		for _, review := range in.State.Reviews {
			state.Reviews = append(state.Reviews, Review{Identity: review.Identity, State: review.State, SHA: review.SHA, Bot: review.Bot})
		}
		for _, commit := range in.State.Commits {
			state.Commits = append(state.Commits, Commit{
				SHA: commit.SHA, AuthorIdentity: commit.AuthorIdentity, AuthorEmail: commit.AuthorEmail, Bot: commit.Bot,
				Parents: commit.Parents,
			})
		}
		got := Count(CountInput{
			State: state, Required: in.Required, Reviewers: in.Reviewers, Members: members(in.Members...),
			RequesterID: in.RequesterID, MiloCommits: in.MiloCommits,
		})
		if !reflect.DeepEqual(got, item.Count) {
			t.Errorf("%s:\n got %+v\nwant %+v", item.Name, got, item.Count)
		}
	}
	for _, item := range fixture.Persons {
		if got := ReviewerPerson(item[0]); got != item[1] {
			t.Errorf("ReviewerPerson(%q) = %q, want %q", item[0], got, item[1])
		}
	}
}
