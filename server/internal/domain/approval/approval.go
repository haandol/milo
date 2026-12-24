// Package approval counts the qualified human approvals of a pull request's head and the approvals a merge
// needs. Everything it reads of a pull request is untrusted provider data, used only to count qualified
// approvals; none of it is an approval by itself. It performs no I/O.
package approval

import (
	"regexp"
	"slices"
	"strings"

	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/js"
	"github.com/haandol/milo/server/internal/jsjson"
)

// ReviewState is the reviews and commits of one pull request as the provider reports them. It is a port
// value of the source connectors that no record holds, so it is defined here.
type ReviewState struct {
	HeadSHA string
	// Reviews holds the latest review state per provider identity.
	Reviews []Review
	// Commits are the pull request's commits between its target and head.
	Commits []Commit
	// Requested are the identities the provider currently lists as requested reviewers or approval-rule
	// members.
	Requested []string
	// Rule is Milo's CodeCommit approval rule as the provider holds it, or nil when there is none.
	Rule *Rule
	// Complete reports whether every list was read completely; otherwise the count cannot satisfy a merge.
	Complete bool
}

// ReviewStatus is the state of one provider review.
type ReviewStatus string

// The provider review states.
const (
	Approved         ReviewStatus = "approved"
	ChangesRequested ReviewStatus = "changes_requested"
	Dismissed        ReviewStatus = "dismissed"
)

// Review is one provider identity's latest review.
type Review struct {
	Identity string
	State    ReviewStatus
	// SHA is the commit the review was left on; nil when the provider does not say.
	SHA *string
	Bot bool
}

// Commit is one commit of a pull request.
type Commit struct {
	SHA string
	// AuthorIdentity is the provider account of the commit author; nil when the provider knows none.
	AuthorIdentity *string
	AuthorEmail    *string
	Bot            bool
	// Parents are the commit's parents in order, when the provider names them; nil when it does not.
	Parents []string
}

// Rule is Milo's approval rule as CodeCommit holds it.
type Rule struct {
	Required   float64
	Members    []string
	Overridden bool
}

// CountInput is what an approval count reads.
type CountInput struct {
	State    *ReviewState
	Required float64
	// Reviewers are the project's registered reviewers, active or removed.
	Reviewers []cstore.ProjectReviewer
	// Members are the user ids of the project's current members.
	Members map[string]bool
	// RequesterID is the user who requested the change; nil when none.
	RequesterID *string
	// MiloCommits are the heads Milo itself published; commits outside them are human commits.
	MiloCommits []string
	// Solo is whether the project's solo operation is on (see SoloApplies).
	Solo bool
	// Administrators are the user ids of the project's current members who hold the administrator role and are
	// people, not the installation agent.
	Administrators map[string]bool
}

// The reasons a count shows while solo operation is on.
const (
	SoloApplied = "1인 운영: 요청자가 프로젝트의 유일한 관리자이자 리뷰어라 요청자의 현재 head 승인을 1건까지 셉니다."
	// SoloOneApproval is why a pull request needing more than one approval waits under solo operation.
	SoloOneApproval   = "1인 운영은 요청자 승인 1건만 셀 수 있어, 필요 승인이 2명 이상인 PR은 다른 리뷰어의 승인이나 사람의 직접 병합을 기다립니다."
	SoloNoRequester   = "1인 운영이 켜져 있지만 이 변경에는 요청자가 없어 적용하지 않습니다."
	SoloNotAdmin      = "1인 운영이 켜져 있지만 요청자가 프로젝트 관리자가 아니어서 요청자 승인을 세지 않습니다."
	SoloNotReviewer   = "1인 운영이 켜져 있지만 요청자가 활성 리뷰어로 등록되지 않아 요청자 승인을 세지 않습니다."
	SoloOtherReviewer = "1인 운영이 켜져 있지만 요청자 밖에 리뷰어가 있어 요청자 승인을 세지 않습니다."
	SoloOtherAdmin    = "1인 운영이 켜져 있지만 요청자 밖에 관리자가 있어 요청자 승인을 세지 않습니다."
	SoloAuthor        = "1인 운영이 켜져 있지만 요청자가 이 head에 커밋을 더해 요청자 승인을 세지 않습니다."
)

// SoloApplies reports whether solo operation applies to a count, and why: it is on, there is a requester, the
// requester is a current administrator with an active reviewer registration, and no other current member holds
// an active reviewer registration or, being a person, the administrator role. active are the active
// registrations of current members. reason is "" while solo operation is off.
func SoloApplies(input CountInput, active []*cstore.ProjectReviewer) (applies bool, reason string) {
	if !input.Solo {
		return false, ""
	}
	if input.RequesterID == nil || *input.RequesterID == "" {
		return false, SoloNoRequester
	}
	requester := *input.RequesterID
	if !input.Members[requester] || !input.Administrators[requester] {
		return false, SoloNotAdmin
	}
	registered := false
	for _, reviewer := range active {
		if reviewer.UserID != requester {
			return false, SoloOtherReviewer
		}
		registered = true
	}
	if !registered {
		return false, SoloNotReviewer
	}
	for userID := range input.Administrators {
		if userID != requester && input.Members[userID] {
			return false, SoloOtherAdmin
		}
	}
	return true, SoloApplied
}

// Count counts qualified approvals of the current head. One approval is an approved review on exactly the
// current head by an active project reviewer who is still a project member. Approvals count per member. The
// requester (unless solo operation applies, see SoloApplies), Milo, automation accounts, reviewers who authored
// a human commit of the head, and reviewers with a later change request or dismissal never count. A human commit
// whose author maps to no reviewer and no provider user stays unattributed and blocks Milo's merge whatever the
// count. A merge needs at least Required approvers; while the lists were not read completely, no approver counts.
// While solo operation is on, the count says whether it applied and why; that never holds a merge by itself.
func Count(input CountInput) cstore.ApprovalCount {
	state := input.State
	var active []*cstore.ProjectReviewer
	for i := range input.Reviewers {
		reviewer := &input.Reviewers[i]
		if reviewer.Status == cstore.ProjectReviewerStatusActive && input.Members[reviewer.UserID] {
			active = append(active, reviewer)
		}
	}
	// Under solo operation the requester is the only one who could review, so they are not excluded as the
	// requester; the commit author rule below still applies to them.
	solo, soloReason := SoloApplies(input, active)
	requester := func(userID string) bool {
		return !solo && input.RequesterID != nil && *input.RequesterID == userID
	}
	// Later reviewers of one person or email take its place, as a Map built in order keeps the last.
	byIdentity := map[string]*cstore.ProjectReviewer{}
	byEmail := map[string]*cstore.ProjectReviewer{}
	for _, reviewer := range active {
		byIdentity[ReviewerPerson(reviewer.Identity)] = reviewer
	}
	for _, reviewer := range active {
		for _, email := range reviewer.CommitEmails {
			byEmail[js.ToLowerCase(email)] = reviewer
		}
	}
	reasons := []string{}
	authors := map[string]bool{}
	unattributed := []string{}
	for _, commit := range state.Commits {
		if slices.Contains(input.MiloCommits, commit.SHA) || commit.Bot {
			continue
		}
		var reviewer *cstore.ProjectReviewer
		if commit.AuthorIdentity != nil && *commit.AuthorIdentity != "" {
			reviewer = byIdentity[ReviewerPerson(*commit.AuthorIdentity)]
		}
		if reviewer == nil && commit.AuthorEmail != nil && *commit.AuthorEmail != "" {
			reviewer = byEmail[js.ToLowerCase(*commit.AuthorEmail)]
		}
		if reviewer != nil {
			authors[reviewer.UserID] = true
		} else if commit.AuthorIdentity == nil || *commit.AuthorIdentity == "" {
			unattributed = append(unattributed, commit.SHA)
		}
	}
	// The requester's own commit is their code, so their approval is no review of it, solo or not.
	if solo && authors[*input.RequesterID] {
		solo, soloReason = false, SoloAuthor
	}
	if len(unattributed) > 0 {
		reasons = append(reasons, "작성자를 확인하지 못한 사람 커밋이 있어 Milo가 병합하지 않습니다: "+
			strings.Join(unattributed, ", "))
	}
	approvers := []string{}
	for _, review := range state.Reviews {
		reviewer := byIdentity[ReviewerPerson(review.Identity)]
		if reviewer == nil || review.Bot || review.State != Approved || review.SHA == nil || *review.SHA != state.HeadSHA {
			continue
		}
		if requester(reviewer.UserID) || authors[reviewer.UserID] || slices.Contains(approvers, reviewer.UserID) {
			continue
		}
		approvers = append(approvers, reviewer.UserID)
	}
	eligible := []string{}
	for _, reviewer := range active {
		if !requester(reviewer.UserID) && !authors[reviewer.UserID] {
			eligible = append(eligible, reviewer.Identity)
		}
	}
	if !state.Complete {
		reasons = append(reasons, "리뷰·커밋 목록을 모두 읽지 못해 승인 수를 확정하지 못했습니다.")
	}
	if float64(len(eligible)) < input.Required {
		reasons = append(reasons, "자격 리뷰어가 "+jsjson.FormatNumber(float64(len(eligible)))+"명으로 필요 승인 "+
			jsjson.FormatNumber(input.Required)+"명보다 적습니다.")
		if solo && input.Required > 1 {
			reasons = append(reasons, SoloOneApproval)
		}
	}
	if state.Complete {
		js.SortUTF16(approvers)
	} else {
		approvers = []string{}
	}
	count := cstore.ApprovalCount{
		HeadSHA:      state.HeadSHA,
		Required:     input.Required,
		Approvers:    approvers,
		Eligible:     eligible,
		Unattributed: unattributed,
		Reasons:      reasons,
	}
	if input.Solo {
		count.SoloOperation = &cstore.SoloOperationCount{Applies: solo, Reason: soloReason}
	}
	return count
}

// Required is the qualified approvals a judged pull request needs: its tier's count, or the larger count the
// repository's own protection requires of every pull request. A protection count the provider could not read
// adds nothing here, and Milo never merges while it stays unknown (see RemotePull.RequiredApprovals).
func Required(judgment *cstore.PullTierJudgment, remote *cstore.RemotePull) float64 {
	protection, _ := remote.RequiredApprovals.Get()
	return max(judgment.RequiredApprovals, protection)
}

// identityCenterSession is an IAM Identity Center session ARN, matched case-insensitively over ASCII letters
// (see ReviewerPerson).
var identityCenterSession = regexp.MustCompile(`^arn:aws:sts::(\d{12}):assumed-role/awsreservedsso_[\w+=,.@-]+/([\w+=,.@-]{2,64})$`)

// ReviewerPerson is the person a reviewer identity names, for keeping one person to one project reviewer. IAM
// Identity Center signs a person in under every permission set assigned to them with their user name as the
// session name, so its sessions in one AWS account name the same person whatever the permission set. Every
// other identity, such as an IAM user ARN or a GitHub user id, names itself. Case is ignored: the person is
// lowercased as JavaScript's toLowerCase does.
func ReviewerPerson(identity string) string {
	if session := identityCenterSession.FindStringSubmatch(js.LowerASCII(identity)); session != nil {
		return "aws:" + session[1] + ":identity-center:" + session[2]
	}
	return js.ToLowerCase(identity)
}
