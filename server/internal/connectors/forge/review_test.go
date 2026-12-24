package forge

import (
	"context"
	"encoding/json"
	"io"
	"net/http"
	"net/http/httptest"
	"slices"
	"sort"
	"strings"
	"sync"
	"testing"

	"github.com/haandol/milo/server/internal/connectors/git"
	"github.com/haandol/milo/server/internal/connectors/providerhttp"
	"github.com/haandol/milo/server/internal/connectors/source"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/reviewtier"
)

type recorded struct {
	mu       sync.Mutex
	requests []request
}

func (r *recorded) list() []request {
	r.mu.Lock()
	defer r.mu.Unlock()
	return slices.Clone(r.requests)
}

func (r *recorded) posts() []string {
	var out []string
	for _, item := range r.list() {
		if item.method == "POST" {
			out = append(out, item.path)
		}
	}
	return out
}

// served is a loopback GitHub API answering routes by method and path (nil is a 404); every request is
// recorded with its path and query.
func served(t *testing.T, routes func(method, path string) any) (*Connector, cstore.SourceConnection, *recorded) {
	record := &recorded{}
	server := httptest.NewServer(http.HandlerFunc(func(rw http.ResponseWriter, r *http.Request) {
		content, _ := io.ReadAll(r.Body)
		body := map[string]any{}
		if len(content) > 0 {
			_ = json.Unmarshal(content, &body)
		}
		path := r.URL.EscapedPath()
		if r.URL.RawQuery != "" {
			path += "?" + r.URL.RawQuery
		}
		record.mu.Lock()
		record.requests = append(record.requests, request{method: r.Method, path: path, body: body})
		record.mu.Unlock()
		answer := routes(r.Method, r.URL.EscapedPath())
		rw.Header().Set("content-type", "application/json")
		if answer == nil {
			rw.WriteHeader(404)
			answer = map[string]any{}
		}
		_ = json.NewEncoder(rw).Encode(answer)
	}))
	t.Cleanup(server.Close)
	origin := server.URL
	yes, no := true, false
	connection := cstore.SourceConnection{
		Provider: cstore.ProviderGithub, Origin: origin, Repository: "team/repository", RepositoryID: "github:" + origin + ":1",
		CloneURL: "https://github.com/team/repository.git", Branch: "main", CredentialID: "fixture",
		Capabilities: cstore.Capabilities{Read: &yes, Publish: &yes, Checks: &yes, Merge: &no, Reasons: []string{}},
	}
	return New(providerhttp.New([]string{origin}, true), git.New([]string{"github.com"})), connection, record
}

// provider-wire.test.ts: reads the failed named check runs of the head with their output and failure annotations only
func TestReadsTheFailureTextOfTheNamedFailedCheckRuns(t *testing.T) {
	head := sha("ci-failure-head")
	connector, connection, record := served(t, func(_, path string) any {
		switch path {
		case "/repos/team/repository/commits/" + head + "/check-runs":
			return map[string]any{"check_runs": []any{
				map[string]any{"id": 7, "name": "test", "conclusion": "failure",
					"output": map[string]any{"title": "Tests failed", "summary": "1 failing", "text": nil, "annotations_count": 2}},
				map[string]any{"id": 8, "name": "lint", "conclusion": "failure", "output": map[string]any{"title": "Lint failed", "annotations_count": 0}},
				map[string]any{"id": 9, "name": "build", "conclusion": "success", "output": map[string]any{"title": "Built"}},
			}}
		case "/repos/team/repository/check-runs/7/annotations":
			return []any{
				map[string]any{"path": "src/order.ts", "start_line": 3, "annotation_level": "failure", "message": "expected 2, got 1"},
				map[string]any{"path": "src/order.ts", "start_line": 9, "annotation_level": "warning", "message": "unused value"},
			}
		}
		return nil
	})
	failures := must(connector.CIFailures(context.Background(), connection, credential, &cstore.RemotePull{HeadSHA: head}, []string{"test", "build"}))
	// Only the named check runs that failed; a warning annotation is not failure text.
	if !slices.Equal(failures, []source.CIFailure{{Name: "test", Text: "Tests failed\n1 failing\nsrc/order.ts:3 expected 2, got 1"}}) {
		t.Fatalf("failures %+v", failures)
	}
	var paths []string
	for _, r := range record.list() {
		paths = append(paths, r.path)
	}
	if !slices.Equal(paths, []string{
		"/repos/team/repository/commits/" + head + "/check-runs?per_page=100",
		"/repos/team/repository/check-runs/7/annotations?per_page=20",
	}) {
		t.Fatalf("requests %v", paths)
	}
}

// provider-wire.test.ts: re-runs the failed jobs of each GitHub Actions run behind the named failed checks, and answers their names
func TestRerunsTheFailedJobsBehindTheNamedFailedChecks(t *testing.T) {
	head := sha("rerun-head")
	actions := map[string]any{"id": 15368, "slug": "github-actions"}
	job := func(run, id string) string {
		return "https://github.com/team/repository/actions/runs/" + run + "/job/" + id
	}
	connector, connection, record := served(t, func(method, path string) any {
		if method == "POST" {
			return map[string]any{}
		}
		if path == "/repos/team/repository/commits/"+head+"/check-runs" {
			return map[string]any{"total_count": 4, "check_runs": []any{
				map[string]any{"id": 11, "name": "test", "conclusion": "failure", "app": actions, "details_url": job("500", "11")},
				map[string]any{"id": 12, "name": "lint", "conclusion": "failure", "app": actions, "details_url": job("600", "12")},
				// Another app's check cannot be re-run by Milo, and a passing check is not re-run.
				map[string]any{"id": 13, "name": "external", "conclusion": "failure", "app": map[string]any{"id": 9, "slug": "other-ci"},
					"details_url": "https://ci.example.test/13"},
				map[string]any{"id": 14, "name": "build", "conclusion": "success", "app": actions, "details_url": job("700", "14")},
			}}
		}
		return nil
	})
	pull := &cstore.RemotePull{HeadSHA: head}
	authorized := 0
	answered := must(connector.RerunChecks(context.Background(), connection, credential, pull, []string{"test", "lint", "external", "build"}, counting(&authorized)))
	sort.Strings(answered)
	if !slices.Equal(answered, []string{"lint", "test"}) {
		t.Fatalf("re-ran %v", answered)
	}
	if !slices.Equal(record.posts(), []string{
		"/repos/team/repository/actions/runs/500/rerun-failed-jobs",
		"/repos/team/repository/actions/runs/600/rerun-failed-jobs",
	}) {
		t.Fatalf("posts %v", record.posts())
	}
	if authorized != 2 {
		t.Fatalf("authorized %d", authorized)
	}
	// Without authority nothing is re-run.
	record.mu.Lock()
	record.requests = nil
	record.mu.Unlock()
	_, err := connector.RerunChecks(context.Background(), connection, credential, pull, []string{"test"}, func(context.Context) error {
		return domain.NewError(domain.Forbidden)
	})
	expectCode(t, err, domain.Forbidden)
	if len(record.posts()) != 0 {
		t.Fatalf("posts %v", record.posts())
	}
}

// A check run that ended skipped or neutral passed; even when named, it is never re-run, nor read for failure
// text, while the failed one beside it is.
func TestNeverRerunsOrReadsFailuresOfSkippedOrNeutralChecks(t *testing.T) {
	head := sha("skipped-head")
	actions := map[string]any{"id": 15368, "slug": "github-actions"}
	job := func(run, id string) string {
		return "https://github.com/team/repository/actions/runs/" + run + "/job/" + id
	}
	connector, connection, record := served(t, func(method, path string) any {
		if method == "POST" {
			return map[string]any{}
		}
		if path == "/repos/team/repository/commits/"+head+"/check-runs" {
			return map[string]any{"total_count": 3, "check_runs": []any{
				map[string]any{"id": 21, "name": "docs", "status": "completed", "conclusion": "skipped", "app": actions,
					"details_url": job("800", "21"), "output": map[string]any{"title": "Skipped", "annotations_count": 0}},
				map[string]any{"id": 22, "name": "lint", "status": "completed", "conclusion": "neutral", "app": actions,
					"details_url": job("900", "22"), "output": map[string]any{"title": "Neutral", "annotations_count": 0}},
				map[string]any{"id": 23, "name": "test", "status": "completed", "conclusion": "failure", "app": actions,
					"details_url": job("950", "23"), "output": map[string]any{"title": "Tests failed", "annotations_count": 0}},
			}}
		}
		return nil
	})
	pull := &cstore.RemotePull{HeadSHA: head}
	authorized := 0
	names := []string{"docs", "lint", "test"}
	answered := must(connector.RerunChecks(context.Background(), connection, credential, pull, names, counting(&authorized)))
	if !slices.Equal(answered, []string{"test"}) {
		t.Fatalf("re-ran %v", answered)
	}
	if !slices.Equal(record.posts(), []string{"/repos/team/repository/actions/runs/950/rerun-failed-jobs"}) {
		t.Fatalf("posts %v", record.posts())
	}
	failures := must(connector.CIFailures(context.Background(), connection, credential, pull, names))
	if len(failures) != 1 || failures[0].Name != "test" {
		t.Fatalf("failure text %+v, want only test's", failures)
	}
}

// A check run that was cancelled or timed out fails a required check like a failure, so its jobs are re-run
// too; one still running has no conclusion and is not.
func TestRerunsCancelledAndTimedOutChecksLikeFailures(t *testing.T) {
	head := sha("cancelled-head")
	actions := map[string]any{"id": 15368, "slug": "github-actions"}
	job := func(run, id string) string {
		return "https://github.com/team/repository/actions/runs/" + run + "/job/" + id
	}
	connector, connection, record := served(t, func(method, path string) any {
		if method == "POST" {
			return map[string]any{}
		}
		if path == "/repos/team/repository/commits/"+head+"/check-runs" {
			return map[string]any{"total_count": 3, "check_runs": []any{
				map[string]any{"id": 31, "name": "test", "status": "completed", "conclusion": "cancelled", "app": actions,
					"details_url": job("1100", "31")},
				map[string]any{"id": 32, "name": "lint", "status": "completed", "conclusion": "timed_out", "app": actions,
					"details_url": job("1200", "32")},
				map[string]any{"id": 33, "name": "build", "status": "in_progress", "conclusion": nil, "app": actions,
					"details_url": job("1300", "33")},
			}}
		}
		return nil
	})
	pull := &cstore.RemotePull{HeadSHA: head}
	authorized := 0
	answered := must(connector.RerunChecks(context.Background(), connection, credential, pull, []string{"test", "lint", "build"}, counting(&authorized)))
	sort.Strings(answered)
	if !slices.Equal(answered, []string{"lint", "test"}) {
		t.Fatalf("re-ran %v", answered)
	}
	posts := record.posts()
	sort.Strings(posts)
	if !slices.Equal(posts, []string{
		"/repos/team/repository/actions/runs/1100/rerun-failed-jobs",
		"/repos/team/repository/actions/runs/1200/rerun-failed-jobs",
	}) {
		t.Fatalf("posts %v", posts)
	}
}

// provider-wire.test.ts: reads an approval dismissed later as dismissed, so it never counts. The approval
// count itself is the approval rules' (countApprovals); here the review state the connector answers is
// checked: each user's latest review, in the order they first reviewed.
func TestReadsALaterDismissedApprovalAsDismissed(t *testing.T) {
	head := sha("review-head")
	user := func(id int) map[string]any { return map[string]any{"id": id, "type": "User"} }
	connector, connection, _ := served(t, func(_, path string) any {
		switch path {
		case "/repos/team/repository/pulls/1":
			return map[string]any{"number": 1, "head": map[string]any{"sha": head}, "commits": 1}
		case "/repos/team/repository/pulls/1/reviews":
			return []any{
				map[string]any{"user": user(101), "state": "APPROVED", "commit_id": head},
				map[string]any{"user": user(303), "state": "APPROVED", "commit_id": head},
				map[string]any{"user": user(303), "state": "DISMISSED", "commit_id": head},
				map[string]any{"user": user(404), "state": "APPROVED", "commit_id": head},
				map[string]any{"user": user(404), "state": "CHANGES_REQUESTED", "commit_id": head},
			}
		case "/repos/team/repository/pulls/1/commits":
			return []any{map[string]any{"sha": head, "author": map[string]any{"id": 900, "type": "User"},
				"commit": map[string]any{"author": map[string]any{"email": "milo@example.test"}}}}
		case "/repos/team/repository/pulls/1/requested_reviewers":
			return map[string]any{"users": []any{}}
		}
		return nil
	})
	state := must(connector.ReviewState(context.Background(), connection, credential, &cstore.RemotePull{RemoteID: "1", HeadSHA: head}, []string{head}))
	want := []source.PullReview{
		{Identity: "101", State: source.Approved, SHA: &head},
		{Identity: "303", State: source.Dismissed, SHA: &head},
		{Identity: "404", State: source.ChangesRequested, SHA: &head},
	}
	if len(state.Reviews) != len(want) {
		t.Fatalf("reviews %+v", state.Reviews)
	}
	for i, review := range state.Reviews {
		if review.Identity != want[i].Identity || review.State != want[i].State || review.SHA == nil || *review.SHA != head || review.Bot {
			t.Fatalf("review %d %+v", i, review)
		}
	}
	if !state.Complete || len(state.Commits) != 1 || *state.Commits[0].AuthorIdentity != "900" || *state.Commits[0].AuthorEmail != "milo@example.test" {
		t.Fatalf("state %+v", state)
	}
}

// provider-wire.test.ts: lists each pull request commit with its parents in order, and none when GitHub names none
func TestListsEachCommitWithItsParents(t *testing.T) {
	baseCommit, milo, merge, side := sha("parents-base"), sha("parents-milo"), sha("parents-merge"), sha("parents-side")
	commit := func(id string, parents ...string) map[string]any {
		entry := map[string]any{"sha": id, "author": map[string]any{"id": 900, "type": "User"},
			"commit": map[string]any{"author": map[string]any{"email": "a@example.test"}}}
		if parents != nil {
			var list []any
			for _, parent := range parents {
				list = append(list, map[string]any{"sha": parent, "url": "https://api.github.com/x"})
			}
			entry["parents"] = list
		}
		return entry
	}
	connector, connection, _ := served(t, func(_, path string) any {
		switch path {
		case "/repos/team/repository/pulls/1":
			return map[string]any{"number": 1, "head": map[string]any{"sha": merge}, "commits": 3}
		case "/repos/team/repository/pulls/1/reviews":
			return []any{}
		case "/repos/team/repository/pulls/1/commits":
			return []any{commit(milo, baseCommit), commit(side), commit(merge, milo, side)}
		case "/repos/team/repository/pulls/1/requested_reviewers":
			return map[string]any{"users": []any{}}
		}
		return nil
	})
	state := must(connector.ReviewState(context.Background(), connection, credential, &cstore.RemotePull{RemoteID: "1", HeadSHA: merge}, nil))
	if len(state.Commits) != 3 ||
		state.Commits[0].SHA != milo || !slices.Equal(state.Commits[0].Parents, []string{baseCommit}) ||
		state.Commits[1].SHA != side || state.Commits[1].Parents != nil ||
		state.Commits[2].SHA != merge || !slices.Equal(state.Commits[2].Parents, []string{milo, side}) {
		t.Fatalf("commits %+v", state.Commits)
	}
}

// labels is the github() fixture of github-tier-label.test.ts: a GitHub API answering the reads of one open
// pull request and keeping its labels, requested reviewers and comments.
type labels struct {
	mu        sync.Mutex
	head      string
	labels    []string
	requested []map[string]any
	writes    []request
	viewer    int
	comments  []map[string]any
	connector *Connector
	conn      cstore.SourceConnection
}

func (l *labels) state() []request {
	l.mu.Lock()
	defer l.mu.Unlock()
	return slices.Clone(l.writes)
}

func labelFixture(t *testing.T) *labels {
	l := &labels{head: sha("label-head"), viewer: 909}
	labelObjects := func() []any {
		out := []any{}
		for _, name := range l.labels {
			out = append(out, map[string]any{"name": name})
		}
		return out
	}
	server := httptest.NewServer(http.HandlerFunc(func(rw http.ResponseWriter, r *http.Request) {
		content, _ := io.ReadAll(r.Body)
		l.mu.Lock()
		defer l.mu.Unlock()
		path := r.URL.Path
		answer := func(value any, status int) {
			rw.Header().Set("content-type", "application/json")
			rw.Header().Set("x-oauth-scopes", "repo")
			rw.WriteHeader(status)
			_ = json.NewEncoder(rw).Encode(value)
		}
		ok := func(value any) { answer(value, 200) }
		repo := "/repos/team/repository"
		if r.Method == "POST" && path == repo+"/issues/1/labels" {
			var body struct{ Labels []string }
			_ = json.Unmarshal(content, &body)
			var raw map[string]any
			_ = json.Unmarshal(content, &raw)
			l.writes = append(l.writes, request{method: "POST", path: path, body: raw})
			for _, label := range body.Labels {
				if !slices.Contains(l.labels, label) {
					l.labels = append(l.labels, label)
				}
			}
			ok(labelObjects())
			return
		}
		if removed, found := strings.CutPrefix(path, repo+"/issues/1/labels/"); found && r.Method == "DELETE" && removed != "" {
			l.writes = append(l.writes, request{method: "DELETE", path: path})
			l.labels = slices.DeleteFunc(l.labels, func(label string) bool { return label == removed })
			ok(labelObjects())
			return
		}
		if path == repo+"/pulls/1/requested_reviewers" {
			if r.Method == "GET" {
				users := []any{}
				for _, user := range l.requested {
					users = append(users, user)
				}
				ok(map[string]any{"users": users, "teams": []any{}})
				return
			}
			if r.Method == "DELETE" {
				var body struct{ Reviewers []string }
				_ = json.Unmarshal(content, &body)
				var raw map[string]any
				_ = json.Unmarshal(content, &raw)
				l.writes = append(l.writes, request{method: "DELETE", path: path, body: raw})
				l.requested = slices.DeleteFunc(l.requested, func(user map[string]any) bool {
					return slices.Contains(body.Reviewers, user["login"].(string))
				})
				ok(map[string]any{})
				return
			}
		}
		if r.Method != "GET" {
			answer(map[string]any{"error": "Unexpected write"}, 404)
			return
		}
		switch {
		case path == repo+"/pulls/1":
			ok(map[string]any{"number": 1, "html_url": "https://github.com/team/repository/pull/1",
				"head": map[string]any{"sha": l.head, "ref": "milo/test"}, "base": map[string]any{"sha": base, "ref": "main"},
				"state": "open", "merged_at": nil, "merge_commit_sha": nil, "draft": false, "title": "Fix", "changed_files": 1,
				"labels": labelObjects(), "mergeable": true, "mergeable_state": "clean", "auto_merge": nil})
		case path == repo+"/branches/main":
			ok(map[string]any{"commit": map[string]any{"sha": base}})
		case path == repo+"/pulls/1/files":
			ok([]any{map[string]any{"filename": "docs/guide.md", "status": "modified", "additions": 1, "deletions": 1, "patch": "-eror\n+error"}})
		case path == "/user":
			ok(map[string]any{"id": l.viewer, "login": "milo-bot"})
		case path == repo+"/issues/1/comments":
			list := []any{}
			for _, comment := range l.comments {
				list = append(list, comment)
			}
			ok(list)
		case strings.HasSuffix(path, "/check-runs"):
			ok(map[string]any{"total_count": 0, "check_runs": []any{}})
		case strings.HasSuffix(path, "/reviews"), strings.HasSuffix(path, "/comments"):
			ok([]any{})
		default:
			answer(map[string]any{"error": "Unexpected path"}, 404)
		}
	}))
	t.Cleanup(server.Close)
	origin := server.URL
	l.connector = New(providerhttp.New([]string{origin}, true), git.New([]string{"github.com"}))
	yes := true
	strategy := cstore.ProtectedHead
	l.conn = cstore.SourceConnection{
		Provider: cstore.ProviderGithub, Origin: origin, Repository: "team/repository", RepositoryID: "github:" + origin + ":1",
		CloneURL: "https://github.com/team/repository.git", Branch: "main", CredentialID: "fixture",
		Capabilities: cstore.Capabilities{Read: &yes, Publish: &yes, Checks: &yes, Merge: &yes, MergeStrategy: &strategy, Reasons: []string{}},
	}
	return l
}

func (l *labels) pull() *cstore.RemotePull {
	return must(l.connector.Pull(context.Background(), source.Target{SourceConnection: l.conn}, credential, "1"))
}

func tier(t reviewtier.Tier) *reviewtier.Tier { return &t }

func sorted(list []string) []string {
	out := slices.Clone(list)
	slices.Sort(out)
	return out
}

// github-tier-label.test.ts: replaces the earlier Milo tier label and keeps every label a person put on the pull request
func TestReplacesTheEarlierTierLabelAndKeepsPeoplesLabels(t *testing.T) {
	l := labelFixture(t)
	l.labels = []string{"keep-human-label", "milo:review-high", "needs-design"}
	authorized := 0
	ctx := context.Background()
	if err := l.connector.SetTierLabel(ctx, l.conn, credential, l.pull(), tier(reviewtier.Medium), counting(&authorized)); err != nil {
		t.Fatal(err)
	}
	writes := l.state()
	if len(writes) != 2 || writes[0].method != "POST" || writes[0].path != "/repos/team/repository/issues/1/labels" ||
		!equalJSON(writes[0].body, map[string]any{"labels": []string{"milo:review-medium"}}) ||
		writes[1].method != "DELETE" || writes[1].path != "/repos/team/repository/issues/1/labels/milo:review-high" || writes[1].body != nil {
		t.Fatalf("writes %+v", writes)
	}
	if authorized == 0 {
		t.Fatal("not authorized")
	}
	if !slices.Equal(sorted(l.labels), []string{"keep-human-label", "milo:review-medium", "needs-design"}) {
		t.Fatalf("labels %v", l.labels)
	}
	// Withdrawing the tier removes the Milo label only.
	if err := l.connector.SetTierLabel(ctx, l.conn, credential, l.pull(), nil, counting(&authorized)); err != nil {
		t.Fatal(err)
	}
	if !slices.Equal(sorted(l.labels), []string{"keep-human-label", "needs-design"}) {
		t.Fatalf("labels %v", l.labels)
	}
	// The label in place is not written again.
	l.labels = append(l.labels, "milo:review-low")
	count := len(l.state())
	if err := l.connector.SetTierLabel(ctx, l.conn, credential, l.pull(), tier(reviewtier.Low), counting(&authorized)); err != nil {
		t.Fatal(err)
	}
	if len(l.state()) != count {
		t.Fatalf("wrote again: %+v", l.state()[count:])
	}
}

// github-tier-label.test.ts: replaces every tier label a person attached with Milo's judgment and keeps their other labels
func TestReplacesEveryTierLabelAPersonAttached(t *testing.T) {
	l := labelFixture(t)
	l.labels = []string{"keep-human-label", "milo:review-low", "milo:review-medium", "needs-design"}
	if err := l.connector.SetTierLabel(context.Background(), l.conn, credential, l.pull(), tier(reviewtier.High), allow); err != nil {
		t.Fatal(err)
	}
	if got := methodsAndPaths(l.state()); !slices.Equal(got, []string{
		"POST /repos/team/repository/issues/1/labels",
		"DELETE /repos/team/repository/issues/1/labels/milo:review-low",
		"DELETE /repos/team/repository/issues/1/labels/milo:review-medium",
	}) {
		t.Fatalf("writes %v", got)
	}
	if !slices.Equal(sorted(l.labels), []string{"keep-human-label", "milo:review-high", "needs-design"}) {
		t.Fatalf("labels %v", l.labels)
	}
}

// github-tier-label.test.ts: refuses a head that moved since the judgment before authorizing or writing
func TestTierLabelRefusesAMovedHead(t *testing.T) {
	l := labelFixture(t)
	l.labels = []string{"keep-human-label"}
	judged := l.pull()
	l.head = sha("a person pushed")
	authorized := 0
	expectCode(t, l.connector.SetTierLabel(context.Background(), l.conn, credential, judged, tier(reviewtier.High), counting(&authorized)), domain.Conflict)
	if authorized != 0 || len(l.state()) != 0 || !slices.Equal(l.labels, []string{"keep-human-label"}) {
		t.Fatalf("authorized %d, writes %v, labels %v", authorized, l.state(), l.labels)
	}
}

// github-tier-label.test.ts: removes only the reviewers Milo requested that are still requested, keeping a person's request
func TestWithdrawsOnlyTheReviewersMiloRequested(t *testing.T) {
	l := labelFixture(t)
	// Milo asked 101 and 303; 303 has reviewed since, and a person asked 202.
	l.requested = []map[string]any{{"id": 101, "login": "alice"}, {"id": 202, "login": "carol"}}
	authorized := 0
	pull := l.pull()
	if err := l.connector.WithdrawReview(context.Background(), l.conn, credential, pull, []string{"101", "303"}, counting(&authorized)); err != nil {
		t.Fatal(err)
	}
	writes := l.state()
	if len(writes) != 1 || writes[0].method != "DELETE" || writes[0].path != "/repos/team/repository/pulls/1/requested_reviewers" ||
		!equalJSON(writes[0].body, map[string]any{"reviewers": []string{"alice"}}) {
		t.Fatalf("writes %+v", writes)
	}
	if authorized == 0 || len(l.requested) != 1 || l.requested[0]["login"] != "carol" {
		t.Fatalf("authorized %d, requested %v", authorized, l.requested)
	}
	// Nothing of Milo's is requested any more: nothing is written.
	if err := l.connector.WithdrawReview(context.Background(), l.conn, credential, pull, []string{"101"}, allow); err != nil {
		t.Fatal(err)
	}
	if len(l.state()) != 1 {
		t.Fatalf("wrote again: %+v", l.state())
	}
}

// github-tier-label.test.ts: refuses a head that moved since before authorizing or writing
func TestWithdrawalRefusesAMovedHead(t *testing.T) {
	l := labelFixture(t)
	l.requested = []map[string]any{{"id": 101, "login": "alice"}}
	pull := l.pull()
	l.head = sha("a person pushed again")
	authorized := 0
	expectCode(t, l.connector.WithdrawReview(context.Background(), l.conn, credential, pull, []string{"101"}, counting(&authorized)), domain.Conflict)
	if authorized != 0 || len(l.state()) != 0 {
		t.Fatalf("authorized %d, writes %v", authorized, l.state())
	}
}

// github-tier-label.test.ts: finds only the comment the connection's own account wrote, never a person's comment with the same text
func TestFindsOnlyTheTierCommentTheConnectionWrote(t *testing.T) {
	l := labelFixture(t)
	body := reviewtier.TierCommentMarker + "\n## Milo 리뷰 등급: low · 필요 사람 승인 0명"
	// A person pasted Milo's marker and the very text Milo would write.
	l.comments = []map[string]any{{"id": 11, "body": body, "user": map[string]any{"id": 202, "login": "carol"}}}
	pull := l.pull()
	if found := must(l.connector.TierComment(context.Background(), l.conn, credential, pull)); found != nil {
		t.Fatalf("found %+v", found)
	}
	// Milo's own comment, written by the connection's account, is the one found.
	l.comments = append(l.comments, map[string]any{"id": 12, "body": body, "user": map[string]any{"id": l.viewer, "login": "milo-bot"}})
	found := must(l.connector.TierComment(context.Background(), l.conn, credential, pull))
	if found == nil || *found != (source.TierComment{ID: "12", Body: body}) {
		t.Fatalf("found %+v", found)
	}
	if len(l.state()) != 0 {
		t.Fatalf("writes %v", l.state())
	}
}
