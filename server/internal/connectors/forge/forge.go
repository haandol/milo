// Package forge is the source connector for GitHub and GitLab over their REST APIs, with Git for snapshots
// and pushes. It establishes each capability from the provider's own answers, reads pull requests (merge
// requests) with their files, checks, approvals and comments, and writes only after Milo's authority is
// rechecked right before each request. A provider's text never leaves as a failure; only fixed categories.
package forge

import (
	"context"
	"errors"
	"math"
	"net/http"
	"regexp"
	"slices"
	"strings"

	"github.com/haandol/milo/server/internal/connectors/git"
	"github.com/haandol/milo/server/internal/connectors/providerhttp"
	"github.com/haandol/milo/server/internal/connectors/source"
	"github.com/haandol/milo/server/internal/connectors/values"
	"github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/js"
	"github.com/haandol/milo/server/internal/jsjson"
)

// Connector reads and writes GitHub and GitLab repositories.
type Connector struct {
	http *providerhttp.Client
	git  *git.Repository
}

var _ source.Port = (*Connector)(nil)

// New returns a connector sending provider requests through client and Git operations through repository.
func New(client *providerhttp.Client, repository *git.Repository) *Connector {
	return &Connector{http: client, git: repository}
}

func github(connection cstore.SourceConnection) bool {
	return connection.Provider == cstore.ProviderGithub
}

func (c *Connector) headers(connection cstore.SourceConnection, credential source.Credential) map[string]string {
	if github(connection) {
		return map[string]string{"authorization": "Bearer " + credential.Token, "x-github-api-version": "2022-11-28"}
	}
	return map[string]string{"private-token": credential.Token}
}

// path is the repository's API path: /repos/<owner>/<name> on GitHub, /api/v4/projects/<encoded path> on
// GitLab.
func (c *Connector) path(connection cstore.SourceConnection) (string, error) {
	if github(connection) {
		e := &encoder{}
		parts := strings.Split(connection.Repository, "/")
		for i, part := range parts {
			parts[i] = e.enc(part)
		}
		return "/repos/" + strings.Join(parts, "/"), e.err
	}
	encoded, err := js.EncodeURIComponent(connection.Repository)
	return "/api/v4/projects/" + encoded, err
}

// get reads an object; nil for no answer (or a 404 when missing).
func (c *Connector) get(ctx context.Context, connection cstore.SourceConnection, path string, credential source.Credential, missing bool) (*jsjson.Object, error) {
	value, err := c.http.Request(ctx, connection.Origin, path, c.headers(connection, credential), providerhttp.Options{Missing: missing})
	if err != nil || value == nil {
		return nil, err
	}
	return values.Object(value)
}

// getOptional reads optional metadata: missing or inaccessible metadata is nil (unknown); other failures
// still propagate.
func (c *Connector) getOptional(ctx context.Context, connection cstore.SourceConnection, path string, credential source.Credential) (*jsjson.Object, error) {
	value, err := c.get(ctx, connection, path, credential, true)
	if err != nil {
		var public *domain.Error
		if errors.As(err, &public) && public.Code == domain.ProviderDenied {
			return nil, nil
		}
		return nil, err
	}
	return value, nil
}

func (c *Connector) pages(ctx context.Context, connection cstore.SourceConnection, path string, credential source.Credential) ([]any, error) {
	return c.http.Pages(ctx, connection.Origin, path, c.headers(connection, credential))
}

func isCode(err error, code domain.Code) bool {
	var public *domain.Error
	return errors.As(err, &public) && public.Code == code
}

func boolPtr(v bool) *bool { return &v }

const (
	reasonMerge  = "현재 대상 브랜치의 보호 검사와 조건부 병합 보장을 확인해야 합니다."
	reasonToken  = "현재 토큰의 PR 쓰기 범위가 없거나 조회로 확인되지 않아 자동 머지를 활성화하지 않습니다."
	reasonReview = "리뷰어 요청에 필요한 PR 쓰기 권한을 확인하지 못했습니다."
)

// Probe establishes each capability of a GitHub or GitLab connection from the provider's own answers: read
// from the repository and branch, publish from the repository write permission together with the token's
// write scope (unknown when the scope cannot be read, never granted from the role alone), CI reading from
// listing the branch head's checks, review requests and approvals from the write permission, and
// conditional merge from the branch protection. A capability the answers do not establish stays unknown or
// refused. A missing branch is not_ready.
func (c *Connector) Probe(ctx context.Context, target source.Target, credential source.Credential) (*source.ProbeResult, error) {
	connection := target.SourceConnection
	if _, err := c.http.ValidateOrigin(connection.Origin); err != nil {
		return nil, err
	}
	if strings.Contains(connection.Repository, "..") || strings.Contains(connection.Repository, "?") || strings.Contains(connection.Repository, "#") {
		return nil, domain.NewError(domain.InvalidInput)
	}
	base, err := c.path(connection)
	if err != nil {
		return nil, err
	}
	gh := github(connection)
	var tokenScopes []string
	scopesKnown := false
	repoValue, err := c.http.Request(ctx, connection.Origin, base, c.headers(connection, credential), providerhttp.Options{
		OnHeaders: func(headers http.Header) {
			if list := headers.Values("x-oauth-scopes"); len(list) > 0 {
				scopesKnown = true
				tokenScopes = nil
				for _, scope := range strings.Split(strings.Join(list, ", "), ",") {
					tokenScopes = append(tokenScopes, jsjson.Trim(scope))
				}
			}
		},
	})
	if err != nil {
		return nil, err
	}
	var repo *jsjson.Object
	if repoValue != nil {
		if repo, err = values.Object(repoValue); err != nil {
			return nil, err
		}
	}
	if repo == nil {
		return nil, domain.NewError(domain.ProviderUnavailable)
	}
	e := &encoder{}
	branchPath := base + "/repository/branches/" + e.enc(connection.Branch)
	protectionPath := base + "/protected_branches/" + e.enc(connection.Branch)
	if gh {
		branchPath = base + "/branches/" + e.enc(connection.Branch)
		protectionPath = base + "/branches/" + e.enc(connection.Branch) + "/protection"
	}
	if e.err != nil {
		return nil, e.err
	}
	// A repository without the branch, such as one with no commit yet, is not ready; it is not a provider outage.
	branch, err := c.get(ctx, connection, branchPath, credential, true)
	if err != nil {
		return nil, err
	}
	if branch == nil {
		return nil, domain.NewError(domain.NotReady)
	}
	protection, err := c.getOptional(ctx, connection, protectionPath, credential)
	if err != nil {
		return nil, err
	}
	permissions, err := values.Child(repo, "permissions")
	if err != nil {
		return nil, err
	}
	project, err := values.Child(permissions, "project_access")
	if err != nil {
		return nil, err
	}
	group, err := values.Child(permissions, "group_access")
	if err != nil {
		return nil, err
	}
	level := jsMax(values.JSNumber(orElse(values.Member(project, "access_level"), 0.0)),
		values.JSNumber(orElse(values.Member(group, "access_level"), 0.0)))
	if !gh {
		// Unavailable token introspection remains unknown; it never grants automatic merge.
		if token, err := c.get(ctx, connection, "/api/v4/personal_access_tokens/self", credential, true); err == nil && token != nil {
			if scopes, ok := token.Get("scopes"); ok && isList(scopes) {
				if parsed, err := values.Strings(scopes); err == nil {
					tokenScopes, scopesKnown = parsed, true
				}
			}
		}
	}
	repositoryWrite := level >= 30
	if gh {
		repositoryWrite = js.StrictEqual(values.Member(permissions, "push"), true)
	}
	var tokenWrite *bool
	if scopesKnown {
		if gh {
			tokenWrite = boolPtr(slices.Contains(tokenScopes, "repo") ||
				(js.StrictEqual(values.Member(repo, "private"), false) && slices.Contains(tokenScopes, "public_repo")))
		} else {
			tokenWrite = boolPtr(slices.Contains(tokenScopes, "api"))
		}
	}
	canPublish := boolPtr(false)
	if repositoryWrite {
		canPublish = tokenWrite
	}
	commit, err := values.Child(branch, "commit")
	if err != nil {
		return nil, err
	}
	shaKey := "id"
	if gh {
		shaKey = "sha"
	}
	branchSHA, err := values.String(values.Member(commit, shaKey))
	if err != nil {
		return nil, err
	}
	if !source.SHA.MatchString(branchSHA) {
		return nil, domain.NewError(domain.ProviderUnavailable)
	}
	canReadChecks := c.checksReadable(ctx, connection, credential, base, branchSHA)
	enforcedChecks, statusProtection, err := enforced(protection, gh)
	if err != nil {
		return nil, err
	}
	reviewProtection, err := values.Child(orEmpty(protection), "required_pull_request_reviews")
	if err != nil {
		return nil, err
	}
	reviewFresh := values.JSNumber(orElse(values.Member(reviewProtection, "required_approving_review_count"), 0.0)) == 0 ||
		js.StrictEqual(values.Member(reviewProtection, "dismiss_stale_reviews"), true)
	strict := gh && protection != nil && js.StrictEqual(values.Member(statusProtection, "strict"), true)
	if strict {
		admins, err := values.Child(protection, "enforce_admins")
		if err != nil {
			return nil, err
		}
		strict = js.StrictEqual(values.Member(admins, "enabled"), true) && len(enforcedChecks) > 0 && reviewFresh
	}
	bypassEmpty := true
	if protection != nil {
		reviews, err := values.Child(protection, "required_pull_request_reviews")
		if err != nil {
			return nil, err
		}
		if bypass := values.Member(reviews, "bypass_pull_request_allowances"); jsjson.Truthy(bypass) {
			allowances, err := values.Object(bypass)
			if err != nil {
				return nil, err
			}
			for _, key := range allowances.Keys() {
				entries, _ := allowances.Get(key)
				if list, ok := entries.([]any); !ok || len(list) != 0 {
					bypassEmpty = false
					break
				}
			}
		}
	}
	var mergeLevels []*jsjson.Object
	if protection != nil {
		if list := values.Member(protection, "merge_access_levels"); isList(list) {
			if mergeLevels, err = values.Objects(list); err != nil {
				return nil, err
			}
		}
	}
	allowedMerge := false
	for _, rule := range mergeLevels {
		access := values.JSNumber(values.Member(rule, "access_level"))
		if access > 0 && level >= access && !jsjson.Truthy(values.Member(rule, "user_id")) && !jsjson.Truthy(values.Member(rule, "group_id")) {
			allowedMerge = true
			break
		}
	}
	train := !gh &&
		js.StrictEqual(values.Member(repo, "merge_trains_enabled"), true) &&
		js.StrictEqual(values.Member(repo, "merge_pipelines_enabled"), true) &&
		js.StrictEqual(values.Member(repo, "only_allow_merge_if_pipeline_succeeds"), true) &&
		!js.StrictEqual(values.Member(repo, "allow_merge_on_skipped_pipeline"), true) &&
		level >= 40 && allowedMerge && protection != nil
	review := cstore.Of(false)
	if gh {
		review = nullable(canPublish)
	}
	merge := canReadChecks != nil && *canReadChecks && canPublish != nil && *canPublish && ((strict && bypassEmpty) || train)
	capabilities := cstore.Capabilities{
		Read:    boolPtr(true),
		Publish: canPublish,
		Checks:  canReadChecks,
		// Requesting reviewers needs pull-request write; reading approvals needs only repository read.
		Review:  review,
		Merge:   boolPtr(merge),
		Reasons: []string{},
	}
	if strict && bypassEmpty {
		strategy := cstore.ProtectedHead
		capabilities.MergeStrategy = &strategy
	} else if train {
		strategy := cstore.MergeTrain
		capabilities.MergeStrategy = &strategy
	}
	if !merge {
		capabilities.Reasons = append(capabilities.Reasons, reasonMerge)
	}
	if tokenWrite == nil || !*tokenWrite {
		capabilities.Reasons = append(capabilities.Reasons, reasonToken)
	}
	if value, ok := review.Get(); !ok || !value {
		capabilities.Reasons = append(capabilities.Reasons, reasonReview)
	}
	identifier, err := values.ProviderIdentifier(values.Member(repo, "id"))
	if err != nil {
		return nil, err
	}
	nameKey, cloneKey := "path_with_namespace", "http_url_to_repo"
	if gh {
		nameKey, cloneKey = "full_name", "clone_url"
	}
	repository, err := values.String(values.Member(repo, nameKey))
	if err != nil {
		return nil, err
	}
	cloneURL, err := values.String(values.Member(repo, cloneKey))
	if err != nil {
		return nil, err
	}
	originURL, _ := values.ParseWebURL(connection.Origin)
	return &source.ProbeResult{
		RepositoryID:   string(connection.Provider) + ":" + values.Origin(originURL) + ":" + identifier,
		Repository:     repository,
		BranchSHA:      branchSHA,
		CloneURL:       cloneURL,
		Capabilities:   capabilities,
		EnforcedChecks: enforcedChecks,
	}, nil
}

// checksReadable lists one check of the branch head: readable when the provider answers a list, refused when
// it denies the request, unknown otherwise.
func (c *Connector) checksReadable(ctx context.Context, connection cstore.SourceConnection, credential source.Credential, base, branchSHA string) *bool {
	path := base + "/commits/" + branchSHA + "/check-runs?per_page=1"
	if !github(connection) {
		branch, err := js.EncodeURIComponent(connection.Branch)
		if err != nil {
			return nil
		}
		path = base + "/pipelines?ref=" + branch + "&per_page=1"
	}
	response, err := c.http.Request(ctx, connection.Origin, path, c.headers(connection, credential), providerhttp.Options{})
	if err != nil {
		if isCode(err, domain.ProviderDenied) {
			return boolPtr(false)
		}
		return nil
	}
	if !github(connection) {
		return boolPtr(isList(response))
	}
	listed, err := values.Object(response)
	if err != nil {
		return nil
	}
	return boolPtr(isList(values.Member(listed, "check_runs")))
}

// enforced is the distinct required status check names of a GitHub branch protection, its contexts first.
func enforced(protection *jsjson.Object, gh bool) ([]string, *jsjson.Object, error) {
	statusProtection, err := values.Child(orEmpty(protection), "required_status_checks")
	if err != nil {
		return nil, nil, err
	}
	names := []string{}
	if !gh {
		return names, statusProtection, nil
	}
	var all []string
	if contexts := values.Member(statusProtection, "contexts"); isList(contexts) {
		parsed, err := values.Strings(contexts)
		if err != nil {
			return nil, nil, err
		}
		all = append(all, parsed...)
	}
	if checks := values.Member(statusProtection, "checks"); isList(checks) {
		list, err := values.Objects(checks)
		if err != nil {
			return nil, nil, err
		}
		for _, check := range list {
			name, err := values.String(values.Member(check, "context"))
			if err != nil {
				return nil, nil, err
			}
			all = append(all, name)
		}
	}
	for _, name := range all {
		if !slices.Contains(names, name) {
			names = append(names, name)
		}
	}
	return names, statusProtection, nil
}

func orEmpty(o *jsjson.Object) *jsjson.Object {
	if o == nil {
		return jsjson.NewObject()
	}
	return o
}

func nullable(v *bool) cstore.Nullable[bool] {
	if v == nil {
		return cstore.Null[bool]()
	}
	return cstore.Of(*v)
}

// jsMax is Math.max of two numbers: NaN when either is.
func jsMax(a, b float64) float64 {
	if math.IsNaN(a) || math.IsNaN(b) {
		return math.NaN()
	}
	return math.Max(a, b)
}

// Snapshot is the commit's files read from a clone.
func (c *Connector) Snapshot(ctx context.Context, connection cstore.SourceConnection, credential source.Credential, sha string) (*runtime.RuntimeSnapshot, error) {
	return c.git.Snapshot(ctx, connection, credential, sha)
}

// ReadBranch is the commit the branch points to, from the provider's branch read; nil when it answers no
// such branch.
func (c *Connector) ReadBranch(ctx context.Context, connection cstore.SourceConnection, credential source.Credential, branch string) (*string, error) {
	base, err := c.path(connection)
	if err != nil {
		return nil, err
	}
	encoded, err := js.EncodeURIComponent(branch)
	if err != nil {
		return nil, err
	}
	gh := github(connection)
	path, key := base+"/repository/branches/"+encoded, "id"
	if gh {
		path, key = base+"/branches/"+encoded, "sha"
	}
	value, err := c.get(ctx, connection, path, credential, true)
	if err != nil || value == nil {
		return nil, err
	}
	commit, err := values.Child(value, "commit")
	if err != nil {
		return nil, err
	}
	sha, err := values.String(values.Member(commit, key))
	if err != nil {
		return nil, err
	}
	if !source.SHA.MatchString(sha) {
		return nil, domain.NewError(domain.ProviderUnavailable)
	}
	return &sha, nil
}

// ContainsCommit is whether commit is version or in its history, from GitHub's comparison of the two:
// version is then ahead of or identical to commit. A commit GitHub does not know, or another comparison
// status, is unknown; GitLab history is not read.
func (c *Connector) ContainsCommit(ctx context.Context, connection cstore.SourceConnection, credential source.Credential, version, commit string) (*bool, error) {
	if !source.SHA.MatchString(version) || !source.SHA.MatchString(commit) {
		return nil, domain.NewError(domain.InvalidInput)
	}
	if !github(connection) {
		return nil, nil
	}
	if version == commit {
		return boolPtr(true), nil
	}
	base, err := c.path(connection)
	if err != nil {
		return nil, err
	}
	comparison, err := c.get(ctx, connection, base+"/compare/"+commit+"..."+version+"?per_page=1", credential, true)
	if err != nil {
		return nil, err
	}
	switch status := values.Member(comparison, "status"); {
	case js.StrictEqual(status, "ahead"), js.StrictEqual(status, "identical"):
		return boolPtr(true), nil
	case js.StrictEqual(status, "behind"), js.StrictEqual(status, "diverged"):
		return boolPtr(false), nil
	}
	return nil, nil
}

// branchListPath lists the pull requests (merge requests) whose source is branch, open or finished.
func (c *Connector) branchListPath(connection cstore.SourceConnection, branch string) (string, error) {
	base, err := c.path(connection)
	if err != nil {
		return "", err
	}
	if github(connection) {
		owner := strings.Split(connection.Repository, "/")[0]
		head, err := js.EncodeURIComponent(owner + ":" + branch)
		return base + "/pulls?state=all&head=" + head, err
	}
	encoded, err := js.EncodeURIComponent(branch)
	return base + "/merge_requests?scope=all&source_branch=" + encoded, err
}

// fromBranch reports whether a listed pull request's source is branch.
func fromBranch(connection cstore.SourceConnection, item any, branch string) (bool, error) {
	if github(connection) {
		head, err := childOf(item, "head")
		if err != nil {
			return false, err
		}
		return js.StrictEqual(values.Member(head, "ref"), branch), nil
	}
	ref, err := member(item, "source_branch")
	return js.StrictEqual(ref, branch), err
}

func numberKey(connection cstore.SourceConnection) string {
	if github(connection) {
		return "number"
	}
	return "iid"
}

// FindPull is the first pull request the provider lists for branch, read in full; nil when there is none.
func (c *Connector) FindPull(ctx context.Context, target source.Target, credential source.Credential, branch string) (*cstore.RemotePull, error) {
	connection := target.SourceConnection
	path, err := c.branchListPath(connection, branch)
	if err != nil {
		return nil, err
	}
	list, err := c.pages(ctx, connection, path, credential)
	if err != nil {
		return nil, err
	}
	for _, item := range list {
		match, err := fromBranch(connection, item, branch)
		if err != nil {
			return nil, err
		}
		if match {
			id, _ := member(item, numberKey(connection))
			return c.Pull(ctx, target, credential, js.String(id))
		}
	}
	return nil, nil
}

// BranchPulls is every pull request (merge request) whose source is branch, open or finished, with whether
// the account that opened it (GitHub `user`, GitLab `author`) is the connection's own — the one the token
// authenticates as — matched by its numeric id, never by its login.
func (c *Connector) BranchPulls(ctx context.Context, connection cstore.SourceConnection, credential source.Credential, branch string) ([]source.BranchPull, error) {
	gh := github(connection)
	viewerPath := "/api/v4/user"
	if gh {
		viewerPath = "/user"
	}
	viewer, err := c.get(ctx, connection, viewerPath, credential, false)
	if err != nil {
		return nil, err
	}
	viewerID := values.Member(viewer, "id")
	if viewer == nil || !(isNumber(viewerID) || isString(viewerID)) {
		return nil, domain.NewError(domain.ProviderUnavailable)
	}
	path, err := c.branchListPath(connection, branch)
	if err != nil {
		return nil, err
	}
	list, err := c.pages(ctx, connection, path, credential)
	if err != nil {
		return nil, err
	}
	pulls := []source.BranchPull{}
	authorKey := "author"
	if gh {
		authorKey = "user"
	}
	for _, item := range list {
		match, err := fromBranch(connection, item, branch)
		if err != nil {
			return nil, err
		}
		if !match {
			continue
		}
		author, err := childOf(item, authorKey)
		if err != nil {
			return nil, err
		}
		id, _ := member(item, numberKey(connection))
		authorID := values.Member(author, "id")
		pulls = append(pulls, source.BranchPull{
			RemoteID: js.String(id),
			Milo:     (isNumber(authorID) || isString(authorID)) && js.String(authorID) == js.String(viewerID),
		})
	}
	return pulls, nil
}

var githubLogin = regexp.MustCompile(`^[A-Za-z0-9][A-Za-z0-9-]{0,38}$`)

// validLogin is a GitHub login: 1 to 39 letters, digits or single hyphens between them.
func validLogin(login string) bool {
	return githubLogin.MatchString(login) && !strings.HasSuffix(login, "-") && !strings.Contains(login, "--")
}

const (
	reasonNoUser       = "GitHub 사용자를 찾을 수 없습니다."
	reasonNotPerson    = "봇·조직 계정은 한 사람을 식별하지 않아 리뷰어로 등록할 수 없습니다."
	reasonNoPermission = "현재 토큰으로 저장소 협업자 권한을 조회할 수 없습니다."
	reasonNoAccess     = "이 GitHub 사용자는 저장소 접근 권한이 없습니다."
)

// VerifyReviewer checks a GitHub reviewer: one user account (not a bot or organization) with any
// repository permission. The numeric user id is the identity, because GitHub releases a renamed login for
// anyone to claim; the login is kept for display. Reading collaborator permission needs push access;
// without it access stays unknown. Read-only.
func (c *Connector) VerifyReviewer(ctx context.Context, connection cstore.SourceConnection, credential source.Credential, identity string) (*source.ReviewerCheck, error) {
	if !github(connection) {
		return nil, domain.NewError(domain.NotReady)
	}
	login := jsjson.Trim(identity)
	if !validLogin(login) {
		return nil, domain.NewError(domain.InvalidInput)
	}
	user, err := c.get(ctx, connection, "/users/"+login, credential, true)
	if err != nil {
		return nil, err
	}
	if user == nil {
		return &source.ReviewerCheck{Identity: login, DisplayName: login, Person: boolPtr(false), Access: boolPtr(false), Reasons: []string{reasonNoUser}}, nil
	}
	id, ok := values.Member(user, "id").(float64)
	if !ok || !values.IsSafeInteger(id) || id <= 0 {
		return nil, domain.NewError(domain.ProviderUnavailable)
	}
	name, err := values.String(values.Member(user, "login"))
	if err != nil {
		return nil, err
	}
	known := source.ReviewerCheck{Identity: jsjson.FormatNumber(id), DisplayName: name}
	if !js.StrictEqual(values.Member(user, "type"), "User") {
		known.Person, known.Reasons = boolPtr(false), []string{reasonNotPerson}
		return &known, nil
	}
	base, err := c.path(connection)
	if err != nil {
		return nil, err
	}
	encoded, err := js.EncodeURIComponent(name)
	if err != nil {
		return nil, err
	}
	permission, err := c.get(ctx, connection, base+"/collaborators/"+encoded+"/permission", credential, true)
	if err != nil {
		if isCode(err, domain.ProviderDenied) {
			known.Person, known.Reasons = boolPtr(true), []string{reasonNoPermission}
			return &known, nil
		}
		return nil, err
	}
	level := "none"
	if permission != nil {
		level = js.String(orElse(values.Member(permission, "permission"), "none"))
	}
	access := slices.Contains([]string{"admin", "maintain", "write", "triage", "read"}, level)
	known.Person, known.Access, known.Reasons = boolPtr(true), boolPtr(access), []string{}
	if !access {
		known.Reasons = []string{reasonNoAccess}
	}
	return &known, nil
}
