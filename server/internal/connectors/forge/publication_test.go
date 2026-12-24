package forge

import (
	"context"
	"encoding/json"
	"io"
	"net/http"
	"net/http/httptest"
	"net/url"
	"regexp"
	"slices"
	"strconv"
	"strings"
	"sync"
	"testing"

	"github.com/haandol/milo/server/internal/connectors/git"
	"github.com/haandol/milo/server/internal/connectors/internal/gittest"
	"github.com/haandol/milo/server/internal/connectors/providerhttp"
	"github.com/haandol/milo/server/internal/connectors/source"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
)

type fakePull struct {
	number      int
	branch      string
	title, body string
	draft       bool
	state       string
	merged      bool
	// head is the last head the fixture showed.
	head string
	// author is who opened it; nil for the connection's own account, milo-bot.
	author map[string]any
}

// githubViewer is the account the fixture token authenticates as.
var githubViewer = map[string]any{"id": 7, "login": "milo-bot"}

// publication is the githubPublication() fixture: a GitHub REST and GraphQL substitute whose pull requests
// live on a real Git remote served on loopback: heads are the pushed branch refs and PR files are the
// merge-base...head comparison.
type publication struct {
	t *testing.T
	*gittest.Remote
	mu          sync.Mutex
	pulls       []*fakePull
	requests    []request
	ignoreDraft bool
	lose        map[string]bool
	repository  *git.Repository
	connector   *Connector
	connection  cstore.SourceConnection
}

func githubPublication(t *testing.T) *publication {
	remote := gittest.New(t, map[string]string{
		"docs/guide.md": "Order lookup guide has a spelling eror.\n",
		"src/order.ts":  "export const total = 1\n",
	}, nil)
	p := &publication{t: t, Remote: remote, lose: map[string]bool{}}
	view := func(pull *fakePull) map[string]any {
		output, _ := gittest.TryGit(remote.Remote, "diff", "--name-only", "main...refs/heads/"+pull.branch)
		files := []any{}
		for _, line := range strings.Split(output, "\n") {
			if line != "" {
				files = append(files, line)
			}
		}
		var head any
		if ref := remote.Ref(pull.branch); ref != "" {
			head, pull.head = ref, ref
		} else if pull.state == "closed" && pull.head != "" {
			// GitHub keeps a closed pull request's head after its branch is deleted.
			head = pull.head
		}
		var mergedAt any
		if pull.merged {
			mergedAt = "2026-11-20T00:00:00Z"
		}
		return map[string]any{
			"number": pull.number, "node_id": "PR_" + strconv.Itoa(pull.number),
			"html_url": "https://github.com/team/repository/pull/" + strconv.Itoa(pull.number),
			"head":     map[string]any{"sha": head, "ref": pull.branch}, "base": map[string]any{"ref": "main"},
			"state": pull.state, "merged_at": mergedAt, "draft": pull.draft, "title": pull.title,
			"changed_files": len(files), "labels": []any{}, "mergeable": true, "mergeable_state": "clean", "auto_merge": nil,
			"files": files,
		}
	}
	pullNumber := regexp.MustCompile(`^/repos/team/repository/pulls/(\d+)`)
	comments := regexp.MustCompile(`^/repos/team/repository/issues/\d+/comments$`)
	mutations := regexp.MustCompile(`(convertPullRequestToDraft|markPullRequestReadyForReview)`)
	server := httptest.NewServer(http.HandlerFunc(func(rw http.ResponseWriter, r *http.Request) {
		content, _ := io.ReadAll(r.Body)
		p.mu.Lock()
		defer p.mu.Unlock()
		method, path := r.Method, r.URL.EscapedPath()
		body := map[string]any{}
		if len(content) > 0 {
			_ = json.Unmarshal(content, &body)
		}
		p.requests = append(p.requests, request{method: method, path: path, body: body})
		answer := func(value any, status int) {
			rw.Header().Set("content-type", "application/json")
			rw.Header().Set("x-oauth-scopes", "repo")
			rw.WriteHeader(status)
			_ = json.NewEncoder(rw).Encode(value)
		}
		ok := func(value any) { answer(value, 200) }
		// lost performs the named write, then drops the connection before the answer.
		lost := func(name string, value any, status int) {
			if p.lose[name] {
				delete(p.lose, name)
				connection, _, _ := rw.(http.Hijacker).Hijack()
				connection.Close()
				return
			}
			answer(value, status)
		}
		repo := "/repos/team/repository"
		var pull *fakePull
		if m := pullNumber.FindStringSubmatch(path); m != nil {
			n, _ := strconv.Atoi(m[1])
			for _, item := range p.pulls {
				if item.number == n {
					pull = item
				}
			}
		}
		switch {
		case path == repo:
			ok(map[string]any{"id": 1, "full_name": "team/repository", "clone_url": "https://github.com/team/repository.git",
				"private": true, "permissions": map[string]any{"push": true}})
		case path == "/user":
			ok(githubViewer)
		case path == repo+"/branches/main":
			ok(map[string]any{"commit": map[string]any{"sha": remote.Ref("main")}})
		case strings.HasPrefix(path, repo+"/branches/") && path != repo+"/branches/main" && !strings.HasSuffix(path, "/protection"):
			name, _ := url.PathUnescape(strings.TrimPrefix(path, repo+"/branches/"))
			if ref := remote.Ref(name); ref != "" {
				ok(map[string]any{"commit": map[string]any{"sha": ref}})
				return
			}
			answer(map[string]any{}, 404)
		case strings.HasPrefix(path, repo+"/git/refs/heads/") && method == "DELETE":
			name := strings.TrimPrefix(path, repo+"/git/refs/heads/")
			if remote.Ref(name) == "" {
				answer(map[string]any{}, 422)
				return
			}
			_, _ = gittest.TryGit(remote.Remote, "update-ref", "-d", "refs/heads/"+name)
			rw.WriteHeader(204)
		case path == repo+"/branches/main/protection":
			answer(map[string]any{}, 404)
		case strings.HasPrefix(path, repo+"/commits/"):
			ok(map[string]any{"total_count": 0, "check_runs": []any{}})
		case path == repo+"/pulls" && method == "GET":
			if r.URL.Query().Get("page") != "1" {
				ok([]any{})
				return
			}
			head := r.URL.Query().Get("head")
			list := []any{}
			for _, item := range p.pulls {
				if "team:"+item.branch != head {
					continue
				}
				user := item.author
				if user == nil {
					user = githubViewer
				}
				var mergedAt any
				if item.merged {
					mergedAt = "2026-11-20T00:00:00Z"
				}
				list = append(list, map[string]any{"number": item.number, "head": map[string]any{"ref": item.branch},
					"state": item.state, "merged_at": mergedAt, "user": user})
			}
			ok(list)
		case path == repo+"/pulls" && method == "POST":
			branch, _ := body["head"].(string)
			if body["base"] != "main" || remote.Ref(branch) == "" {
				answer(map[string]any{}, 422)
				return
			}
			for _, item := range p.pulls {
				if item.branch == branch && item.state == "open" {
					answer(map[string]any{}, 422)
					return
				}
			}
			title, _ := body["title"].(string)
			text, _ := body["body"].(string)
			created := &fakePull{number: len(p.pulls) + 1, branch: branch, title: title, body: text,
				draft: body["draft"] == true && !p.ignoreDraft, state: "open"}
			p.pulls = append(p.pulls, created)
			lost("POST pulls", map[string]any{"number": created.number}, 201)
		case pull != nil && path == repo+"/pulls/"+strconv.Itoa(pull.number) && method == "PATCH":
			if pull.state != "open" {
				answer(map[string]any{}, 422)
				return
			}
			if state, ok := body["state"].(string); ok {
				pull.state = state
				lost("PATCH pull", view(pull), 200)
				return
			}
			pull.title, _ = body["title"].(string)
			pull.body, _ = body["body"].(string)
			lost("PATCH pull", view(pull), 200)
		case pull != nil && path == repo+"/pulls/"+strconv.Itoa(pull.number):
			ok(view(pull))
		case pull != nil && strings.HasSuffix(path, "/files"):
			if r.URL.Query().Get("page") != "1" {
				ok([]any{})
				return
			}
			list := []any{}
			for _, name := range view(pull)["files"].([]any) {
				list = append(list, map[string]any{"filename": name, "status": "modified", "additions": 1, "deletions": 1,
					"patch": "@@ -1 +1 @@\n-old\n+new"})
			}
			ok(list)
		case pull != nil && strings.HasSuffix(path, "/reviews"):
			ok([]any{})
		case comments.MatchString(path):
			ok([]any{})
		case path == "/graphql" && method == "POST":
			query, _ := body["query"].(string)
			mutation := mutations.FindString(query)
			variables, _ := body["variables"].(map[string]any)
			var target *fakePull
			for _, item := range p.pulls {
				if variables != nil && "PR_"+strconv.Itoa(item.number) == variables["id"] {
					target = item
				}
			}
			if mutation == "" || target == nil {
				ok(map[string]any{"errors": []any{map[string]any{"message": "not found"}}})
				return
			}
			target.draft = mutation == "convertPullRequestToDraft"
			lost("POST graphql", map[string]any{"data": map[string]any{mutation: map[string]any{
				"pullRequest": map[string]any{"id": "PR_" + strconv.Itoa(target.number), "isDraft": target.draft}}}}, 200)
		default:
			answer(map[string]any{"error": "Unexpected path"}, 404)
		}
	}))
	t.Cleanup(server.Close)
	origin := server.URL
	p.repository = git.New(nil)
	// Only the transport address is substituted. Production tree construction and Git pushes remain intact.
	p.repository.Remote = func(cstore.SourceConnection) (string, error) { return remote.URL, nil }
	p.connector = New(providerhttp.New([]string{origin}, true), p.repository)
	yes, no := true, false
	p.connection = cstore.SourceConnection{
		Provider: cstore.ProviderGithub, Origin: origin, Repository: "team/repository", RepositoryID: "github:" + origin + ":1",
		CloneURL: "https://github.com/team/repository.git", Branch: "main", CredentialID: "fixture",
		Capabilities: cstore.Capabilities{Read: &yes, Publish: &yes, Checks: &yes, Merge: &no, Reasons: []string{}},
	}
	return p
}

func (p *publication) input(edit func(*source.PublishInput)) source.PublishInput {
	content := "Order lookup guide has a spelling error.\n"
	input := source.PublishInput{
		TaskID: "task", Branch: "milo/task", BaseSHA: p.Base,
		Changes: []cstore.FileChange{{Path: "docs/guide.md", Content: &content, Encoding: cstore.Utf8}},
		Title:   "Fix spelling", Body: "Evidence first.", Draft: true,
	}
	if edit != nil {
		edit(&input)
	}
	return input
}

func (p *publication) publish(input source.PublishInput, authorize source.Authorize) (*cstore.RemotePull, error) {
	if authorize == nil {
		authorize = allow
	}
	return p.connector.Publish(context.Background(), p.connection, credential, input, authorize)
}

func (p *publication) writes() []request {
	p.mu.Lock()
	defer p.mu.Unlock()
	var out []request
	for _, r := range p.requests {
		if r.method != "GET" {
			out = append(out, r)
		}
	}
	return out
}

func (p *publication) reset() {
	p.mu.Lock()
	defer p.mu.Unlock()
	p.requests = nil
}

func (p *publication) git(args ...string) string { return gittest.Git(p.t, p.Remote.Remote, args...) }

func counting(count *int) source.Authorize {
	return func(context.Context) error {
		*count++
		return nil
	}
}

func filePaths(pull *cstore.RemotePull) []string {
	var paths []string
	for _, file := range pull.Files {
		paths = append(paths, file.Path)
	}
	return paths
}

func revised(content string) func(*source.PublishInput) {
	return func(input *source.PublishInput) {
		input.Changes = []cstore.FileChange{{Path: "docs/guide.md", Content: &content, Encoding: cstore.Utf8}}
	}
}

func methodsAndPaths(requests []request) []string {
	var out []string
	for _, r := range requests {
		out = append(out, r.method+" "+r.path)
	}
	return out
}

// provider-wire.test.ts: creates a Draft PR from the rechecked base and authorizes only right before the push and the request
func TestCreatesADraftPullFromTheRecheckedBase(t *testing.T) {
	p := githubPublication(t)
	type observation struct {
		branch string
		writes int
	}
	var observed []observation
	remote, err := p.publish(p.input(nil), func(context.Context) error {
		observed = append(observed, observation{p.Ref("milo/task"), len(p.writes())})
		return nil
	})
	if err != nil {
		t.Fatal(err)
	}
	// Repository, base branch and existing PR are read before the first authorization.
	var reads []string
	for _, r := range p.requests {
		if r.method != "GET" {
			break
		}
		reads = append(reads, r.path)
	}
	for _, want := range []string{"/repos/team/repository", "/repos/team/repository/branches/main", "/repos/team/repository/pulls"} {
		if !slices.Contains(reads, want) {
			t.Fatalf("%s was not read before writing: %v", want, reads)
		}
	}
	// The first authorization precedes the push; later ones precede the single PR creation request.
	if len(observed) == 0 || observed[0] != (observation{"", 0}) {
		t.Fatalf("observed %v", observed)
	}
	for _, item := range observed {
		if item.writes != 0 {
			t.Fatalf("authorized after a write: %v", observed)
		}
	}
	writes := p.writes()
	if len(writes) != 1 || writes[0].method != "POST" || writes[0].path != "/repos/team/repository/pulls" {
		t.Fatalf("writes %v", methodsAndPaths(writes))
	}
	if want := map[string]any{"title": "Fix spelling", "body": "Evidence first.", "head": "milo/task", "base": "main", "draft": true}; !equalJSON(writes[0].body, want) {
		t.Fatalf("body %v", writes[0].body)
	}
	if remote.RemoteID != "1" || remote.Branch != "milo/task" || !remote.Draft || remote.State != cstore.Open {
		t.Fatalf("remote %+v", remote)
	}
	if remote.HeadSHA != p.Ref("milo/task") || !slices.Equal(filePaths(remote), []string{"docs/guide.md"}) {
		t.Fatalf("remote head %s files %v", remote.HeadSHA, filePaths(remote))
	}
	if content := p.git("show", remote.HeadSHA+":docs/guide.md"); content != "Order lookup guide has a spelling error." {
		t.Fatalf("pushed %q", content)
	}
}

func equalJSON(a, b any) bool {
	x, _ := json.Marshal(a)
	y, _ := json.Marshal(b)
	return string(x) == string(y)
}

// provider-wire.test.ts: rejects a moved base before authorizing or writing anything
func TestRejectsAMovedBaseBeforeWriting(t *testing.T) {
	p := githubPublication(t)
	p.Land("docs/other.md", "merged elsewhere\n")
	authorized := 0
	_, err := p.publish(p.input(nil), counting(&authorized))
	expectCode(t, err, domain.Conflict)
	if authorized != 0 || len(p.writes()) != 0 || p.Ref("milo/task") != "" {
		t.Fatalf("authorized %d, writes %v, branch %q", authorized, p.writes(), p.Ref("milo/task"))
	}
}

// provider-wire.test.ts: refuses a replaced repository before authorizing or writing anything
func TestRefusesAReplacedRepositoryBeforeWriting(t *testing.T) {
	p := githubPublication(t)
	authorized := 0
	connection := p.connection
	connection.RepositoryID = "github:" + connection.Origin + ":2"
	_, err := p.connector.Publish(context.Background(), connection, credential, p.input(nil), counting(&authorized))
	expectCode(t, err, domain.ProviderDenied)
	if authorized != 0 || len(p.writes()) != 0 || p.Ref("milo/task") != "" {
		t.Fatalf("authorized %d, writes %v", authorized, p.writes())
	}
}

// provider-wire.test.ts: sends nothing when the clone fails, so the publication stays unsent
func TestSendsNothingWhenTheCloneFails(t *testing.T) {
	p := githubPublication(t)
	unreachable := "git://127.0.0.1:" + strconv.Itoa(gittest.ClosedPort(t)) + "/remote.git"
	p.repository.Remote = func(cstore.SourceConnection) (string, error) { return unreachable, nil }
	authorized := 0
	_, err := p.publish(p.input(nil), counting(&authorized))
	expectCode(t, err, domain.ProviderUnavailable)
	if authorized != 0 || len(p.writes()) != 0 || p.Ref("milo/task") != "" {
		t.Fatalf("authorized %d, writes %v", authorized, p.writes())
	}
}

// provider-wire.test.ts: updates the same open PR with PATCH and converts its draft state through GraphQL
func TestUpdatesTheSamePullAndConvertsItsDraftState(t *testing.T) {
	p := githubPublication(t)
	first := must(p.publish(p.input(nil), nil))
	p.reset()
	ready := must(p.publish(p.input(func(input *source.PublishInput) {
		input.ExpectedHead, input.Draft = &first.HeadSHA, false
		revised("Revised guide.\n")(input)
	}), nil))
	writes := p.writes()
	if !slices.Equal(methodsAndPaths(writes), []string{"PATCH /repos/team/repository/pulls/1", "POST /graphql"}) {
		t.Fatalf("writes %v", methodsAndPaths(writes))
	}
	if query, _ := writes[1].body["query"].(string); !strings.Contains(query, "markPullRequestReadyForReview") {
		t.Fatalf("query %q", query)
	}
	if !equalJSON(writes[1].body["variables"], map[string]any{"id": "PR_1"}) {
		t.Fatalf("variables %v", writes[1].body["variables"])
	}
	if ready.RemoteID != "1" || ready.Draft || ready.HeadSHA == first.HeadSHA {
		t.Fatalf("ready %+v", ready)
	}
	if parent := p.git("rev-parse", ready.HeadSHA+"^"); parent != first.HeadSHA {
		t.Fatalf("parent %s", parent)
	}
	// The same tested tree goes back to Draft without an empty commit.
	p.reset()
	back := must(p.publish(p.input(func(input *source.PublishInput) {
		input.ExpectedHead, input.Draft = &ready.HeadSHA, true
		revised("Revised guide.\n")(input)
	}), nil))
	if back.RemoteID != "1" || !back.Draft || back.HeadSHA != ready.HeadSHA {
		t.Fatalf("back %+v", back)
	}
	if query, _ := p.writes()[1].body["query"].(string); !strings.Contains(query, "convertPullRequestToDraft") {
		t.Fatalf("query %q", query)
	}
	if len(p.pulls) != 1 {
		t.Fatalf("%d pulls", len(p.pulls))
	}
}

// provider-wire.test.ts: shows only the candidate paths after updating a PR whose base moved
func TestShowsOnlyTheCandidatePathsAfterTheBaseMoved(t *testing.T) {
	p := githubPublication(t)
	first := must(p.publish(p.input(nil), nil))
	moved := p.Land("docs/other.md", "merged elsewhere\n")
	updated := must(p.publish(p.input(func(input *source.PublishInput) {
		input.BaseSHA, input.ExpectedHead = moved, &first.HeadSHA
	}), nil))
	if updated.RemoteID != "1" || updated.BaseSHA != moved || !slices.Equal(filePaths(updated), []string{"docs/guide.md"}) {
		t.Fatalf("updated %+v", updated)
	}
	if mergeBase := p.git("merge-base", "main", updated.HeadSHA); mergeBase != moved {
		t.Fatalf("merge base %s", mergeBase)
	}
}

// provider-wire.test.ts: refuses a PR head someone else moved without authorizing or writing
func TestRefusesAPullHeadSomeoneElseMoved(t *testing.T) {
	p := githubPublication(t)
	first := must(p.publish(p.input(nil), nil))
	tree := p.git("rev-parse", first.HeadSHA+"^{tree}")
	human := p.git("-c", "user.name=Human fixture", "-c", "user.email=human@localhost", "commit-tree", tree, "-p", first.HeadSHA, "-m", "Human follow-up")
	p.git("update-ref", "refs/heads/milo/task", human, first.HeadSHA)
	p.reset()
	authorized := 0
	_, err := p.publish(p.input(func(input *source.PublishInput) { input.ExpectedHead = &first.HeadSHA }), counting(&authorized))
	expectCode(t, err, domain.Conflict)
	if authorized != 0 || len(p.writes()) != 0 || p.Ref("milo/task") != human {
		t.Fatalf("authorized %d, writes %v", authorized, p.writes())
	}
}

// provider-wire.test.ts: never reuses the branch of a merged PR
func TestNeverReusesTheBranchOfAMergedPull(t *testing.T) {
	p := githubPublication(t)
	first := must(p.publish(p.input(nil), nil))
	p.pulls[0].state, p.pulls[0].merged = "closed", true
	p.reset()
	authorized := 0
	_, err := p.publish(p.input(func(input *source.PublishInput) { input.ExpectedHead = &first.HeadSHA }), counting(&authorized))
	expectCode(t, err, domain.Conflict)
	if authorized != 0 || len(p.writes()) != 0 || p.Ref("milo/task") != first.HeadSHA {
		t.Fatalf("authorized %d, writes %v", authorized, p.writes())
	}
}

// provider-wire.test.ts: lists every pull request of a branch, telling the one the token’s own account opened by its id, not its login
func TestListsEveryPullOfABranchByTheOpenersID(t *testing.T) {
	p := githubPublication(t)
	must(p.publish(p.input(nil), nil))
	p.pulls[0].state = "closed"
	// A person opens their own pull request from the branch, under a login that reads like Milo's.
	theirs := *p.pulls[0]
	theirs.number, theirs.state, theirs.author = 2, "open", map[string]any{"id": 9, "login": "milo-bot"}
	p.pulls = append([]*fakePull{&theirs}, p.pulls...)
	p.reset()
	pulls := must(p.connector.BranchPulls(context.Background(), p.connection, credential, "milo/task"))
	if !slices.Equal(pulls, []source.BranchPull{{RemoteID: "2", Milo: false}, {RemoteID: "1", Milo: true}}) {
		t.Fatalf("pulls %+v", pulls)
	}
	if other := must(p.connector.BranchPulls(context.Background(), p.connection, credential, "milo/other")); len(other) != 0 {
		t.Fatalf("other %+v", other)
	}
	if len(p.writes()) != 0 {
		t.Fatalf("writes %v", p.writes())
	}
}

// provider-wire.test.ts: updates Milo’s own open pull request by its id while a person’s %s one from its branch into another base is listed first, writing nothing to theirs
func TestUpdatesMilosOwnPullByItsIDWhileAPersonsIsListedFirst(t *testing.T) {
	for _, state := range []string{"open", "closed"} {
		t.Run(state, func(t *testing.T) {
			p := githubPublication(t)
			first := must(p.publish(p.input(nil), nil))
			// GitHub refuses a second open pull request only for the same head and base, and lists a branch's
			// pull requests newest first, so it answers the branch with the person's, also once it is closed.
			theirs := *p.pulls[0]
			theirs.number, theirs.title, theirs.body, theirs.state = 2, "Their own", "Theirs.", state
			theirs.author = map[string]any{"id": 9, "login": "a-person"}
			p.pulls = append([]*fakePull{&theirs}, p.pulls...)
			kept := theirs
			if found := must(p.connector.FindPull(context.Background(), source.Target{SourceConnection: p.connection}, credential, "milo/task")); found.RemoteID != "2" {
				t.Fatalf("found %s", found.RemoteID)
			}
			p.reset()
			authorized := 0
			updated := must(p.publish(p.input(func(input *source.PublishInput) {
				input.ExpectedHead, input.ExpectedPull, input.Title = &first.HeadSHA, source.Ptr("1"), "Fix again"
				revised("A second rewrite.\n")(input)
			}), counting(&authorized)))
			if authorized == 0 {
				t.Fatal("not authorized")
			}
			if updated.RemoteID != "1" || updated.State != cstore.Open || !updated.Draft || updated.HeadSHA == first.HeadSHA ||
				updated.HeadSHA != p.Ref("milo/task") {
				t.Fatalf("updated %+v", updated)
			}
			if parent := p.git("rev-parse", updated.HeadSHA+"^"); parent != first.HeadSHA {
				t.Fatalf("parent %s", parent)
			}
			if !slices.Equal(methodsAndPaths(p.writes()), []string{"PATCH /repos/team/repository/pulls/1"}) {
				t.Fatalf("writes %v", methodsAndPaths(p.writes()))
			}
			for _, pull := range p.pulls {
				if pull.number == 1 && pull.title != "Fix again" {
					t.Fatalf("Milo's pull title %q", pull.title)
				}
				if pull.number == 2 && (pull.title != kept.title || pull.body != kept.body || pull.state != kept.state || pull.draft != kept.draft) {
					t.Fatalf("their pull changed: %+v", pull)
				}
			}
		})
	}
}

// provider-wire.test.ts: refuses an update of Milo’s own pull request once a person closed it and opened their own from its branch, before authorizing or writing
func TestRefusesAnUpdateOfAClosedOwnPull(t *testing.T) {
	p := githubPublication(t)
	first := must(p.publish(p.input(nil), nil))
	p.pulls[0].state = "closed"
	theirs := *p.pulls[0]
	theirs.number, theirs.state, theirs.author = 2, "open", map[string]any{"id": 9, "login": "a"}
	p.pulls = append([]*fakePull{&theirs}, p.pulls...)
	p.reset()
	authorized := 0
	_, err := p.publish(p.input(func(input *source.PublishInput) {
		input.ExpectedHead, input.ExpectedPull = &first.HeadSHA, &first.RemoteID
	}), counting(&authorized))
	expectCode(t, err, domain.Conflict)
	if authorized != 0 || len(p.writes()) != 0 || p.Ref("milo/task") != first.HeadSHA {
		t.Fatalf("authorized %d, writes %v", authorized, p.writes())
	}
}

// provider-wire.test.ts: reports a PR whose draft state differs after the write as unknown
func TestReportsADraftStateThatDiffersAfterTheWriteAsUnknown(t *testing.T) {
	p := githubPublication(t)
	p.ignoreDraft = true
	authorized := 0
	_, err := p.publish(p.input(nil), counting(&authorized))
	expectCode(t, err, domain.OutcomeUnknown)
	posts := 0
	for _, r := range p.writes() {
		if r.method == "POST" {
			posts++
		}
	}
	if authorized == 0 || posts != 1 || len(p.pulls) != 1 {
		t.Fatalf("authorized %d, posts %d, pulls %d", authorized, posts, len(p.pulls))
	}
}

// provider-wire.test.ts: reads back a created PR whose response was lost without sending it again
func TestReadsBackACreatedPullWhoseAnswerWasLost(t *testing.T) {
	p := githubPublication(t)
	p.lose["POST pulls"] = true
	_, err := p.publish(p.input(nil), nil)
	expectCode(t, err, domain.OutcomeUnknown)
	if len(p.writes()) != 1 {
		t.Fatalf("writes %v", methodsAndPaths(p.writes()))
	}
	found := must(p.connector.FindPull(context.Background(), source.Target{SourceConnection: p.connection}, credential, "milo/task"))
	if found == nil || found.RemoteID != "1" || !found.Draft || found.HeadSHA != p.Ref("milo/task") ||
		!slices.Equal(filePaths(found), []string{"docs/guide.md"}) {
		t.Fatalf("found %+v", found)
	}
	if len(p.writes()) != 1 {
		t.Fatal("the creation was sent again")
	}
}
