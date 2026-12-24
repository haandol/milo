package forge

import (
	"context"
	"math"
	"regexp"
	"slices"
	"strings"

	"github.com/haandol/milo/server/internal/connectors/source"
	"github.com/haandol/milo/server/internal/connectors/values"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/js"
	"github.com/haandol/milo/server/internal/jsjson"
)

// Pull reads a pull request (GitLab merge request) by its numeric id with its files, checks, approvals and
// merge conditions.
func (c *Connector) Pull(ctx context.Context, target source.Target, credential source.Credential, remoteID string) (*cstore.RemotePull, error) {
	if !source.Digits.MatchString(remoteID) {
		return nil, domain.NewError(domain.InvalidInput)
	}
	if github(target.SourceConnection) {
		return c.githubPull(ctx, target.SourceConnection, credential, remoteID)
	}
	return c.gitlabPull(ctx, target.SourceConnection, credential, remoteID)
}

var reviewStates = []string{"APPROVED", "CHANGES_REQUESTED", "DISMISSED"}

// latestReviews keeps each GitHub user's latest approval, change request or dismissal, in the order each user
// first reviewed.
func latestReviews(reviews []any) (*ordered[any], error) {
	latest := newOrdered[any]()
	for _, review := range reviews {
		state, err := member(review, "state")
		if err != nil {
			return nil, err
		}
		if !includesString(reviewStates, js.String(state)) {
			continue
		}
		user, err := childOf(review, "user")
		if err != nil {
			return nil, err
		}
		latest.set(js.String(values.Member(user, "id")), review)
	}
	return latest, nil
}

func includesString(list []string, s string) bool {
	for _, item := range list {
		if item == s {
			return true
		}
	}
	return false
}

func (c *Connector) githubPull(ctx context.Context, connection cstore.SourceConnection, credential source.Credential, id string) (*cstore.RemotePull, error) {
	base, err := c.path(connection)
	if err != nil {
		return nil, err
	}
	value, err := c.get(ctx, connection, base+"/pulls/"+id, credential, false)
	if err != nil {
		return nil, err
	}
	if value == nil {
		return nil, domain.NewError(domain.NotFound)
	}
	head, err := values.Child(value, "head")
	if err != nil {
		return nil, err
	}
	target, err := values.Child(value, "base")
	if err != nil {
		return nil, err
	}
	headSHA, err := values.String(values.Member(head, "sha"))
	if err != nil {
		return nil, err
	}
	targetRef, err := values.String(values.Member(target, "ref"))
	if err != nil {
		return nil, err
	}
	encodedRef, err := js.EncodeURIComponent(targetRef)
	if err != nil {
		return nil, err
	}
	branch, err := c.get(ctx, connection, base+"/branches/"+encodedRef, credential, false)
	if err != nil {
		return nil, err
	}
	if branch == nil {
		return nil, domain.NewError(domain.ProviderUnavailable)
	}
	branchCommit, err := values.Child(branch, "commit")
	if err != nil {
		return nil, err
	}
	baseSHA, err := values.String(values.Member(branchCommit, "sha"))
	if err != nil {
		return nil, err
	}
	files, err := c.pages(ctx, connection, base+"/pulls/"+id+"/files", credential)
	if err != nil {
		return nil, err
	}
	checkResponse, err := c.get(ctx, connection, base+"/commits/"+headSHA+"/check-runs?per_page=100", credential, false)
	if err != nil {
		return nil, err
	}
	runs, err := values.Objects(orElse(values.Member(checkResponse, "check_runs"), []any{}))
	if err != nil {
		return nil, err
	}
	checkComplete := values.JSNumber(orElse(values.Member(checkResponse, "total_count"), 0.0)) <= float64(len(runs))
	protection, err := c.getOptional(ctx, connection, base+"/branches/"+encodedRef+"/protection", credential)
	if err != nil {
		return nil, err
	}
	statusChecks, err := values.Child(orEmpty(protection), "required_status_checks")
	if err != nil {
		return nil, err
	}
	var required []*jsjson.Object
	if list := values.Member(statusChecks, "checks"); isList(list) {
		if required, err = values.Objects(list); err != nil {
			return nil, err
		}
	}
	// GitHub reports clean, or unstable when only checks its protection does not require are failing or pending:
	// either way the protection admits the merge against the current target, and required checks that passed
	// attest that target. Any other state (behind, blocked, dirty, draft, unknown) attests nothing.
	mergeableState := values.Member(value, "mergeable_state")
	satisfied := js.StrictEqual(mergeableState, "clean") || js.StrictEqual(mergeableState, "unstable")
	reviews, err := c.pages(ctx, connection, base+"/pulls/"+id+"/reviews", credential)
	if err != nil {
		return nil, err
	}
	latest, err := latestReviews(reviews)
	if err != nil {
		return nil, err
	}
	reviewProtection, err := values.Child(orEmpty(protection), "required_pull_request_reviews")
	if err != nil {
		return nil, err
	}
	requiredApprovals := values.JSNumber(orElse(values.Member(reviewProtection, "required_approving_review_count"), 0.0))
	approvals := 0
	changesRequested := false
	for _, review := range latest.list() {
		state, _ := member(review, "state")
		commit, _ := member(review, "commit_id")
		if js.StrictEqual(state, "APPROVED") && js.StrictEqual(commit, headSHA) {
			approvals++
		}
		if js.StrictEqual(state, "CHANGES_REQUESTED") {
			changesRequested = true
		}
	}
	// Comments are optional feedback evidence: an unreadable list stays unknown and never blocks PR state.
	conversation, conversationErr := c.pages(ctx, connection, base+"/issues/"+id+"/comments", credential)
	contexts := values.Member(statusChecks, "contexts")
	checks := []cstore.CiCheck{}
	for _, run := range runs {
		app, err := values.Child(run, "app")
		if err != nil {
			return nil, err
		}
		runName := values.Member(run, "name")
		var binding *jsjson.Object
		for _, entry := range required {
			if js.StrictEqual(values.Member(entry, "context"), runName) {
				binding = entry
				break
			}
		}
		appID := values.Member(app, "id")
		bindingApp := values.Member(binding, "app_id")
		trusted := values.JSNumber(appID) > 0 &&
			(js.StrictEqual(values.Member(app, "slug"), "github-actions") || (binding != nil && js.StrictEqual(bindingApp, appID)) ||
				(binding == nil && js.StrictEqual(jsjson.Undefined{}, appID)))
		contextList, _ := contexts.([]any)
		isEnforced := (binding != nil && (js.StrictEqual(bindingApp, appID) || bindingApp == nil || js.StrictEqual(bindingApp, -1.0))) ||
			(contextList != nil && includes(contextList, runName))
		name, err := values.String(runName)
		if err != nil {
			return nil, err
		}
		runHead, err := values.String(values.Member(run, "head_sha"))
		if err != nil {
			return nil, err
		}
		check := cstore.CiCheck{Name: name, HeadSHA: runHead, Trusted: trusted, Enforced: isEnforced}
		if satisfied {
			check.BaseSHA = &baseSHA
		}
		check.Status = CheckRunStatus(values.Member(run, "status"), values.Member(run, "conclusion"))
		// A re-run is a new check run with its own id.
		if runID := values.Member(run, "id"); isNumber(runID) || isString(runID) {
			check.Execution = cstore.Of(js.String(runID))
		}
		checks = append(checks, check)
	}
	// Whether the head contains the current target tip: an open pull request behind its target needs
	// integration. An unreadable comparison stays unknown.
	mergedAt := values.Member(value, "merged_at")
	upToDate := cstore.Null[bool]()
	if js.StrictEqual(values.Member(value, "state"), "open") && !jsjson.Truthy(mergedAt) {
		comparison, err := c.getOptional(ctx, connection, base+"/compare/"+baseSHA+"..."+headSHA, credential)
		if err == nil && comparison != nil {
			if behind, ok := values.Member(comparison, "behind_by").(float64); ok {
				upToDate = cstore.Of(behind == 0)
			}
		}
	}
	url, err := values.ProviderURL(values.Member(value, "html_url"))
	if err != nil {
		return nil, err
	}
	headRef, err := values.String(values.Member(head, "ref"))
	if err != nil {
		return nil, err
	}
	title, err := values.String(values.Member(value, "title"))
	if err != nil {
		return nil, err
	}
	diffs := make([]cstore.DiffFile, 0, len(files))
	for _, file := range files {
		diff, err := githubFile(file)
		if err != nil {
			return nil, err
		}
		diffs = append(diffs, diff)
	}
	labelValues, err := values.Objects(orElse(values.Member(value, "labels"), []any{}))
	if err != nil {
		return nil, err
	}
	labels := make([]string, 0, len(labelValues))
	for _, label := range labelValues {
		name, err := values.String(values.Member(label, "name"))
		if err != nil {
			return nil, err
		}
		labels = append(labels, name)
	}
	pull := &cstore.RemotePull{
		RemoteID:   id,
		URL:        url,
		Branch:     headRef,
		BaseBranch: targetRef,
		HeadSHA:    headSHA,
		BaseSHA:    baseSHA,
		State:      cstore.Open,
		UpToDate:   upToDate,
		Draft:      js.StrictEqual(values.Member(value, "draft"), true),
		Title:      title,
		Files:      diffs,
		Complete:   float64(len(files)) == values.JSNumber(values.Member(value, "changed_files")) && checkComplete,
		Labels:     labels,
		Checks:     checks,
		// NaN approvals compare false, as in JavaScript.
		ApprovalsSatisfied:  boolPtr(float64(approvals) >= requiredApprovals && !changesRequested),
		ProtectionSatisfied: boolPtr(protection != nil && satisfied),
		MergeQueued:         !values.IsNullish(values.Member(value, "auto_merge")),
	}
	if jsjson.Truthy(mergedAt) {
		pull.State = cstore.RemotePullStateMerged
	} else if js.StrictEqual(values.Member(value, "state"), "closed") {
		pull.State = cstore.RemotePullStateClosed
	}
	// An unmerged pull request names a test merge commit; only a merged one names what landed.
	if mergeCommit, ok := values.Member(value, "merge_commit_sha").(string); ok && jsjson.Truthy(mergedAt) && source.SHA.MatchString(mergeCommit) {
		pull.MergeCommitSHA = &mergeCommit
	}
	if protection != nil && requiredApprovals == math.Trunc(requiredApprovals) && !math.IsInf(requiredApprovals, 0) {
		pull.RequiredApprovals = cstore.Of(requiredApprovals)
	} else {
		pull.RequiredApprovals = cstore.Null[float64]()
	}
	if mergeable := values.Member(value, "mergeable"); mergeable != nil {
		pull.Conflict = boolPtr(!js.StrictEqual(mergeable, true))
	}
	if conversationErr == nil {
		comments, err := githubComments(reviews, conversation)
		if err != nil {
			return nil, err
		}
		pull.Comments = comments
	}
	return pull, nil
}

func githubFile(file any) (cstore.DiffFile, error) {
	filename, err := member(file, "filename")
	if err != nil {
		return cstore.DiffFile{}, err
	}
	path, err := values.String(filename)
	if err != nil {
		return cstore.DiffFile{}, err
	}
	diff := cstore.DiffFile{Path: path}
	if previous, _ := member(file, "previous_filename"); isString(previous) {
		s := previous.(string)
		diff.PreviousPath = &s
	}
	additions, _ := member(file, "additions")
	if diff.Additions, err = values.Number(additions); err != nil {
		return cstore.DiffFile{}, err
	}
	deletions, _ := member(file, "deletions")
	if diff.Deletions, err = values.Number(deletions); err != nil {
		return cstore.DiffFile{}, err
	}
	patch, _ := member(file, "patch")
	if s, ok := patch.(string); ok {
		diff.Patch = &s
	}
	status, _ := member(file, "status")
	switch {
	case js.StrictEqual(status, "renamed"):
		diff.Kind = cstore.Renamed
	case !jsjson.Truthy(patch):
		diff.Kind = cstore.Binary
	case values.IsGeneratedPath(path):
		diff.Kind = cstore.Generated
	default:
		diff.Kind = cstore.PurpleText
	}
	return diff, nil
}

var hunkHeader = regexp.MustCompile(`^@@ -\d+(?:,\d+)? \+\d+(?:,\d+)? @@`)

var trainStates = []string{"idle", "fresh", "stale", "merging"}

func (c *Connector) gitlabPull(ctx context.Context, connection cstore.SourceConnection, credential source.Credential, id string) (*cstore.RemotePull, error) {
	base, err := c.path(connection)
	if err != nil {
		return nil, err
	}
	value, err := c.get(ctx, connection, base+"/merge_requests/"+id, credential, false)
	if err != nil {
		return nil, err
	}
	if value == nil {
		return nil, domain.NewError(domain.NotFound)
	}
	targetBranch, err := values.String(values.Member(value, "target_branch"))
	if err != nil {
		return nil, err
	}
	encodedTarget, err := js.EncodeURIComponent(targetBranch)
	if err != nil {
		return nil, err
	}
	branch, err := c.get(ctx, connection, base+"/repository/branches/"+encodedTarget, credential, false)
	if err != nil {
		return nil, err
	}
	if branch == nil {
		return nil, domain.NewError(domain.ProviderUnavailable)
	}
	headSHA, err := values.String(values.Member(value, "sha"))
	if err != nil {
		return nil, err
	}
	branchCommit, err := values.Child(branch, "commit")
	if err != nil {
		return nil, err
	}
	baseSHA, err := values.String(values.Member(branchCommit, "id"))
	if err != nil {
		return nil, err
	}
	diffs, err := c.pages(ctx, connection, base+"/merge_requests/"+id+"/diffs", credential)
	if err != nil {
		return nil, err
	}
	pipeline, err := values.Child(value, "head_pipeline")
	if err != nil {
		return nil, err
	}
	var jobs []any
	if pipelineID := values.Member(pipeline, "id"); jsjson.Truthy(pipelineID) {
		if jobs, err = c.pages(ctx, connection, base+"/pipelines/"+js.String(pipelineID)+"/jobs", credential); err != nil {
			return nil, err
		}
	}
	integrated := false
	pipelineSHA := values.Member(pipeline, "sha")
	if s, ok := pipelineSHA.(string); ok {
		commit, err := c.get(ctx, connection, base+"/repository/commits/"+s, credential, false)
		if err != nil {
			return nil, err
		}
		parents, ok := values.Member(commit, "parent_ids").([]any)
		integrated = ok && includes(parents, headSHA) && includes(parents, baseSHA)
	}
	approval, err := c.getOptional(ctx, connection, base+"/merge_requests/"+id+"/approvals", credential)
	if err != nil {
		return nil, err
	}
	train, err := c.getOptional(ctx, connection, base+"/merge_trains/merge_requests/"+id, credential)
	if err != nil {
		return nil, err
	}
	files := make([]cstore.DiffFile, 0, len(diffs))
	complete := true
	for _, diff := range diffs {
		file, err := gitlabFile(diff)
		if err != nil {
			return nil, err
		}
		files = append(files, file)
		tooLarge, _ := member(diff, "too_large")
		collapsed, _ := member(diff, "collapsed")
		if jsjson.Truthy(tooLarge) || jsjson.Truthy(collapsed) {
			complete = false
		}
	}
	url, err := values.ProviderURL(values.Member(value, "web_url"))
	if err != nil {
		return nil, err
	}
	sourceBranch, err := values.String(values.Member(value, "source_branch"))
	if err != nil {
		return nil, err
	}
	title, err := values.String(values.Member(value, "title"))
	if err != nil {
		return nil, err
	}
	labels, err := values.Strings(orElse(values.Member(value, "labels"), []any{}))
	if err != nil {
		return nil, err
	}
	checks := make([]cstore.CiCheck, 0, len(jobs))
	for _, job := range jobs {
		nameValue, err := member(job, "name")
		if err != nil {
			return nil, err
		}
		name, err := values.String(nameValue)
		if err != nil {
			return nil, err
		}
		check := cstore.CiCheck{Name: name, HeadSHA: headSHA, Status: cstore.CiCheckStatusPending}
		if integrated {
			check.BaseSHA = &baseSHA
		}
		status, _ := member(job, "status")
		switch {
		case js.StrictEqual(status, "success"):
			check.Status = cstore.CiCheckStatusPassed
		case js.StrictEqual(status, "failed"), js.StrictEqual(status, "canceled"):
			check.Status = cstore.CiCheckStatusFailed
		}
		if integrated {
			commit, err := childOf(job, "commit")
			if err != nil {
				return nil, err
			}
			check.Trusted = js.StrictEqual(values.Member(commit, "id"), pipelineSHA)
		}
		allowFailure, _ := member(job, "allow_failure")
		check.Enforced = js.StrictEqual(allowFailure, false)
		checks = append(checks, check)
	}
	state := values.Member(value, "state")
	pull := &cstore.RemotePull{
		RemoteID:   id,
		URL:        url,
		Branch:     sourceBranch,
		BaseBranch: targetBranch,
		HeadSHA:    headSHA,
		BaseSHA:    baseSHA,
		State:      cstore.Open,
		Draft: js.StrictEqual(values.Member(value, "draft"), true) ||
			strings.HasPrefix(js.String(values.Member(value, "title")), "Draft:"),
		Title:               title,
		Files:               files,
		Complete:            complete && !strings.HasSuffix(js.String(orElse(values.Member(value, "changes_count"), "")), "+"),
		Labels:              labels,
		Checks:              checks,
		ProtectionSatisfied: boolPtr(js.StrictEqual(values.Member(value, "detailed_merge_status"), "mergeable") && integrated),
		Conflict:            boolPtr(js.StrictEqual(values.Member(value, "has_conflicts"), true)),
		MergeQueued: js.StrictEqual(values.Member(value, "auto_merge_enabled"), true) ||
			js.StrictEqual(values.Member(value, "merge_when_pipeline_succeeds"), true) ||
			(train != nil && includesString(trainStates, js.String(values.Member(train, "status")))),
	}
	if js.StrictEqual(state, "merged") {
		pull.State = cstore.RemotePullStateMerged
	} else if js.StrictEqual(state, "closed") {
		pull.State = cstore.RemotePullStateClosed
	}
	if approval != nil {
		pull.ApprovalsSatisfied = boolPtr(values.JSNumber(values.Member(approval, "approvals_left")) == 0)
	}
	return pull, nil
}

func gitlabFile(diff any) (cstore.DiffFile, error) {
	text, err := member(diff, "diff")
	if err != nil {
		return cstore.DiffFile{}, err
	}
	var patch *string
	var lines []string
	if s, ok := text.(string); ok {
		patch = &s
		lines = strings.Split(s, "\n")
	}
	additions, deletions, inHunk := 0, 0, false
	for _, line := range lines {
		switch {
		case hunkHeader.MatchString(line):
			inHunk = true
		case strings.HasPrefix(line, "diff --git "):
			inHunk = false
		case inHunk && strings.HasPrefix(line, "+"):
			additions++
		case inHunk && strings.HasPrefix(line, "-"):
			deletions++
		}
	}
	newPath, _ := member(diff, "new_path")
	path, err := values.String(newPath)
	if err != nil {
		return cstore.DiffFile{}, err
	}
	file := cstore.DiffFile{Path: path, Additions: float64(additions), Deletions: float64(deletions), Patch: patch}
	renamed, _ := member(diff, "renamed_file")
	if jsjson.Truthy(renamed) {
		oldPath, _ := member(diff, "old_path")
		previous, err := values.String(oldPath)
		if err != nil {
			return cstore.DiffFile{}, err
		}
		file.PreviousPath = &previous
	}
	generated, _ := member(diff, "generated_file")
	tooLarge, _ := member(diff, "too_large")
	collapsed, _ := member(diff, "collapsed")
	switch {
	case jsjson.Truthy(renamed):
		file.Kind = cstore.Renamed
	case jsjson.Truthy(generated):
		file.Kind = cstore.Generated
	case patch == nil || *patch == "" || !inHunk || jsjson.Truthy(tooLarge) || jsjson.Truthy(collapsed):
		file.Kind = cstore.KindUnknown
	default:
		file.Kind = cstore.PurpleText
	}
	return file, nil
}

// passingConclusions are the conclusions of a completed GitHub check run that GitHub branch protection takes
// as a required check satisfied: success, and a job skipped by its condition or ending neutral. Every other
// conclusion (failure, cancelled, timed_out, action_required, stale, startup_failure, or one GitHub adds) fails.
var passingConclusions = []string{"success", "skipped", "neutral"}

// CheckRunStatus is how Milo reads a GitHub check run of status and conclusion as they were answered: pending
// until it completed, then passed or failed as branch protection judges its conclusion.
func CheckRunStatus(status, conclusion any) cstore.CiCheckStatus {
	if !js.StrictEqual(status, "completed") {
		return cstore.CiCheckStatusPending
	}
	if text, ok := conclusion.(string); ok && slices.Contains(passingConclusions, text) {
		return cstore.CiCheckStatusPassed
	}
	return cstore.CiCheckStatusFailed
}
