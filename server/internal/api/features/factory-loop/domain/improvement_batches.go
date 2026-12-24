// Package factoryloopdomain holds the factory improvement loop's pure rules: where an improvement batch
// stands, what its commit writes to the factory definition, the points a pattern review proposes, and the
// rules a request analysis bundle and a pattern follow.
package factoryloopdomain

import (
	"crypto/sha256"
	"encoding/hex"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/js"
	"github.com/haandol/milo/server/internal/jsjson"
	"slices"
)

// Active are the statuses of a run whose work is not over yet.
var Active = []cstore.RunStatus{cstore.RunStatusQueued, cstore.RunStatusRunning, cstore.AwaitingUser, cstore.AwaitingExternal}

// BuiltDefinition is the MILO.md text the improvement request's latest build wrote, decoded from its
// encoding as UTF-8 (each invalid sequence as U+FFFD); nil when the build left the file as the base has it or
// removed it.
func BuiltDefinition(run *cstore.RunsClass) *string {
	for _, change := range run.Changes {
		if change.Path != domain.FactoryPath {
			continue
		}
		if change.Content == nil {
			return nil
		}
		text := jsjson.DecodeUTF8(fileBytes(*change.Content, change.Encoding))
		return &text
	}
	return nil
}

// ComparisonReadMS is how long after claiming its batch a comparison may read the definition the batch's pull
// request holds; otherwise it records nothing and lets go, for the next attempt to read again. Each provider
// request of the read is bounded by 15 seconds and each git command by two minutes; the dispatcher pass that
// makes the next attempt ends within five minutes anyway.
const ComparisonReadMS = 5 * 60_000

// ComparisonRecordMS is how much longer a comparison then has to record its bundle and comparison, store
// reads and writes only, in one transaction, or it records nothing.
const ComparisonRecordMS = 60_000

// ComparisonClaimMS is how long a comparison's claim on its batch lives: its read and record time limits
// together. Past it the attempt that claimed the batch can record nothing any more, so the claim is no one's:
// it refuses no end and holds nothing, and the end, the next attempt or any control pass lets it go.
const ComparisonClaimMS = ComparisonReadMS + ComparisonRecordMS

// LeavableOut are the points a revision of the improvement request may leave out: all of them, by id, one at
// least staying.
func LeavableOut(run *cstore.RunsClass) []string {
	ids := []string{}
	if run.Improvement != nil {
		for _, point := range run.Improvement.Points {
			ids = append(ids, point.ID)
		}
	}
	return ids
}

// EndedBatch is the batch run recording that it ended at `at` for reason, by actorID (nil: Milo). The end
// lets go of a comparison claim it still carries: a live one meets the end in its record's transaction and
// records nothing.
func EndedBatch(run cstore.RunsClass, reason string, actorID *string, at float64) cstore.RunsClass {
	improvement := cstore.RunImprovement{}
	if run.Improvement != nil {
		improvement = *run.Improvement
	}
	improvement.Comparing = nil
	improvement.Ended = &cstore.RunImprovementEnded{Reason: reason, ActorID: actorID, At: at}
	run.Improvement = &improvement
	run.UpdatedAt = at
	return run
}

// ComparisonClaimed reports whether a comparison that may still record claims the batch at now: a claim
// younger than ComparisonClaimMS. An older one is no one's: it refuses no end, and what sees it may let it go.
func ComparisonClaimed(improvement *cstore.RunImprovement, now float64) bool {
	return improvement != nil && improvement.Comparing != nil && now-improvement.Comparing.At < ComparisonClaimMS
}

// KeptCasesMax is the most kept cases one comparison replays besides the grouped requests' own.
const KeptCasesMax = 200

// BatchState is where an improvement batch stands.
type BatchState string

// The places an improvement batch can stand.
const (
	// BatchOpen: its run is queued or running, or its committed batch is still to be published, compared,
	// merged or decided.
	BatchOpen BatchState = "open"
	// BatchAdopted: its bundle was activated and its definition is still the active profile.
	BatchAdopted BatchState = "adopted"
	// BatchRolledBack: after its activation the profile it replaced was activated again.
	BatchRolledBack BatchState = "rolled_back"
	// BatchSuperseded: another profile was activated in its place.
	BatchSuperseded BatchState = "superseded"
	// BatchEnded: it ended without activation, because its bundle was rejected, its pull request closed
	// without merging, it committed nothing, or it was ended with a reason before it was presented or decided.
	BatchEnded BatchState = "ended"
)

// StateOfBatch is where one improvement batch stands, given the project's pull requests and the bundles by
// id. A decided request, passed or not, is open until its pull request is decided, also while its publication
// still has to be made.
func StateOfBatch(run *cstore.RunsClass, pulls []cstore.PullsClass, bundles map[string]cstore.Evolution) BatchState {
	if slices.Contains(Active, run.Status) {
		return BatchOpen
	}
	improvement := run.Improvement
	if (run.Status != cstore.RunStatusCompleted && run.Status != cstore.RunStatusFailed) || improvement == nil ||
		improvement.Commit == nil || improvement.Ended != nil {
		return BatchEnded
	}
	var bundle *cstore.Evolution
	if improvement.EvolutionID != nil && *improvement.EvolutionID != "" {
		if found, ok := bundles[*improvement.EvolutionID]; ok {
			bundle = &found
		}
	}
	if bundle != nil && bundle.Status == cstore.EvolutionStatusAdopted {
		switch {
		case improvement.Deactivated == nil:
			return BatchAdopted
		case improvement.Deactivated.Rollback:
			return BatchRolledBack
		default:
			return BatchSuperseded
		}
	}
	if bundle != nil && bundle.Status == cstore.EvolutionStatusRejected {
		return BatchEnded
	}
	if pull := BatchPull(run, pulls); pull != nil && pull.Remote.State == cstore.RemotePullStateClosed {
		return BatchEnded
	}
	return BatchOpen
}

// BatchPull is the one pull request an improvement batch is presented as: the one its first commit made, or,
// for a batch worked again without some points that has none of its own yet, the one of the batch it redoes,
// which its first commit updates. Milo sends no commit of the batch to any other pull request, so a batch has
// at most one; nil before it has any.
func BatchPull(run *cstore.RunsClass, pulls []cstore.PullsClass) *cstore.PullsClass {
	for i := range pulls {
		if pulls[i].RunID == run.ID {
			return &pulls[i]
		}
	}
	if run.PredecessorID != nil && *run.PredecessorID != "" {
		for i := range pulls {
			if pulls[i].RunID == *run.PredecessorID {
				return &pulls[i]
			}
		}
	}
	return nil
}

// BatchDefinitionHeldReason is why a definition an improvement batch changed is not selected as a profile
// outside that batch's bundle.
const BatchDefinitionHeldReason = "개선 묶음이 바꾼 정의는 그 묶음의 벤치마크 비교를 거쳐 개선 묶음으로만 활성화할 수 있습니다. 병합한 정의가 비교한 정의와 다르면 묶음을 다시 비교해야 합니다."

// BatchDefinitionHeld is the refusal of a profile selection that would activate a definition an improvement
// batch changed outside that batch's bundle: a not_ready failure (it wraps one, so domain.Safe answers it)
// whose text people read is BatchDefinitionHeldReason, the reason the repository definition's record shows
// for the same definition.
type BatchDefinitionHeld struct{}

func (BatchDefinitionHeld) Error() string { return BatchDefinitionHeldReason }

// Unwrap is the not_ready failure the refusal is.
func (BatchDefinitionHeld) Unwrap() error { return domain.NewError(domain.NotReady) }

// ChangesDefinition reports whether the batch's own commit changes the factory definition.
func ChangesDefinition(run *cstore.RunsClass) bool {
	if run.Improvement == nil {
		return false
	}
	return slices.ContainsFunc(run.Improvement.Commit, func(change cstore.FileChange) bool {
		return change.Path == domain.FactoryPath
	})
}

// WrittenDefinitions are the digests of the MILO.md the batch's own commit wrote: the SHA-256, in hex, of
// the bytes a provider reads back, one per write that does not remove the file.
func WrittenDefinitions(run *cstore.RunsClass) []string {
	digests := []string{}
	if run.Improvement == nil {
		return digests
	}
	for _, change := range run.Improvement.Commit {
		if change.Path == domain.FactoryPath && change.Content != nil {
			sum := sha256.Sum256(fileBytes(*change.Content, change.Encoding))
			digests = append(digests, hex.EncodeToString(sum[:]))
		}
	}
	return digests
}

// CommitAncestry answers whether the history of version holds commit, as the provider answers it: nil when
// it cannot say.
type CommitAncestry func(version, commit string) (*bool, error)

// LacksMerges reports whether the provider shows that the history of commit holds none of the merge commits
// merges: false as soon as one is unnamed (nil), held, or its answer is unknown, asking no further. A failed
// question fails the answer.
func LacksMerges(commit string, merges []*string, contains CommitAncestry) (bool, error) {
	for _, merge := range merges {
		if merge == nil {
			return false, nil
		}
		held, err := contains(commit, *merge)
		if err != nil {
			return false, err
		}
		if held == nil || *held {
			return false, nil
		}
	}
	return true, nil
}

// profileProposals are the profile proposals of a finished pattern review, in the review's order, each with
// the cause its first finding names; a review without a pattern or an assessment has none.
func profileProposals(review *cstore.Review) ([]cstore.ReviewProposal, []cstore.Cause) {
	pattern := review.Evidence.Pattern
	if pattern == nil || review.Assessment == nil {
		return nil, nil
	}
	causes := map[string]cstore.Cause{}
	for _, finding := range review.Assessment.Findings {
		if finding.Cause != nil {
			causes[finding.ID] = *finding.Cause
		} else {
			delete(causes, finding.ID)
		}
	}
	var proposals []cstore.ReviewProposal
	var found []cstore.Cause
	for _, proposal := range review.Assessment.Proposals {
		if proposal.Target != cstore.EvolutionTargetKindProfile || len(proposal.FindingIDS) == 0 {
			continue
		}
		// Accepting the review left only proposals whose findings name one of the grouped causes.
		if cause := causes[proposal.FindingIDS[0]]; cause != "" {
			proposals = append(proposals, proposal)
			found = append(found, cause)
		}
	}
	return proposals, found
}

// AwaitingAdministrator are the causes of the proposals of a finished pattern review that wait for the
// administrator, in the review's order: those for a cause the review's evidence names as needing a check that
// propose no registered check. Such a proposal stays out of its batch, its noCheckReason saying why the rule
// cannot be checked mechanically.
func AwaitingAdministrator(review *cstore.Review) []cstore.Cause {
	causes := []cstore.Cause{}
	proposals, found := profileProposals(review)
	for i, proposal := range proposals {
		if CheckRequired(review, found[i]) && ProposedEnforcement(proposal.RegisteredCheck) == cstore.Guidance {
			causes = append(causes, found[i])
		}
	}
	return causes
}

// CheckRequired reports whether a pattern review's evidence names the cause as one a guidance sentence no
// longer answers.
func CheckRequired(review *cstore.Review, cause cstore.Cause) bool {
	return review.Evidence.Pattern != nil && slices.Contains(review.Evidence.Pattern.CheckRequiredCauses, cause)
}

// ImprovementPoints are the execution-method proposals of a finished pattern review, one point each, in the
// review's order: a proposal to the profile whose first finding names a cause, with that cause, the
// different requests whose grouped findings have that cause (in UTF-16 order), the proposal's change, reason
// and the check it proposes for the rule or why it proposes none, and the enforcement it plans. A proposal for
// a cause that needs a check yet proposes none is no point: it waits for the administrator (see
// AwaitingAdministrator). A review without a pattern or an assessment proposes none.
func ImprovementPoints(review *cstore.Review) []cstore.ImprovementPoint {
	points := []cstore.ImprovementPoint{}
	proposals, causes := profileProposals(review)
	for i, proposal := range proposals {
		cause := causes[i]
		enforcement := ProposedEnforcement(proposal.RegisteredCheck)
		required := CheckRequired(review, cause)
		if required && enforcement == cstore.Guidance {
			continue
		}
		requestIDs := []string{}
		for _, finding := range review.Evidence.Pattern.Findings {
			if finding.Cause == cause && !slices.Contains(requestIDs, finding.RequestID) {
				requestIDs = append(requestIDs, finding.RequestID)
			}
		}
		slices.SortFunc(requestIDs, js.CompareUTF16)
		var checkRequired *bool
		if required {
			checkRequired = &required
		}
		points = append(points, cstore.ImprovementPoint{
			ID:            proposal.ID,
			Cause:         cause,
			RequestIDS:    requestIDs,
			Enforcement:   &enforcement,
			CheckRequired: checkRequired,
			Proposal: cstore.ImprovementPointProposal{
				Before:          proposal.Before,
				After:           proposal.After,
				Reason:          proposal.Reason,
				RegisteredCheck: proposal.RegisteredCheck,
				NoCheckReason:   proposal.NoCheckReason,
			},
		})
	}
	return points
}

// fileBytes are the bytes of a file's content in its encoding, as Node's Buffer.from(content, encoding)
// makes them: UTF-8 with a lone surrogate as U+FFFD, or base64 read as Node reads it.
func fileBytes(content string, encoding cstore.EChangeEncoding) []byte {
	if encoding == cstore.Base64 {
		return js.DecodeBase64(content)
	}
	return []byte(jsjson.WellFormed(content))
}
