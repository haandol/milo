package forge

import (
	"context"
	"regexp"
	"slices"
	"strings"
	"sync"

	"github.com/haandol/milo/server/internal/connectors/git"
	"github.com/haandol/milo/server/internal/connectors/providerhttp"
	"github.com/haandol/milo/server/internal/connectors/source"
	"github.com/haandol/milo/server/internal/connectors/values"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/reviewtier"
	"github.com/haandol/milo/server/internal/js"
	"github.com/haandol/milo/server/internal/jsjson"
)

// write sends one mutating request with authorize rechecked right before it is sent.
func (c *Connector) write(ctx context.Context, connection cstore.SourceConnection, credential source.Credential, method, path string, body any, authorize source.Authorize) (any, error) {
	options := providerhttp.Options{Method: method, Body: body}
	if authorize != nil {
		options.BeforeSend = func(ctx context.Context) error { return authorize(ctx) }
	}
	return c.http.Request(ctx, connection.Origin, path, c.headers(connection, credential), options)
}

// Publish pushes the candidate onto its Milo branch and creates or updates its pull request. The base,
// repository identity and the expected pull request and head are rechecked first, and a mismatch is refused
// before anything is sent: an update goes only to the pull request Milo recorded, read by its id whatever
// other pull requests a person opened from the branch, and only while it is open at the expected head; a
// first pull request goes only onto a branch that shows none. Cloning and building the tree send nothing; the
// push and each pull request write authorize right before sending. A pull request whose head or draft state
// reads back otherwise is outcome_unknown.
func (c *Connector) Publish(ctx context.Context, connection cstore.SourceConnection, credential source.Credential, input source.PublishInput, authorize source.Authorize) (*cstore.RemotePull, error) {
	target := source.Target{SourceConnection: connection}
	current, err := c.Probe(ctx, target, credential)
	if err != nil {
		return nil, err
	}
	if current.RepositoryID != connection.RepositoryID || (current.Capabilities.Publish != nil && !*current.Capabilities.Publish) {
		return nil, domain.NewError(domain.ProviderDenied)
	}
	if current.BranchSHA != input.BaseSHA {
		return nil, domain.NewError(domain.Conflict)
	}
	var existing *cstore.RemotePull
	if input.ExpectedPull == nil {
		existing, err = c.FindPull(ctx, target, credential, input.Branch)
	} else {
		existing, err = c.Pull(ctx, target, credential, *input.ExpectedPull)
	}
	if err != nil {
		return nil, err
	}
	if existing != nil && (existing.State != cstore.Open || existing.Branch != input.Branch) {
		return nil, domain.NewError(domain.Conflict)
	}
	var existingHead *string
	if existing != nil {
		existingHead = &existing.HeadSHA
	}
	if !source.SameHead(existingHead, input.ExpectedHead) ||
		(input.ExpectedPull != nil && (existing == nil || existing.RemoteID != *input.ExpectedPull)) {
		return nil, domain.NewError(domain.Conflict)
	}
	head, err := c.git.Publish(ctx, connection, credential, git.PublishInput{
		Branch: input.Branch, BaseSHA: input.BaseSHA, ExpectedHead: input.ExpectedHead, Changes: input.Changes, TaskID: input.TaskID,
	}, authorize)
	if err != nil {
		return nil, err
	}
	gh := github(connection)
	base, err := c.path(connection)
	if err != nil {
		return nil, err
	}
	var body *jsjson.Object
	if gh {
		body = jsjson.Obj("title", input.Title, "body", input.Body, "head", input.Branch, "base", connection.Branch, "draft", input.Draft)
	} else {
		title := input.Title
		if input.Draft {
			title = "Draft: " + title
		}
		body = jsjson.Obj("title", title, "description", input.Body, "source_branch", input.Branch, "target_branch", connection.Branch)
	}
	collection := "merge_requests"
	if gh {
		collection = "pulls"
	}
	if err := authorize(ctx); err != nil {
		return nil, err
	}
	var id string
	if existing != nil {
		id = existing.RemoteID
		method := "PUT"
		if gh {
			method = "PATCH"
		}
		if _, err := c.write(ctx, connection, credential, method, base+"/"+collection+"/"+existing.RemoteID, body, authorize); err != nil {
			return nil, err
		}
		if gh && existing.Draft != input.Draft {
			if err := c.setDraft(ctx, connection, credential, base, existing.RemoteID, head, input.Draft, authorize); err != nil {
				return nil, err
			}
		}
	} else {
		response, err := c.write(ctx, connection, credential, "POST", base+"/"+collection, body, authorize)
		if err != nil {
			return nil, err
		}
		created, err := values.Object(response)
		if err != nil {
			return nil, err
		}
		id = js.String(values.Member(created, numberKey(connection)))
	}
	remote, err := c.Pull(ctx, target, credential, id)
	if err != nil {
		return nil, err
	}
	if remote.HeadSHA != head || remote.Draft != input.Draft {
		return nil, domain.NewError(domain.OutcomeUnknown)
	}
	return remote, nil
}

// setDraft converts a GitHub pull request to draft or marks it ready through GraphQL, once its head is still
// the one just pushed.
func (c *Connector) setDraft(ctx context.Context, connection cstore.SourceConnection, credential source.Credential, base, id, head string, draft bool, authorize source.Authorize) error {
	currentPull, err := c.get(ctx, connection, base+"/pulls/"+id, credential, false)
	if err != nil {
		return err
	}
	if currentPull == nil {
		return domain.NewError(domain.Conflict)
	}
	currentHead, err := values.Child(currentPull, "head")
	if err != nil {
		return err
	}
	currentSHA, err := values.String(values.Member(currentHead, "sha"))
	if err != nil {
		return err
	}
	if currentSHA != head {
		return domain.NewError(domain.Conflict)
	}
	mutation := "markPullRequestReadyForReview"
	if draft {
		mutation = "convertPullRequestToDraft"
	}
	if err := authorize(ctx); err != nil {
		return err
	}
	nodeID, err := values.String(values.Member(currentPull, "node_id"))
	if err != nil {
		return err
	}
	query := "mutation MiloDraft($id: ID!) { " + mutation + "(input: {pullRequestId: $id}) { pullRequest { id isDraft } } }"
	result, err := c.write(ctx, connection, credential, "POST", "/graphql",
		jsjson.Obj("query", query, "variables", jsjson.Obj("id", nodeID)), authorize)
	if err != nil {
		return err
	}
	if !jsjson.Truthy(result) {
		return domain.NewError(domain.OutcomeUnknown)
	}
	answer, err := values.Object(result)
	if err != nil {
		return err
	}
	if jsjson.Truthy(values.Member(answer, "errors")) {
		return domain.NewError(domain.OutcomeUnknown)
	}
	return nil
}

func requireGitHub(connection cstore.SourceConnection) error {
	if !github(connection) {
		return domain.NewError(domain.NotReady)
	}
	return nil
}

// SetTierLabel adds the label of tier when missing and removes every other Milo tier label; other labels are
// never touched. The head and target must still be the ones the tier was judged for.
func (c *Connector) SetTierLabel(ctx context.Context, connection cstore.SourceConnection, credential source.Credential, pull *cstore.RemotePull, tier *reviewtier.Tier, authorize source.Authorize) error {
	if err := requireGitHub(connection); err != nil {
		return err
	}
	current, err := c.Pull(ctx, source.Target{SourceConnection: connection}, credential, pull.RemoteID)
	if err != nil {
		return err
	}
	if current.HeadSHA != pull.HeadSHA || current.BaseSHA != pull.BaseSHA {
		return domain.NewError(domain.Conflict)
	}
	desired := ""
	if tier != nil {
		desired = reviewtier.TierLabelName(*tier)
	}
	base, err := c.path(connection)
	if err != nil {
		return err
	}
	if err := authorize(ctx); err != nil {
		return err
	}
	if desired != "" && !includesString(current.Labels, desired) {
		if _, err := c.write(ctx, connection, credential, "POST", base+"/issues/"+pull.RemoteID+"/labels",
			jsjson.Obj("labels", []any{desired}), authorize); err != nil {
			return err
		}
	}
	for _, label := range current.Labels {
		if !reviewtier.IsTierLabel(label) || label == desired {
			continue
		}
		encoded, err := js.EncodeURIComponent(label)
		if err != nil {
			return err
		}
		if _, err := c.write(ctx, connection, credential, "DELETE", base+"/issues/"+pull.RemoteID+"/labels/"+encoded, nil, authorize); err != nil {
			return err
		}
	}
	return nil
}

// UpsertTierComment updates the Milo tier comment commentID names in place, or posts it on the pull request,
// and answers its id.
func (c *Connector) UpsertTierComment(ctx context.Context, connection cstore.SourceConnection, credential source.Credential, pull *cstore.RemotePull, commentID *string, body string, authorize source.Authorize) (string, error) {
	if err := requireGitHub(connection); err != nil {
		return "", err
	}
	if !strings.Contains(body, reviewtier.TierCommentMarker) {
		return "", domain.NewError(domain.InvalidInput)
	}
	base, err := c.path(connection)
	if err != nil {
		return "", err
	}
	if commentID != nil && *commentID != "" {
		if !source.Digits.MatchString(*commentID) {
			return "", domain.NewError(domain.InvalidInput)
		}
		if err := authorize(ctx); err != nil {
			return "", err
		}
		if _, err := c.write(ctx, connection, credential, "PATCH", base+"/issues/comments/"+*commentID, jsjson.Obj("body", body), authorize); err != nil {
			return "", err
		}
		return *commentID, nil
	}
	if err := authorize(ctx); err != nil {
		return "", err
	}
	response, err := c.write(ctx, connection, credential, "POST", base+"/issues/"+pull.RemoteID+"/comments", jsjson.Obj("body", body), authorize)
	if err != nil {
		return "", err
	}
	created, err := values.Object(response)
	if err != nil {
		return "", err
	}
	id := values.Member(created, "id")
	if s, ok := id.(string); !(isNumber(id) || ok && source.Digits.MatchString(s)) {
		return "", domain.NewError(domain.OutcomeUnknown)
	}
	return js.String(id), nil
}

// ReviewState is the latest review per GitHub user (by numeric id), the pull request's commits with their
// GitHub author ids and emails, and the requested reviewers. Bot accounts are marked so they never count.
// GitHub lists at most 250 commits of a pull request; a longer history is incomplete.
func (c *Connector) ReviewState(ctx context.Context, connection cstore.SourceConnection, credential source.Credential, pull *cstore.RemotePull, _ []string) (*source.PullReviewState, error) {
	if err := requireGitHub(connection); err != nil {
		return nil, err
	}
	repository, err := c.path(connection)
	if err != nil {
		return nil, err
	}
	base := repository + "/pulls/" + pull.RemoteID
	// The four reads are sent together; the first to fail is the answer.
	var (
		value, requested *jsjson.Object
		reviews, commits []any
		mu               sync.Mutex
		first            error
		wait             sync.WaitGroup
	)
	fail := func(err error) {
		mu.Lock()
		defer mu.Unlock()
		if first == nil {
			first = err
		}
	}
	reads := []func() error{
		func() (err error) { value, err = c.get(ctx, connection, base, credential, false); return },
		func() (err error) { reviews, err = c.pages(ctx, connection, base+"/reviews", credential); return },
		func() (err error) { commits, err = c.pages(ctx, connection, base+"/commits", credential); return },
		func() (err error) {
			requested, err = c.get(ctx, connection, base+"/requested_reviewers", credential, false)
			return
		},
	}
	for _, read := range reads {
		wait.Add(1)
		go func() {
			defer wait.Done()
			if err := read(); err != nil {
				fail(err)
			}
		}()
	}
	wait.Wait()
	if first != nil {
		return nil, first
	}
	if value == nil || requested == nil {
		return nil, domain.NewError(domain.NotFound)
	}
	latest, err := latestReviews(reviews)
	if err != nil {
		return nil, err
	}
	head, err := values.Child(value, "head")
	if err != nil {
		return nil, err
	}
	headSHA, err := values.String(values.Member(head, "sha"))
	if err != nil {
		return nil, err
	}
	state := &source.PullReviewState{HeadSHA: headSHA, Reviews: []source.PullReview{}, Commits: []source.PullCommit{}, Requested: []string{}}
	for i, review := range latest.list() {
		item := source.PullReview{Identity: latest.keys[i], State: source.Dismissed}
		reviewState, _ := member(review, "state")
		switch {
		case js.StrictEqual(reviewState, "APPROVED"):
			item.State = source.Approved
		case js.StrictEqual(reviewState, "CHANGES_REQUESTED"):
			item.State = source.ChangesRequested
		}
		if commit, _ := member(review, "commit_id"); isString(commit) {
			s := commit.(string)
			item.SHA = &s
		}
		user, err := childOf(review, "user")
		if err != nil {
			return nil, err
		}
		item.Bot = js.StrictEqual(values.Member(user, "type"), "Bot")
		state.Reviews = append(state.Reviews, item)
	}
	for _, commit := range commits {
		entry, err := reviewCommit(commit)
		if err != nil {
			return nil, err
		}
		state.Commits = append(state.Commits, entry)
	}
	users, err := values.Objects(orElse(values.Member(requested, "users"), []any{}))
	if err != nil {
		return nil, err
	}
	for _, user := range users {
		state.Requested = append(state.Requested, js.String(values.Member(user, "id")))
	}
	state.Complete = float64(len(commits)) == values.JSNumber(values.Member(value, "commits")) && len(commits) < 250
	return state, nil
}

func reviewCommit(commit any) (source.PullCommit, error) {
	authorValue, err := member(commit, "author")
	if err != nil {
		return source.PullCommit{}, err
	}
	var author *jsjson.Object
	if jsjson.Truthy(authorValue) {
		switch authorValue.(type) {
		case *jsjson.Object, []any:
			if author, err = childOf(commit, "author"); err != nil {
				return source.PullCommit{}, err
			}
		}
	}
	details, err := childOf(commit, "commit")
	if err != nil {
		return source.PullCommit{}, err
	}
	authorDetails, err := values.Child(details, "author")
	if err != nil {
		return source.PullCommit{}, err
	}
	shaValue, _ := member(commit, "sha")
	sha, err := values.String(shaValue)
	if err != nil {
		return source.PullCommit{}, err
	}
	entry := source.PullCommit{SHA: sha}
	if author != nil {
		if id := values.Member(author, "id"); !isUndefined(id) {
			s := js.String(id)
			entry.AuthorIdentity = &s
		}
		entry.Bot = js.StrictEqual(values.Member(author, "type"), "Bot")
	}
	if email, ok := values.Member(authorDetails, "email").(string); ok {
		lowered := js.ToLowerCase(email)
		entry.AuthorEmail = &lowered
	}
	if parents, _ := member(commit, "parents"); isList(parents) {
		list, err := values.Objects(parents)
		if err != nil {
			return source.PullCommit{}, err
		}
		entry.Parents = []string{}
		for _, parent := range list {
			parentSHA, err := values.String(values.Member(parent, "sha"))
			if err != nil {
				return source.PullCommit{}, err
			}
			entry.Parents = append(entry.Parents, parentSHA)
		}
	}
	return entry, nil
}

func isUndefined(value any) bool {
	_, ok := value.(jsjson.Undefined)
	return ok
}

// RequestReview asks the GitHub reviewers by login for review on the checked head of an open pull request.
// GitHub has no Milo-owned approval rule to clear, so a request needing no approval asks nobody.
func (c *Connector) RequestReview(ctx context.Context, connection cstore.SourceConnection, credential source.Credential, pull *cstore.RemotePull, request source.ReviewRequest, authorize source.Authorize) error {
	if err := requireGitHub(connection); err != nil {
		return err
	}
	if len(request.Reviewers) < request.Required {
		return domain.NewError(domain.InvalidInput)
	}
	if request.Required == 0 {
		return nil
	}
	current, err := c.Pull(ctx, source.Target{SourceConnection: connection}, credential, pull.RemoteID)
	if err != nil {
		return err
	}
	if current.HeadSHA != pull.HeadSHA || current.State != cstore.Open {
		return domain.NewError(domain.Conflict)
	}
	base, err := c.path(connection)
	if err != nil {
		return err
	}
	if err := authorize(ctx); err != nil {
		return err
	}
	logins := make([]any, 0, len(request.Reviewers))
	for _, reviewer := range request.Reviewers {
		logins = append(logins, reviewer.DisplayName)
	}
	_, err = c.write(ctx, connection, credential, "POST", base+"/pulls/"+pull.RemoteID+"/requested_reviewers", jsjson.Obj("reviewers", logins), authorize)
	return err
}

// WithdrawReview removes only the reviewers Milo asked for (identities) that are still requested; a person's
// own request stays.
func (c *Connector) WithdrawReview(ctx context.Context, connection cstore.SourceConnection, credential source.Credential, pull *cstore.RemotePull, identities []string, authorize source.Authorize) error {
	if err := requireGitHub(connection); err != nil {
		return err
	}
	current, err := c.Pull(ctx, source.Target{SourceConnection: connection}, credential, pull.RemoteID)
	if err != nil {
		return err
	}
	if current.HeadSHA != pull.HeadSHA || current.State != cstore.Open {
		return domain.NewError(domain.Conflict)
	}
	base, err := c.path(connection)
	if err != nil {
		return err
	}
	path := base + "/pulls/" + pull.RemoteID + "/requested_reviewers"
	requested, err := c.get(ctx, connection, path, credential, false)
	if err != nil {
		return err
	}
	if requested == nil {
		return domain.NewError(domain.NotFound)
	}
	users, err := values.Objects(orElse(values.Member(requested, "users"), []any{}))
	if err != nil {
		return err
	}
	var logins []any
	for _, user := range users {
		if !includesString(identities, js.String(values.Member(user, "id"))) {
			continue
		}
		login, err := values.String(values.Member(user, "login"))
		if err != nil {
			return err
		}
		logins = append(logins, login)
	}
	if len(logins) == 0 {
		return nil
	}
	if err := authorize(ctx); err != nil {
		return err
	}
	_, err = c.write(ctx, connection, credential, "DELETE", path, jsjson.Obj("reviewers", logins), authorize)
	return err
}

// TierComment is the Milo tier comment: only a comment carrying the marker that the connection's own account
// wrote is Milo's, since anyone can paste the marker.
func (c *Connector) TierComment(ctx context.Context, connection cstore.SourceConnection, credential source.Credential, pull *cstore.RemotePull) (*source.TierComment, error) {
	if err := requireGitHub(connection); err != nil {
		return nil, err
	}
	viewer, err := c.get(ctx, connection, "/user", credential, false)
	if err != nil {
		return nil, err
	}
	viewerID := values.Member(viewer, "id")
	if viewer == nil || !(isNumber(viewerID) || isString(viewerID)) {
		return nil, domain.NewError(domain.ProviderUnavailable)
	}
	base, err := c.path(connection)
	if err != nil {
		return nil, err
	}
	comments, err := c.pages(ctx, connection, base+"/issues/"+pull.RemoteID+"/comments", credential)
	if err != nil {
		return nil, err
	}
	for _, item := range comments {
		body, err := member(item, "body")
		if err != nil {
			return nil, err
		}
		text, ok := body.(string)
		if !ok || !strings.Contains(text, reviewtier.TierCommentMarker) {
			continue
		}
		user, err := childOf(item, "user")
		if err != nil {
			return nil, err
		}
		if js.String(values.Member(user, "id")) == js.String(viewerID) {
			id, _ := member(item, "id")
			return &source.TierComment{ID: js.String(id), Body: text}, nil
		}
	}
	return nil, nil
}

// Merge squash-merges the checked GitHub head, or puts the GitLab merge request on its merge train, once
// every observed condition still holds: the same repository, target tip, head and target branch, protection
// and approvals satisfied, no fewer approvals required than pull states, no conflict, open, not queued, not a
// draft (otherwise conflict), and every required external check passed for exactly the head and target
// (otherwise not_ready).
func (c *Connector) Merge(ctx context.Context, connection cstore.SourceConnection, credential source.Credential, pull *cstore.RemotePull, requiredCI []string, authorize source.Authorize) error {
	if pull.BaseBranch != connection.Branch {
		return domain.NewError(domain.Conflict)
	}
	target := source.Target{SourceConnection: connection}
	probe, err := c.Probe(ctx, target, credential)
	if err != nil {
		return err
	}
	if probe.RepositoryID != connection.RepositoryID {
		return domain.NewError(domain.Conflict)
	}
	current, err := c.Pull(ctx, target, credential, pull.RemoteID)
	if err != nil {
		return err
	}
	truthy := func(v *bool) bool { return v != nil && *v }
	if !(truthy(probe.Capabilities.Merge) && probe.BranchSHA == pull.BaseSHA && current.HeadSHA == pull.HeadSHA &&
		current.BaseSHA == pull.BaseSHA && current.BaseBranch == pull.BaseBranch && truthy(current.ProtectionSatisfied) &&
		truthy(current.ApprovalsSatisfied) && !truthy(current.Conflict) && current.State == cstore.Open &&
		!current.MergeQueued && !current.Draft) {
		return domain.NewError(domain.Conflict)
	}
	// The protection must still require the approvals the merge was decided on.
	if required, known := pull.RequiredApprovals.Get(); known {
		if now, readable := current.RequiredApprovals.Get(); !readable || now < required {
			return domain.NewError(domain.Conflict)
		}
	}
	if !domain.ExternalChecksPassed(requiredCI, current) {
		return domain.NewError(domain.NotReady)
	}
	base, err := c.path(connection)
	if err != nil {
		return err
	}
	if err := authorize(ctx); err != nil {
		return err
	}
	if github(connection) {
		_, err = c.write(ctx, connection, credential, "PUT", base+"/pulls/"+pull.RemoteID+"/merge",
			jsjson.Obj("sha", pull.HeadSHA, "merge_method", "squash"), authorize)
	} else {
		_, err = c.write(ctx, connection, credential, "POST", base+"/merge_trains/merge_requests/"+pull.RemoteID,
			jsjson.Obj("sha", pull.HeadSHA, "auto_merge", true), authorize)
	}
	return err
}

// failedCheckRuns is the head's check runs among names whose conclusion fails a required check: any conclusion
// other than the passing ones (failure, cancelled, timed_out and the rest), the same reading as CheckRunStatus.
func (c *Connector) failedCheckRuns(ctx context.Context, connection cstore.SourceConnection, credential source.Credential, pull *cstore.RemotePull, names []string) ([]*jsjson.Object, error) {
	base, err := c.path(connection)
	if err != nil {
		return nil, err
	}
	response, err := c.http.Request(ctx, connection.Origin, base+"/commits/"+pull.HeadSHA+"/check-runs?per_page=100",
		c.headers(connection, credential), providerhttp.Options{})
	if err != nil {
		return nil, err
	}
	listed, err := values.Object(response)
	if err != nil {
		return nil, err
	}
	runs, err := values.Objects(values.Member(listed, "check_runs"))
	if err != nil {
		return nil, err
	}
	var failed []*jsjson.Object
	for _, entry := range runs {
		name, err := values.String(values.Member(entry, "name"))
		if err != nil {
			return nil, err
		}
		conclusion, concluded := values.Member(entry, "conclusion").(string)
		if includesString(names, name) && concluded && conclusion != "" && !slices.Contains(passingConclusions, conclusion) {
			failed = append(failed, entry)
		}
	}
	return failed, nil
}

var sha1Head = regexp.MustCompile(`^[a-f0-9]{40}$`)

var actionsRun = regexp.MustCompile(`/actions/runs/(\d+)(?:/|$)`)

// RerunChecks re-runs the failed jobs of the GitHub Actions runs behind the named failed check runs of the
// head, authorizing each, and answers their names. Checks from other apps cannot be re-run by Milo and are
// left alone.
func (c *Connector) RerunChecks(ctx context.Context, connection cstore.SourceConnection, credential source.Credential, pull *cstore.RemotePull, names []string, authorize source.Authorize) ([]string, error) {
	if !github(connection) || !sha1Head.MatchString(pull.HeadSHA) {
		return nil, domain.NewError(domain.NotReady)
	}
	base, err := c.path(connection)
	if err != nil {
		return nil, err
	}
	failed, err := c.failedCheckRuns(ctx, connection, credential, pull, names)
	if err != nil {
		return nil, err
	}
	runs := newOrdered[string]()
	for _, entry := range failed {
		app, err := values.Child(entry, "app")
		if err != nil {
			return nil, err
		}
		if !js.StrictEqual(values.Member(app, "slug"), "github-actions") {
			continue
		}
		if match := actionsRun.FindStringSubmatch(js.String(orElse(values.Member(entry, "details_url"), ""))); match != nil {
			name, err := values.String(values.Member(entry, "name"))
			if err != nil {
				return nil, err
			}
			runs.set(match[1], name)
		}
	}
	rerun := []string{}
	for i, name := range runs.list() {
		if err := authorize(ctx); err != nil {
			return nil, err
		}
		if _, err := c.write(ctx, connection, credential, "POST", base+"/actions/runs/"+runs.keys[i]+"/rerun-failed-jobs", jsjson.NewObject(), nil); err != nil {
			return nil, err
		}
		rerun = append(rerun, name)
	}
	return rerun, nil
}

// CIFailures is the failure text GitHub keeps for the named failed check runs of the head: the check run's
// output title, summary and text, then up to 20 failure annotations. It is provider and repository output,
// returned as read; the control service redacts and bounds it before anyone sees it.
func (c *Connector) CIFailures(ctx context.Context, connection cstore.SourceConnection, credential source.Credential, pull *cstore.RemotePull, names []string) ([]source.CIFailure, error) {
	failures := []source.CIFailure{}
	if !github(connection) || !sha1Head.MatchString(pull.HeadSHA) {
		return failures, nil
	}
	base, err := c.path(connection)
	if err != nil {
		return nil, err
	}
	failed, err := c.failedCheckRuns(ctx, connection, credential, pull, names)
	if err != nil {
		return nil, err
	}
	for _, entry := range failed {
		name, err := values.String(values.Member(entry, "name"))
		if err != nil {
			return nil, err
		}
		output, err := values.Child(entry, "output")
		if err != nil {
			return nil, err
		}
		var parts []string
		for _, key := range []string{"title", "summary", "text"} {
			if part, ok := values.Member(output, key).(string); ok && part != "" {
				parts = append(parts, part)
			}
		}
		id, hasID := values.Member(entry, "id").(float64)
		count, hasCount := values.Member(output, "annotations_count").(float64)
		if hasID && hasCount && count > 0 {
			response, err := c.http.Request(ctx, connection.Origin, base+"/check-runs/"+jsjson.FormatNumber(id)+"/annotations?per_page=20",
				c.headers(connection, credential), providerhttp.Options{})
			if err != nil {
				return nil, err
			}
			annotations, err := values.Objects(response)
			if err != nil {
				return nil, err
			}
			if len(annotations) > 20 {
				annotations = annotations[:20]
			}
			for _, annotation := range annotations {
				if !js.StrictEqual(values.Member(annotation, "annotation_level"), "failure") {
					continue
				}
				path, err := values.String(values.Member(annotation, "path"))
				if err != nil {
					return nil, err
				}
				message, err := values.String(values.Member(annotation, "message"))
				if err != nil {
					return nil, err
				}
				parts = append(parts, path+":"+js.String(orElse(values.Member(annotation, "start_line"), ""))+" "+message)
			}
		}
		failures = append(failures, source.CIFailure{Name: name, Text: strings.Join(parts, "\n")})
	}
	return failures, nil
}

// CancelMerge takes a queued GitLab merge request off its automatic merge; GitHub has nothing to cancel.
func (c *Connector) CancelMerge(ctx context.Context, connection cstore.SourceConnection, credential source.Credential, pull *cstore.RemotePull, authorize source.Authorize) error {
	if connection.Provider != cstore.Gitlab || !pull.MergeQueued {
		return nil
	}
	base, err := c.path(connection)
	if err != nil {
		return err
	}
	if err := authorize(ctx); err != nil {
		return err
	}
	_, err = c.write(ctx, connection, credential, "POST", base+"/merge_requests/"+pull.RemoteID+"/cancel_merge_when_pipeline_succeeds", nil, authorize)
	return err
}

var _ source.Closer = (*Connector)(nil)

// ClosePull closes the open pull request (GitHub) or merge request (GitLab) without merging it, then deletes
// its source branch while the branch still points at the pull request's head. A closed one stays closed, a
// merged one is refused with conflict before anything is sent, and a branch that moved or is gone is left as it
// is. It answers whether the branch is gone.
func (c *Connector) ClosePull(ctx context.Context, connection cstore.SourceConnection, credential source.Credential, pull *cstore.RemotePull, authorize source.Authorize) (bool, error) {
	current, err := c.Pull(ctx, source.Target{SourceConnection: connection}, credential, pull.RemoteID)
	if err != nil {
		return false, err
	}
	if current.State == cstore.RemotePullStateMerged {
		return false, domain.NewError(domain.Conflict)
	}
	base, err := c.path(connection)
	if err != nil {
		return false, err
	}
	if current.State == cstore.Open {
		if github(connection) {
			_, err = c.write(ctx, connection, credential, "PATCH", base+"/pulls/"+pull.RemoteID, jsjson.Obj("state", "closed"), authorize)
		} else {
			_, err = c.write(ctx, connection, credential, "PUT", base+"/merge_requests/"+pull.RemoteID, jsjson.Obj("state_event", "close"), authorize)
		}
		if err != nil {
			return false, err
		}
	}
	head, err := c.ReadBranch(ctx, connection, credential, current.Branch)
	if err != nil {
		return false, err
	}
	if head == nil {
		return true, nil
	}
	if *head != pull.HeadSHA {
		return false, nil
	}
	var path string
	if github(connection) {
		e := &encoder{}
		parts := strings.Split(current.Branch, "/")
		for i, part := range parts {
			parts[i] = e.enc(part)
		}
		if e.err != nil {
			return false, e.err
		}
		path = base + "/git/refs/heads/" + strings.Join(parts, "/")
	} else {
		encoded, err := js.EncodeURIComponent(current.Branch)
		if err != nil {
			return false, err
		}
		path = base + "/repository/branches/" + encoded
	}
	if _, err := c.write(ctx, connection, credential, "DELETE", path, nil, authorize); err != nil {
		return false, err
	}
	return true, nil
}
