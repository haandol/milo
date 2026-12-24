package forge

import (
	"context"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"io"
	"net/http"
	"net/http/httptest"
	"regexp"
	"slices"
	"strings"
	"sync"
	"testing"

	"github.com/haandol/milo/server/internal/connectors/git"
	"github.com/haandol/milo/server/internal/connectors/providerhttp"
	"github.com/haandol/milo/server/internal/connectors/source"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
)

func sha(text string) string {
	sum := sha256.Sum256([]byte(text))
	return hex.EncodeToString(sum[:])[:40]
}

var base = sha("base")

func code(err error) domain.Code {
	var public *domain.Error
	if errors.As(err, &public) {
		return public.Code
	}
	return ""
}

func expectCode(t *testing.T, err error, want domain.Code) {
	t.Helper()
	if code(err) != want {
		t.Fatalf("answered %v, want %s", err, want)
	}
}

// must returns value, failing the test (by panic) when the call failed.
func must[T any](value T, err error) T {
	if err != nil {
		panic(err)
	}
	return value
}

func allow(context.Context) error { return nil }

var credential = source.Credential{Token: "fixture-token"}

type request struct {
	method, path  string
	body          map[string]any
	authorization string
	apiVersion    string
}

type githubUser struct {
	ID    int    `json:"id"`
	Login string `json:"login"`
	Type  string `json:"type"`
}

// wire is the provider(kind) fixture: a GitHub or GitLab substitute answering one repository and pull request 1.
type wire struct {
	mu                sync.Mutex
	repositoryID      int
	failed            bool
	enforced          bool
	denyChecks        bool
	scopeKnown        bool
	queued            bool
	targetBranch      string
	branchDeleted     bool
	denyComments      bool
	denyCollaborators bool
	push              bool
	requiredReviews   int
	users             map[string]githubUser
	permissions       map[string]string
	mergeCommit       string
	comparisons       map[string]string
	patch             string
	requests          []request
	// mergeableState is the GitHub pull request's mergeable_state; empty is clean.
	mergeableState string
	// botFailing adds a failing check run of another app that the protection does not require.
	botFailing bool
	// conclusion, when set, is the conclusion of the completed check run "test" (else success, or failure
	// when failed).
	conclusion string

	connector  *Connector
	connection cstore.SourceConnection
	head       string
}

func (w *wire) target() source.Target { return source.Target{SourceConnection: w.connection} }

func (w *wire) writes() []request {
	w.mu.Lock()
	defer w.mu.Unlock()
	var out []request
	for _, r := range w.requests {
		if r.method != "GET" {
			out = append(out, r)
		}
	}
	return out
}

func (w *wire) reset() {
	w.mu.Lock()
	defer w.mu.Unlock()
	w.requests = nil
}

func provider(t *testing.T, kind cstore.Provider) *wire {
	w := &wire{
		repositoryID: 1, enforced: true, scopeKnown: true, targetBranch: "main", push: true,
		users: map[string]githubUser{
			"alice":       {101, "Alice", "User"},
			"release-bot": {202, "release-bot", "Bot"},
		},
		permissions: map[string]string{"alice": "write"},
		comparisons: map[string]string{},
		patch:       "@@ -1 +1 @@\n-eror\n+error\n",
		head:        sha("wire-head"),
	}
	integration := sha("integration")
	server := httptest.NewServer(http.HandlerFunc(func(rw http.ResponseWriter, r *http.Request) {
		content, _ := io.ReadAll(r.Body)
		w.mu.Lock()
		defer w.mu.Unlock()
		path := r.URL.EscapedPath()
		var body map[string]any
		if len(content) > 0 {
			_ = json.Unmarshal(content, &body)
		} else {
			body = map[string]any{}
		}
		authorization := r.Header.Get("authorization")
		if authorization == "" {
			authorization = r.Header.Get("private-token")
		}
		w.requests = append(w.requests, request{r.Method, path, body, authorization, r.Header.Get("x-github-api-version")})
		answer := func(value any, status int) {
			rw.Header().Set("content-type", "application/json")
			if w.scopeKnown {
				rw.Header().Set("x-oauth-scopes", "repo")
			}
			rw.WriteHeader(status)
			_ = json.NewEncoder(rw).Encode(value)
		}
		ok := func(value any) { answer(value, 200) }
		if r.Method != "GET" {
			w.queued = true
			status := 200
			if kind == cstore.Gitlab {
				status = 201
			}
			answer(map[string]any{"merged": true, "merge_request": map[string]any{"iid": 1}}, status)
			return
		}
		if path == "/api/v4/personal_access_tokens/self" {
			ok(map[string]any{"scopes": []string{"api", "read_repository"}})
			return
		}
		if kind == cstore.ProviderGithub {
			if m := regexp.MustCompile(`^/users/([^/]+)$`).FindStringSubmatch(path); m != nil {
				if user, found := w.users[strings.ToLower(m[1])]; found {
					ok(user)
				} else {
					answer(map[string]any{}, 404)
				}
				return
			}
			if m := regexp.MustCompile(`^/repos/team/repository/collaborators/([^/]+)/permission$`).FindStringSubmatch(path); m != nil {
				if w.denyCollaborators {
					answer(map[string]any{}, 403)
					return
				}
				permission, found := w.permissions[strings.ToLower(m[1])]
				if !found {
					permission = "none"
				}
				ok(map[string]any{"permission": permission})
				return
			}
			if path == "/repos/team/repository" {
				ok(map[string]any{"id": w.repositoryID, "full_name": "team/repository", "clone_url": "https://github.com/team/repository.git",
					"permissions": map[string]any{"push": w.push}})
				return
			}
			if m := regexp.MustCompile(`^/repos/team/repository/compare/([^/]+)$`).FindStringSubmatch(path); m != nil {
				if status, found := w.comparisons[m[1]]; found {
					behind := 0
					if status == "behind" || status == "diverged" {
						behind = 1
					}
					ok(map[string]any{"status": status, "ahead_by": 0, "behind_by": behind, "commits": []any{}, "files": []any{}})
				} else {
					answer(map[string]any{}, 404)
				}
				return
			}
			if regexp.MustCompile(`/branches/(main|release)$`).MatchString(path) {
				if w.branchDeleted {
					answer(map[string]any{}, 404)
				} else {
					ok(map[string]any{"commit": map[string]any{"sha": base}})
				}
				return
			}
			if strings.HasSuffix(path, "/protection") {
				context := "different-check"
				if w.enforced {
					context = "test"
				}
				ok(map[string]any{
					"required_status_checks": map[string]any{"strict": true, "contexts": []string{context},
						"checks": []any{map[string]any{"context": context, "app_id": 1}}},
					"enforce_admins":                map[string]any{"enabled": true},
					"required_pull_request_reviews": map[string]any{"required_approving_review_count": w.requiredReviews},
				})
				return
			}
			if strings.HasSuffix(path, "/pulls/1") {
				state, mergedAt, mergeCommit := "open", any(nil), integration
				if w.mergeCommit != "" {
					state, mergedAt, mergeCommit = "closed", "2026-11-20T00:00:00Z", w.mergeCommit
				}
				mergeableState := w.mergeableState
				if mergeableState == "" {
					mergeableState = "clean"
				}
				ok(map[string]any{
					"number": 1, "html_url": "https://github.com/team/repository/pull/1",
					"head": map[string]any{"sha": w.head, "ref": "milo/test"}, "base": map[string]any{"sha": base, "ref": w.targetBranch},
					"state": state, "merged_at": mergedAt, "merge_commit_sha": mergeCommit, "draft": false, "title": "Fix",
					"changed_files": 1, "labels": []any{}, "mergeable": true, "mergeable_state": mergeableState, "auto_merge": nil,
				})
				return
			}
			if strings.HasSuffix(path, "/files") {
				ok([]any{map[string]any{"filename": "docs/guide.md", "status": "modified", "additions": 1, "deletions": 1, "patch": "-eror\n+error"}})
				return
			}
			if strings.HasSuffix(path, "/reviews") {
				ok([]any{
					map[string]any{"id": 11, "state": "COMMENTED", "body": "Refunds after 14 days must be rejected.",
						"submitted_at": "2026-11-13T01:00:00Z", "user": map[string]any{"login": "domain-lead", "type": "User"}},
					map[string]any{"id": 12, "state": "COMMENTED", "body": "", "user": map[string]any{"login": "quiet", "type": "User"}},
				})
				return
			}
			if strings.HasSuffix(path, "/issues/1/comments") {
				if w.denyComments {
					answer(map[string]any{}, 403)
					return
				}
				ok([]any{
					map[string]any{"id": 21, "body": "Automated summary", "created_at": "2026-11-13T00:30:00Z", "user": map[string]any{"login": "ci-bot", "type": "Bot"}},
					map[string]any{"id": 22, "body": "Please also notify the customer.", "created_at": "2026-11-13T02:00:00Z", "user": map[string]any{"login": "domain-lead", "type": "User"}},
				})
				return
			}
			if strings.HasSuffix(path, "/check-runs") {
				if w.denyChecks {
					answer(map[string]any{}, 403)
					return
				}
				conclusion := "success"
				if w.failed {
					conclusion = "failure"
				}
				if w.conclusion != "" {
					conclusion = w.conclusion
				}
				runs := []any{map[string]any{"id": 31, "name": "test", "head_sha": w.head,
					"status": "completed", "conclusion": conclusion, "app": map[string]any{"id": 1, "slug": "github-actions"}}}
				if w.botFailing {
					runs = append(runs, map[string]any{"id": 32, "name": "style-bot", "head_sha": w.head,
						"status": "completed", "conclusion": "failure", "app": map[string]any{"id": 9, "slug": "style-bot"}})
				}
				ok(map[string]any{"total_count": len(runs), "check_runs": runs})
				return
			}
		} else {
			if strings.HasSuffix(path, "/pipelines") {
				if w.denyChecks {
					answer(map[string]any{}, 403)
				} else {
					ok([]any{map[string]any{"id": 7, "sha": integration}})
				}
				return
			}
			if path == "/api/v4/projects/team%2Frepository" {
				ok(map[string]any{"id": w.repositoryID, "path_with_namespace": "team/repository", "http_url_to_repo": "https://gitlab.com/team/repository.git",
					"permissions":          map[string]any{"project_access": map[string]any{"access_level": 40}},
					"merge_trains_enabled": true, "merge_pipelines_enabled": true, "only_allow_merge_if_pipeline_succeeds": true,
					"allow_merge_on_skipped_pipeline": false})
				return
			}
			if strings.Contains(path, "/repository/branches/") {
				ok(map[string]any{"commit": map[string]any{"id": base}})
				return
			}
			if strings.Contains(path, "/protected_branches/") {
				ok(map[string]any{"name": "main", "merge_access_levels": []any{map[string]any{"access_level": 40, "user_id": nil, "group_id": nil}}})
				return
			}
			if strings.HasSuffix(path, "/merge_requests/1") && !strings.Contains(path, "/merge_trains/") {
				ok(map[string]any{"iid": 1, "sha": w.head, "source_branch": "milo/test", "target_branch": "main",
					"web_url": "https://gitlab.com/team/repository/-/merge_requests/1", "title": "Fix", "state": "opened", "draft": false,
					"labels": []any{}, "changes_count": "1", "head_pipeline": map[string]any{"id": 7, "sha": integration},
					"has_conflicts": false, "detailed_merge_status": "mergeable"})
				return
			}
			if strings.HasSuffix(path, "/diffs") {
				ok([]any{map[string]any{"new_path": "docs/guide.md", "old_path": "docs/guide.md", "diff": w.patch, "renamed_file": false}})
				return
			}
			if strings.HasSuffix(path, "/jobs") {
				status := "success"
				if w.failed {
					status = "failed"
				}
				ok([]any{map[string]any{"name": "test", "status": status, "commit": map[string]any{"id": integration}, "allow_failure": !w.enforced}})
				return
			}
			if strings.HasSuffix(path, "/repository/commits/"+integration) {
				ok(map[string]any{"parent_ids": []string{w.head, base}})
				return
			}
			if strings.HasSuffix(path, "/approvals") {
				ok(map[string]any{"approvals_left": 0})
				return
			}
			if strings.Contains(path, "/merge_trains/") {
				if w.queued {
					ok(map[string]any{"status": "fresh"})
				} else {
					answer(map[string]any{}, 404)
				}
				return
			}
			if path == "/api/v4/user" {
				ok(map[string]any{"id": 5, "username": "milo-bot"})
				return
			}
			if path == "/api/v4/projects/team%2Frepository/merge_requests" {
				branch := r.URL.Query().Get("source_branch")
				var list []any
				for _, item := range []map[string]any{
					{"iid": 2, "source_branch": "milo/test", "state": "opened", "author": map[string]any{"id": 8, "username": "a-person"}},
					{"iid": 1, "source_branch": "milo/test", "state": "merged", "author": map[string]any{"id": 5, "username": "milo-bot"}},
				} {
					if item["source_branch"] == branch {
						list = append(list, item)
					}
				}
				if list == nil {
					list = []any{}
				}
				ok(list)
				return
			}
		}
		answer(map[string]any{"error": "Unexpected path"}, 404)
	}))
	t.Cleanup(server.Close)
	origin := server.URL
	w.connector = New(providerhttp.New([]string{origin}, true), git.New([]string{"github.com", "gitlab.com"}))
	strategy := cstore.MergeTrain
	if kind == cstore.ProviderGithub {
		strategy = cstore.ProtectedHead
	}
	yes := true
	w.connection = cstore.SourceConnection{
		Provider: kind, Origin: origin, Repository: "team/repository", RepositoryID: string(kind) + ":" + origin + ":1",
		CloneURL: "https://" + string(kind) + ".com/team/repository.git", Branch: "main", CredentialID: "fixture",
		Capabilities: cstore.Capabilities{Read: &yes, Publish: &yes, Checks: &yes, Merge: &yes, MergeStrategy: &strategy, Reasons: []string{}},
	}
	return w
}

var kinds = []cstore.Provider{cstore.ProviderGithub, cstore.Gitlab}

// provider-wire.test.ts: pins the supported GitHub REST API version on every request it sends
func TestPinsTheGitHubAPIVersionOnEveryRequest(t *testing.T) {
	w := provider(t, cstore.ProviderGithub)
	must(w.connector.Probe(context.Background(), w.target(), credential))
	if len(w.requests) == 0 {
		t.Fatal("no request was sent")
	}
	for _, r := range w.requests {
		if r.apiVersion != "2022-11-28" {
			t.Errorf("%s sent API version %q", r.path, r.apiVersion)
		}
		if r.authorization != "Bearer fixture-token" {
			t.Errorf("%s sent authorization %q", r.path, r.authorization)
		}
	}
}

// provider-wire.test.ts: reads where a branch points, read-only, and null for a branch the provider does not have
func TestReadsWhereABranchPointsReadOnly(t *testing.T) {
	for _, kind := range kinds {
		w := provider(t, kind)
		if head := must(w.connector.ReadBranch(context.Background(), w.connection, credential, "main")); head == nil || *head != base {
			t.Fatalf("%s main at %v", kind, head)
		}
		if kind == cstore.ProviderGithub {
			w.branchDeleted = true
			if head := must(w.connector.ReadBranch(context.Background(), w.connection, credential, "milo/gone")); head != nil {
				t.Fatalf("a missing branch reads %v", *head)
			}
		}
		want := "/api/v4/projects/team%2Frepository/repository/branches/main"
		if kind == cstore.ProviderGithub {
			want = "/repos/team/repository/branches/main"
		}
		found := false
		for _, r := range w.requests {
			if r.method != "GET" {
				t.Fatalf("%s sent %s", kind, r.method)
			}
			found = found || r.path == want
		}
		if !found {
			t.Fatalf("%s did not read %s", kind, want)
		}
	}
}

// provider-wire.test.ts: preserves the selected release branch ... (connector part): a probe of a branch the
// provider does not have is not_ready, read-only, and reads that branch only.
func TestProbeOfAMissingBranchIsNotReady(t *testing.T) {
	w := provider(t, cstore.ProviderGithub)
	w.branchDeleted = true
	target := w.target()
	target.Branch = "release"
	_, err := w.connector.Probe(context.Background(), target, credential)
	expectCode(t, err, domain.NotReady)
	release, main := false, false
	for _, r := range w.requests {
		if r.method != "GET" {
			t.Fatalf("sent %s %s", r.method, r.path)
		}
		release = release || strings.HasSuffix(r.path, "/branches/release")
		main = main || strings.HasSuffix(r.path, "/branches/main")
	}
	if !release || main {
		t.Fatalf("read release %v, main %v", release, main)
	}
}

// provider-wire.test.ts: rejects a replaced %s repository before merge transmission even when commits and permissions match
func TestRejectsAReplacedRepositoryBeforeMerge(t *testing.T) {
	for _, kind := range kinds {
		t.Run(string(kind), func(t *testing.T) {
			w := provider(t, kind)
			pull := must(w.connector.Pull(context.Background(), w.target(), credential, "1"))
			w.repositoryID = 2
			authorizations := 0
			err := w.connector.Merge(context.Background(), w.connection, credential, pull, []string{"test"}, func(context.Context) error {
				authorizations++
				return nil
			})
			expectCode(t, err, domain.Conflict)
			if len(w.writes()) != 0 || authorizations != 0 || w.queued {
				t.Fatalf("wrote %v, authorized %d, queued %v", w.writes(), authorizations, w.queued)
			}
			if w.connection.RepositoryID != string(kind)+":"+w.connection.Origin+":1" {
				t.Fatal("the connection changed")
			}
		})
	}
}

// provider-wire.test.ts: blocks a PR retargeted %s even when both branches share a commit
func TestBlocksARetargetedPull(t *testing.T) {
	for _, when := range []string{"before-review", "after-review"} {
		t.Run(when, func(t *testing.T) {
			w := provider(t, cstore.ProviderGithub)
			if when == "before-review" {
				w.targetBranch = "release"
			}
			pull := must(w.connector.Pull(context.Background(), w.target(), credential, "1"))
			if when == "after-review" {
				w.targetBranch = "release"
			}
			expectCode(t, w.connector.Merge(context.Background(), w.connection, credential, pull, []string{"test"}, allow), domain.Conflict)
			if len(w.writes()) != 0 {
				t.Fatalf("wrote %v", w.writes())
			}
		})
	}
}

// provider-wire.test.ts: reads human GitHub review and conversation comments as bounded feedback and keeps unreadable comments unknown
func TestReadsHumanCommentsAsBoundedFeedback(t *testing.T) {
	w := provider(t, cstore.ProviderGithub)
	pull := must(w.connector.Pull(context.Background(), w.target(), credential, "1"))
	if len(pull.Comments) != 2 {
		t.Fatalf("comments %+v", pull.Comments)
	}
	review, comment := pull.Comments[0], pull.Comments[1]
	if review.ID != "review-11" || review.Author != "domain-lead" || review.Kind != cstore.PullCommentKindReview ||
		review.State == nil || *review.State != "COMMENTED" || review.Body != "Refunds after 14 days must be rejected." {
		t.Fatalf("review %+v", review)
	}
	if comment.ID != "comment-22" || comment.Kind != cstore.Comment || comment.Body != "Please also notify the customer." || comment.State != nil {
		t.Fatalf("comment %+v", comment)
	}
	w.denyComments = true
	unknown := must(w.connector.Pull(context.Background(), w.target(), credential, "1"))
	if unknown.Comments != nil {
		t.Fatalf("unreadable comments read as %+v", unknown.Comments)
	}
	if unknown.HeadSHA != pull.HeadSHA {
		t.Fatal("the head changed")
	}
}

// provider-wire.test.ts: counts GitLab hunk content beginning with three plus/minus signs and excludes file headers
func TestCountsGitLabHunkContentAndExcludesFileHeaders(t *testing.T) {
	w := provider(t, cstore.Gitlab)
	w.patch = "--- a/docs/guide.md\n+++ b/docs/guide.md\n@@ -1,4 +1,4 @@\n---a\n---b\n---c\n---d\n+++a\n+++b\n+++c\n+++d\n"
	pull := must(w.connector.Pull(context.Background(), w.target(), credential, "1"))
	if file := pull.Files[0]; file.Additions != 4 || file.Deletions != 4 || file.Kind != cstore.PurpleText {
		t.Fatalf("file %+v", file)
	}
}

// provider-wire.test.ts: lists every GitLab merge request of a branch, telling the one the token’s own account opened by its id
func TestListsEveryGitLabMergeRequestOfABranch(t *testing.T) {
	w := provider(t, cstore.Gitlab)
	pulls := must(w.connector.BranchPulls(context.Background(), w.connection, credential, "milo/test"))
	if !slices.Equal(pulls, []source.BranchPull{{RemoteID: "2", Milo: false}, {RemoteID: "1", Milo: true}}) {
		t.Fatalf("pulls %+v", pulls)
	}
	if other := must(w.connector.BranchPulls(context.Background(), w.connection, credential, "milo/other")); len(other) != 0 {
		t.Fatalf("other branch %+v", other)
	}
}

// provider-wire.test.ts: keeps unparseable GitLab diffs unknown
func TestKeepsUnparseableGitLabDiffsUnknown(t *testing.T) {
	w := provider(t, cstore.Gitlab)
	w.patch = "unavailable hunk"
	pull := must(w.connector.Pull(context.Background(), w.target(), credential, "1"))
	if pull.Files[0].Kind != cstore.KindUnknown {
		t.Fatalf("kind %s", pull.Files[0].Kind)
	}
}

func isTrue(v *bool) bool  { return v != nil && *v }
func isFalse(v *bool) bool { return v != nil && !*v }

// provider-wire.test.ts: keeps token write scope unknown instead of inferring it from a repository role
func TestKeepsTokenWriteScopeUnknown(t *testing.T) {
	w := provider(t, cstore.ProviderGithub)
	w.scopeKnown = false
	probe := must(w.connector.Probe(context.Background(), w.target(), credential))
	capabilities := probe.Capabilities
	review, known := capabilities.Review.Get()
	if !isTrue(capabilities.Read) || capabilities.Publish != nil || known || !capabilities.Review.Present || !isFalse(capabilities.Merge) {
		t.Fatalf("capabilities %+v (review %v)", capabilities, review)
	}
	if !slices.Contains(capabilities.Reasons, reasonReview) {
		t.Fatalf("reasons %v", capabilities.Reasons)
	}
}

// provider-wire.test.ts: reads the merge commit only from a merged GitHub PR and answers history from comparisons
func TestReadsTheMergeCommitOnlyFromAMergedPullAndAnswersHistory(t *testing.T) {
	w := provider(t, cstore.ProviderGithub)
	ctx := context.Background()
	open := must(w.connector.Pull(ctx, w.target(), credential, "1"))
	if open.State != cstore.Open || open.MergeCommitSHA != nil {
		t.Fatalf("open pull %v %v", open.State, open.MergeCommitSHA)
	}
	landed := sha("landed")
	w.mergeCommit = landed
	merged := must(w.connector.Pull(ctx, w.target(), credential, "1"))
	if merged.State != cstore.RemotePullStateMerged || merged.MergeCommitSHA == nil || *merged.MergeCommitSHA != landed {
		t.Fatalf("merged pull %v %v", merged.State, merged.MergeCommitSHA)
	}
	later, earlier, other := sha("later"), sha("earlier"), sha("other")
	w.comparisons = map[string]string{
		landed + "..." + later: "ahead", landed + "..." + earlier: "behind", landed + "..." + other: "diverged", landed + "..." + base: "identical",
	}
	w.reset()
	contains := func(version, commit string) *bool {
		return must(w.connector.ContainsCommit(ctx, w.connection, credential, version, commit))
	}
	if !isTrue(contains(later, landed)) || !isFalse(contains(earlier, landed)) || !isFalse(contains(other, landed)) ||
		!isTrue(contains(base, landed)) || contains(later, sha("unknown")) != nil || !isTrue(contains(landed, landed)) {
		t.Fatal("history answers differ")
	}
	var sent []string
	for _, r := range w.requests {
		sent = append(sent, r.method+" "+r.path)
	}
	want := []string{
		"GET /repos/team/repository/compare/" + landed + "..." + later,
		"GET /repos/team/repository/compare/" + landed + "..." + earlier,
		"GET /repos/team/repository/compare/" + landed + "..." + other,
		"GET /repos/team/repository/compare/" + landed + "..." + base,
		"GET /repos/team/repository/compare/" + sha("unknown") + "..." + later,
	}
	if !slices.Equal(sent, want) {
		t.Fatalf("sent %v", sent)
	}
	_, err := w.connector.ContainsCommit(ctx, w.connection, credential, "main", landed)
	expectCode(t, err, domain.InvalidInput)
	gitlab := provider(t, cstore.Gitlab)
	if answer := must(gitlab.connector.ContainsCommit(ctx, gitlab.connection, credential, later, landed)); answer != nil {
		t.Fatal("GitLab history was answered")
	}
	if len(gitlab.requests) != 0 {
		t.Fatalf("GitLab was asked %v", gitlab.requests)
	}
}

// provider-wire.test.ts: reports whether a GitHub pull request contains the current target tip, and unknown when unreadable
func TestReportsWhetherAPullContainsTheTargetTip(t *testing.T) {
	w := provider(t, cstore.ProviderGithub)
	ctx := context.Background()
	unknown := must(w.connector.Pull(ctx, w.target(), credential, "1"))
	if _, ok := unknown.UpToDate.Get(); ok || !unknown.UpToDate.Present {
		t.Fatalf("up to date %+v", unknown.UpToDate)
	}
	w.comparisons[base+"..."+unknown.HeadSHA] = "diverged"
	if value, ok := must(w.connector.Pull(ctx, w.target(), credential, "1")).UpToDate.Get(); !ok || value {
		t.Fatal("a diverged head is up to date")
	}
	w.comparisons[base+"..."+unknown.HeadSHA] = "ahead"
	if value, ok := must(w.connector.Pull(ctx, w.target(), credential, "1")).UpToDate.Get(); !ok || !value {
		t.Fatal("an ahead head is not up to date")
	}
}

// provider-wire.test.ts: names the check run behind each GitHub check, so a re-run is told apart from the run it replaced
func TestNamesTheCheckRunBehindEachCheck(t *testing.T) {
	w := provider(t, cstore.ProviderGithub)
	w.failed = true
	pull := must(w.connector.Pull(context.Background(), w.target(), credential, "1"))
	execution, _ := pull.Checks[0].Execution.Get()
	if len(pull.Checks) != 1 || pull.Checks[0].Name != "test" || pull.Checks[0].Status != cstore.CiCheckStatusFailed || execution != "31" {
		t.Fatalf("checks %+v", pull.Checks)
	}
}

// provider-wire.test.ts: reports the approvals GitHub branch protection requires of every pull request
func TestReportsTheApprovalsProtectionRequires(t *testing.T) {
	w := provider(t, cstore.ProviderGithub)
	w.requiredReviews = 2
	pull := must(w.connector.Pull(context.Background(), w.target(), credential, "1"))
	if required, ok := pull.RequiredApprovals.Get(); !ok || required != 2 {
		t.Fatalf("required approvals %+v", pull.RequiredApprovals)
	}
}

// provider-wire.test.ts: requests GitHub reviewers by login on the checked head only
func TestRequestsReviewersByLoginOnTheCheckedHead(t *testing.T) {
	w := provider(t, cstore.ProviderGithub)
	ctx := context.Background()
	pull := must(w.connector.Pull(ctx, w.target(), credential, "1"))
	w.reset()
	reviewers := []source.Reviewer{{Identity: "github-user:101", DisplayName: "Alice"}, {Identity: "github-user:303", DisplayName: "bob"}}
	if err := w.connector.RequestReview(ctx, w.connection, credential, pull, source.ReviewRequest{Required: 2, Reviewers: reviewers}, allow); err != nil {
		t.Fatal(err)
	}
	writes := w.writes()
	if len(writes) != 1 || writes[0].method != "POST" || writes[0].path != "/repos/team/repository/pulls/1/requested_reviewers" ||
		!slices.Equal(anyStrings(writes[0].body["reviewers"]), []string{"Alice", "bob"}) {
		t.Fatalf("writes %+v", writes)
	}
	// A moved head is refused before anything is sent.
	w.reset()
	moved := *pull
	moved.HeadSHA = strings.Repeat("f", 40)
	expectCode(t, w.connector.RequestReview(ctx, w.connection, credential, &moved, source.ReviewRequest{Required: 2, Reviewers: reviewers}, allow), domain.Conflict)
	if len(w.writes()) != 0 {
		t.Fatalf("wrote %v", w.writes())
	}
}

func anyStrings(value any) []string {
	list, _ := value.([]any)
	out := []string{}
	for _, item := range list {
		s, _ := item.(string)
		out = append(out, s)
	}
	return out
}

// provider-wire.test.ts: confirms GitHub reviewer requests from pull request write access
func TestConfirmsReviewerRequestsFromWriteAccess(t *testing.T) {
	w := provider(t, cstore.ProviderGithub)
	probe := must(w.connector.Probe(context.Background(), w.target(), credential))
	if review, ok := probe.Capabilities.Review.Get(); !ok || !review {
		t.Fatalf("review %+v", probe.Capabilities.Review)
	}
}

// provider-wire.test.ts: refuses GitHub reviewer requests with a reason when the token cannot push
func TestRefusesReviewerRequestsWhenTheTokenCannotPush(t *testing.T) {
	w := provider(t, cstore.ProviderGithub)
	w.push = false
	capabilities := must(w.connector.Probe(context.Background(), w.target(), credential)).Capabilities
	review, ok := capabilities.Review.Get()
	if !isTrue(capabilities.Read) || !isFalse(capabilities.Publish) || !ok || review || !isFalse(capabilities.Merge) {
		t.Fatalf("capabilities %+v", capabilities)
	}
	if !slices.Contains(capabilities.Reasons, reasonReview) {
		t.Fatalf("reasons %v", capabilities.Reasons)
	}
}

// provider-wire.test.ts: verifies a GitHub reviewer as one user account with repository access, read-only
func TestVerifiesAReviewerAsOneUserWithAccess(t *testing.T) {
	w := provider(t, cstore.ProviderGithub)
	ctx := context.Background()
	verify := func(identity string) *source.ReviewerCheck {
		return must(w.connector.VerifyReviewer(ctx, w.connection, credential, identity))
	}
	alice := verify("alice")
	if alice.Identity != "101" || alice.DisplayName != "Alice" || !isTrue(alice.Person) || !isTrue(alice.Access) || len(alice.Reasons) != 0 {
		t.Fatalf("alice %+v", alice)
	}
	if bot := verify("release-bot"); !isFalse(bot.Person) {
		t.Fatalf("bot %+v", bot)
	}
	if nobody := verify("nobody"); !isFalse(nobody.Person) || !isFalse(nobody.Access) {
		t.Fatalf("nobody %+v", nobody)
	}
	w.permissions["alice"] = "none"
	if none := verify("alice"); !isTrue(none.Person) || !isFalse(none.Access) {
		t.Fatalf("without permission %+v", none)
	}
	w.denyCollaborators = true
	if denied := verify("alice"); !isTrue(denied.Person) || denied.Access != nil {
		t.Fatalf("denied %+v", denied)
	}
	_, err := w.connector.VerifyReviewer(ctx, w.connection, credential, "../repos")
	expectCode(t, err, domain.InvalidInput)
	if len(w.writes()) != 0 {
		t.Fatalf("wrote %v", w.writes())
	}
}

// provider-wire.test.ts: keys a GitHub reviewer by numeric user id, so a released login names someone else
func TestKeysAReviewerByNumericUserID(t *testing.T) {
	w := provider(t, cstore.ProviderGithub)
	ctx := context.Background()
	before := must(w.connector.VerifyReviewer(ctx, w.connection, credential, "Alice"))
	w.users = map[string]githubUser{"alice-renamed": {101, "alice-renamed", "User"}, "alice": {303, "alice", "User"}}
	w.permissions = map[string]string{"alice-renamed": "write", "alice": "read"}
	renamed := must(w.connector.VerifyReviewer(ctx, w.connection, credential, "alice-renamed"))
	claimed := must(w.connector.VerifyReviewer(ctx, w.connection, credential, "alice"))
	if before.Identity != "101" || renamed.Identity != "101" || claimed.Identity != "303" || renamed.DisplayName != "alice-renamed" {
		t.Fatalf("identities %s %s %s", before.Identity, renamed.Identity, claimed.Identity)
	}
	// Repository permission is read for the provider's current login, not the entered spelling.
	if last := w.requests[len(w.requests)-1].path; last != "/repos/team/repository/collaborators/alice/permission" {
		t.Fatalf("last read %s", last)
	}
}

// provider-wire.test.ts: does not infer %s check access from repository read access
func TestDoesNotInferCheckAccessFromReadAccess(t *testing.T) {
	for _, kind := range kinds {
		t.Run(string(kind), func(t *testing.T) {
			w := provider(t, kind)
			w.denyChecks = true
			capabilities := must(w.connector.Probe(context.Background(), w.target(), credential)).Capabilities
			if !isTrue(capabilities.Read) || !isFalse(capabilities.Checks) || !isFalse(capabilities.Merge) {
				t.Fatalf("capabilities %+v", capabilities)
			}
			if len(w.writes()) != 0 {
				t.Fatalf("wrote %v", w.writes())
			}
		})
	}
}

// provider-wire.test.ts: reads %s capability and CI provenance through real HTTP
func TestReadsCapabilityAndCIProvenance(t *testing.T) {
	for _, kind := range kinds {
		t.Run(string(kind), func(t *testing.T) {
			w := provider(t, kind)
			probe := must(w.connector.Probe(context.Background(), w.target(), credential))
			if probe.RepositoryID != w.connection.RepositoryID || !isTrue(probe.Capabilities.Merge) {
				t.Fatalf("probe %+v", probe)
			}
			pull := must(w.connector.Pull(context.Background(), w.target(), credential, "1"))
			check := pull.Checks[0]
			if check.Name != "test" || check.HeadSHA != w.head || check.BaseSHA == nil || *check.BaseSHA != base ||
				check.Status != cstore.CiCheckStatusPassed || !check.Trusted || !check.Enforced {
				t.Fatalf("check %+v", check)
			}
			for _, r := range w.requests {
				if strings.Contains(r.path, "fixture-token") {
					t.Fatalf("the token was sent in %s", r.path)
				}
			}
		})
	}
}

// A failing check run the protection does not require makes GitHub report the pull request unstable rather
// than clean; the protection still admits the merge, so the required check that passed attests the current
// target and Milo merges. A blocked pull request attests nothing and nothing is sent.
func TestRequiredChecksOfAnUnstableGitHubPullAttestTheTarget(t *testing.T) {
	w := provider(t, cstore.ProviderGithub)
	w.botFailing, w.mergeableState = true, "unstable"
	pull := must(w.connector.Pull(context.Background(), w.target(), credential, "1"))
	if check := pull.Checks[0]; check.Name != "test" || check.BaseSHA == nil || *check.BaseSHA != base ||
		!isTrue(pull.ProtectionSatisfied) || !domain.ExternalChecksPassed([]string{"test"}, pull) {
		t.Fatalf("checks %+v, protection satisfied %v", pull.Checks, pull.ProtectionSatisfied)
	}
	if bot := pull.Checks[1]; bot.Status != cstore.CiCheckStatusFailed || bot.Enforced {
		t.Fatalf("the bot's check %+v", bot)
	}
	if err := w.connector.Merge(context.Background(), w.connection, credential, pull, []string{"test"}, allow); err != nil {
		t.Fatalf("merge: %v", err)
	}
	if writes := w.writes(); len(writes) != 1 || writes[0].method != "PUT" || !strings.HasSuffix(writes[0].path, "/pulls/1/merge") {
		t.Fatalf("writes %+v", writes)
	}

	// Protection lowered since the merge was decided no longer enforces the approvals it was decided on.
	w.reset()
	w.requiredReviews = 1
	decided := must(w.connector.Pull(context.Background(), w.target(), credential, "1"))
	w.requiredReviews = 0
	expectCode(t, w.connector.Merge(context.Background(), w.connection, credential, decided, []string{"test"}, allow), domain.Conflict)
	if writes := w.writes(); len(writes) != 0 {
		t.Fatalf("writes %+v", writes)
	}

	w.reset()
	w.mergeableState = "blocked"
	blocked := must(w.connector.Pull(context.Background(), w.target(), credential, "1"))
	if blocked.Checks[0].BaseSHA != nil || isTrue(blocked.ProtectionSatisfied) || domain.ExternalChecksPassed([]string{"test"}, blocked) {
		t.Fatalf("checks %+v, protection satisfied %v", blocked.Checks, blocked.ProtectionSatisfied)
	}
	if err := w.connector.Merge(context.Background(), w.connection, credential, blocked, []string{"test"}, allow); err == nil {
		t.Fatal("merged a blocked pull request")
	}
	if len(w.writes()) != 0 {
		t.Fatalf("wrote %v", w.writes())
	}
}

// A required GitHub check run that ended skipped or neutral satisfies the required check, as GitHub branch
// protection judges it: Milo reads it passed and merges. Any other completed conclusion fails the check, and
// Milo sends no merge.
func TestReadsSkippedAndNeutralCheckRunsAsPassedAndOtherConclusionsAsFailed(t *testing.T) {
	cases := []struct {
		conclusion string
		status     cstore.CiCheckStatus
	}{
		{"success", cstore.CiCheckStatusPassed},
		{"skipped", cstore.CiCheckStatusPassed},
		{"neutral", cstore.CiCheckStatusPassed},
		{"failure", cstore.CiCheckStatusFailed},
		{"cancelled", cstore.CiCheckStatusFailed},
		{"timed_out", cstore.CiCheckStatusFailed},
		{"action_required", cstore.CiCheckStatusFailed},
		{"stale", cstore.CiCheckStatusFailed},
		{"startup_failure", cstore.CiCheckStatusFailed},
	}
	for _, c := range cases {
		t.Run(c.conclusion, func(t *testing.T) {
			w := provider(t, cstore.ProviderGithub)
			w.conclusion = c.conclusion
			pull := must(w.connector.Pull(context.Background(), w.target(), credential, "1"))
			if len(pull.Checks) != 1 || pull.Checks[0].Name != "test" || pull.Checks[0].Status != c.status {
				t.Fatalf("checks %+v, want test %s", pull.Checks, c.status)
			}
			passed := c.status == cstore.CiCheckStatusPassed
			if domain.ExternalChecksPassed([]string{"test"}, pull) != passed {
				t.Fatalf("required CI passed %v, want %v", !passed, passed)
			}
			err := w.connector.Merge(context.Background(), w.connection, credential, pull, []string{"test"}, allow)
			merges := 0
			for _, r := range w.writes() {
				if r.method == "PUT" && strings.HasSuffix(r.path, "/pulls/1/merge") {
					merges++
				}
			}
			if passed && (err != nil || merges != 1) {
				t.Fatalf("merge of a passed check: %v, %d merges", err, merges)
			}
			if !passed && (code(err) != domain.NotReady || merges != 0) {
				t.Fatalf("merge of a failed check: %v, %d merges", err, merges)
			}
		})
	}
}

// A check run that never ran is not failing: in-progress and queued runs are pending.
func TestReadsAnIncompleteCheckRunAsPending(t *testing.T) {
	for _, status := range []string{"queued", "in_progress", "waiting"} {
		if got := CheckRunStatus(status, nil); got != cstore.CiCheckStatusPending {
			t.Errorf("%s: %s", status, got)
		}
	}
	if got := CheckRunStatus("completed", nil); got != cstore.CiCheckStatusFailed {
		t.Errorf("completed without a conclusion: %s", got)
	}
}

// provider-wire.test.ts: rechecks the current %s CI result before any mutation
func TestRechecksTheCurrentCIBeforeAnyMutation(t *testing.T) {
	for _, kind := range kinds {
		t.Run(string(kind), func(t *testing.T) {
			w := provider(t, kind)
			before := must(w.connector.Pull(context.Background(), w.target(), credential, "1"))
			w.failed = true
			expectCode(t, w.connector.Merge(context.Background(), w.connection, credential, before, []string{"test"}, allow), domain.NotReady)
			if len(w.writes()) != 0 {
				t.Fatalf("wrote %v", w.writes())
			}
		})
	}
}

// provider-wire.test.ts: requires the configured %s CI check to be provider-enforced
func TestRequiresTheCheckToBeProviderEnforced(t *testing.T) {
	for _, kind := range kinds {
		t.Run(string(kind), func(t *testing.T) {
			w := provider(t, kind)
			before := must(w.connector.Pull(context.Background(), w.target(), credential, "1"))
			w.enforced = false
			if err := w.connector.Merge(context.Background(), w.connection, credential, before, []string{"test"}, allow); err == nil {
				t.Fatal("merged without an enforced check")
			}
			if len(w.writes()) != 0 {
				t.Fatalf("wrote %v", w.writes())
			}
		})
	}
}

// provider-wire.test.ts: uses the GitLab merge train endpoint with the checked source SHA
func TestUsesTheGitLabMergeTrainWithTheCheckedSHA(t *testing.T) {
	w := provider(t, cstore.Gitlab)
	ctx := context.Background()
	pull := must(w.connector.Pull(ctx, w.target(), credential, "1"))
	authorizations := 0
	if err := w.connector.Merge(ctx, w.connection, credential, pull, []string{"test"}, func(context.Context) error {
		authorizations++
		return nil
	}); err != nil {
		t.Fatal(err)
	}
	writes := w.writes()
	if len(writes) != 1 || writes[0].method != "POST" || writes[0].path != "/api/v4/projects/team%2Frepository/merge_trains/merge_requests/1" ||
		writes[0].body["sha"] != w.head || writes[0].body["auto_merge"] != true || len(writes[0].body) != 2 {
		t.Fatalf("writes %+v", writes)
	}
	if authorizations == 0 {
		t.Fatal("not authorized")
	}
	if !must(w.connector.Pull(ctx, w.target(), credential, "1")).MergeQueued {
		t.Fatal("not queued")
	}
}

// provider-wire.test.ts: honors a late authority refusal after all provider preflight reads
func TestHonorsALateAuthorityRefusal(t *testing.T) {
	w := provider(t, cstore.ProviderGithub)
	pull := must(w.connector.Pull(context.Background(), w.target(), credential, "1"))
	err := w.connector.Merge(context.Background(), w.connection, credential, pull, []string{"test"}, func(context.Context) error {
		return domain.NewError(domain.Forbidden)
	})
	expectCode(t, err, domain.Forbidden)
	if len(w.writes()) != 0 {
		t.Fatalf("wrote %v", w.writes())
	}
}
