package codecommit

import (
	"bytes"
	"context"
	"crypto/sha1"
	"encoding/base64"
	"encoding/hex"
	"encoding/json"
	"encoding/xml"
	"fmt"
	"io"
	"net/http"
	"net/http/httptest"
	"net/url"
	"sort"
	"strconv"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/aws/aws-sdk-go-v2/aws"
	"github.com/aws/smithy-go/encoding/cbor"

	"github.com/haandol/milo/server/internal/connectors/source"
	cstore "github.com/haandol/milo/server/internal/contract/store"
)

const (
	testOrigin    = "https://codecommit.ap-northeast-1.amazonaws.com"
	testCodeBuild = "https://codebuild.ap-northeast-1.amazonaws.com"
	repositoryARN = "arn:aws:codecommit:ap-northeast-1:123456789012:orders"
	testRole      = "arn:aws:iam::123456789012:role/milo-source"
	ssoRole       = "AWSReservedSSO_Reviewers_0123456789abcdef"
	ssoRoleARN    = "arn:aws:iam::123456789012:role/aws-reserved/sso.amazonaws.com/ap-northeast-1/" + ssoRole
	alice         = "arn:aws:iam::123456789012:user/engineering/Alice"
	// buildPage is how many build ids CodeBuild answers per page and reads per request at most.
	buildPage = 100
	detail    = "provider detail must not escape"
)

func oid(value string) string {
	sum := sha1.Sum([]byte(value))
	return hex.EncodeToString(sum[:])
}

type entry struct {
	content []byte
	mode    string
}

// tree is a commit's files in insertion order, as a JavaScript Map keeps them.
type tree struct {
	keys  []string
	files map[string]entry
}

func newTree() *tree { return &tree{files: map[string]entry{}} }

func (t *tree) clone() *tree {
	c := newTree()
	for _, k := range t.keys {
		c.set(k, t.files[k])
	}
	return c
}

func (t *tree) set(path string, e entry) {
	if _, ok := t.files[path]; !ok {
		t.keys = append(t.keys, path)
	}
	t.files[path] = e
}

func (t *tree) get(path string) (entry, bool) {
	e, ok := t.files[path]
	return e, ok
}

func (t *tree) remove(path string) {
	if _, ok := t.files[path]; !ok {
		return
	}
	delete(t.files, path)
	for i, k := range t.keys {
		if k == path {
			t.keys = append(t.keys[:i:i], t.keys[i+1:]...)
			break
		}
	}
}

type pullState struct {
	id, title, description, source, dest, status string
	token                                        string
	merged                                       bool
	mergeCommit                                  string
	mergeBase                                    string
	rules                                        *orderedRules
	comments                                     []string
	records                                      []map[string]any
	author                                       string
}

type orderedRules struct {
	keys  []string
	value map[string]string
}

func newRules() *orderedRules { return &orderedRules{value: map[string]string{}} }

func (r *orderedRules) set(name, content string) {
	if _, ok := r.value[name]; !ok {
		r.keys = append(r.keys, name)
	}
	r.value[name] = content
}

func (r *orderedRules) remove(name string) {
	if _, ok := r.value[name]; !ok {
		return
	}
	delete(r.value, name)
	for i, k := range r.keys {
		if k == name {
			r.keys = append(r.keys[:i:i], r.keys[i+1:]...)
		}
	}
}

type phaseContext struct{ statusCode, message string }
type phase struct {
	phaseType, phaseStatus string
	contexts               []phaseContext
}

type fakeBuild struct {
	id, projectName, resolvedSourceVersion, buildStatus string
	buildComplete                                       bool
	startTime                                           int64
	phases                                              []phase
}

type role struct{ arn, path, name string }

// apiError is a service answer the fake sends in the protocol's error form.
type apiError struct{ name string }

func (e apiError) Error() string { return e.name }

func fail(name string) error { return apiError{name} }

type call struct {
	name  string
	input map[string]any
	host  string
	auth  string
}

// fakeCodeCommit is a small in-memory CodeCommit, CodeBuild, IAM and STS behind the SDK's wire protocols:
// commits are trees, branches move only by conditional writes.
type fakeCodeCommit struct {
	mu        sync.Mutex
	commits   map[string]*tree
	branches  *orderedRules
	blobs     map[string][]byte
	pulls     map[string]*pullState
	pullOrder []string
	parents   map[string][]string
	authors   map[string]string
	// committed are commits' committer dates in Unix seconds; a commit without one reads without a committer.
	committed map[string]int64
	builds    map[string][]*fakeBuild
	buildKeys []string
	// unreadable are listed build ids the service reports in buildsNotFound when they are read.
	unreadable map[string]bool
	users      map[string]string
	roles      map[string]role
	decisions  map[string]string
	approval   struct{ approved, overridden bool }
	sessionArn string
	denied     map[string]bool
	lose       map[string]bool
	failing    map[string]bool
	before     func(name string, input map[string]any) error
	// intercept answers a call instead of the fake when it returns handled.
	intercept func(name string, input map[string]any) (answer any, err error, handled bool)
	base      string

	calls []call
	// assumed are the AssumeRole requests; assumeFail names the error the next one answers.
	assumed    []map[string]any
	assumeFail string
}

func newFake(files []struct {
	path string
	e    entry
}) *fakeCodeCommit {
	f := &fakeCodeCommit{
		commits: map[string]*tree{}, branches: newRules(), blobs: map[string][]byte{}, pulls: map[string]*pullState{},
		parents: map[string][]string{}, authors: map[string]string{}, committed: map[string]int64{}, builds: map[string][]*fakeBuild{},
		unreadable: map[string]bool{}, users: map[string]string{"alice": alice},
		roles: map[string]role{
			"reviewers":              {"arn:aws:iam::123456789012:role/team/reviewers", "/team/", "reviewers"},
			strings.ToLower(ssoRole): {ssoRoleARN, "/aws-reserved/sso.amazonaws.com/ap-northeast-1/", ssoRole},
		},
		decisions: map[string]string{}, sessionArn: "arn:aws:sts::123456789012:assumed-role/milo-source/milo-source",
		denied: map[string]bool{}, lose: map[string]bool{}, failing: map[string]bool{},
	}
	f.approval.approved = true
	f.builds["orders-ci"] = []*fakeBuild{}
	f.buildKeys = []string{"orders-ci"}
	t := newTree()
	for _, file := range files {
		t.set(file.path, file.e)
	}
	f.base = f.store(t, "base")
	f.branches.set("main", f.base)
	return f
}

func text(content string) entry { return entry{content: []byte(content), mode: "NORMAL"} }

func (f *fakeCodeCommit) store(t *tree, salt string) string {
	var b strings.Builder
	b.WriteString(salt)
	for _, k := range t.keys {
		e := t.files[k]
		b.WriteString("\x00" + k + "\x00" + e.mode + "\x00" + base64.StdEncoding.EncodeToString(e.content))
		f.blobs[oid(base64.StdEncoding.EncodeToString(e.content))] = e.content
	}
	id := oid(b.String())
	f.commits[id] = t
	return id
}

func (f *fakeCodeCommit) branch(name string) string { return f.branches.value[name] }

func (f *fakeCodeCommit) setBranch(name, commit string) { f.branches.set(name, commit) }

func (f *fakeCodeCommit) tree(specifier string) (*tree, error) {
	id := specifier
	if head, ok := f.branches.value[specifier]; ok {
		id = head
	}
	t, ok := f.commits[id]
	if !ok {
		return nil, fail("CommitDoesNotExistException")
	}
	return t, nil
}

func (f *fakeCodeCommit) history(head string) map[string]bool {
	seen := map[string]bool{}
	pending := []string{head}
	for len(pending) > 0 {
		current := pending[len(pending)-1]
		pending = pending[:len(pending)-1]
		if seen[current] {
			continue
		}
		seen[current] = true
		pending = append(pending, f.parents[current]...)
	}
	return seen
}

func (f *fakeCodeCommit) ancestor(older, newer string) bool { return f.history(newer)[older] }

func (f *fakeCodeCommit) mergeBase(left, right string) string {
	shared := f.history(left)
	pending := []string{right}
	seen := map[string]bool{}
	for len(pending) > 0 {
		current := pending[0]
		pending = pending[1:]
		if shared[current] {
			return current
		}
		if seen[current] {
			continue
		}
		seen[current] = true
		pending = append(pending, f.parents[current]...)
	}
	return ""
}

func (f *fakeCodeCommit) commitOf(specifier string) (string, error) {
	id := specifier
	if head, ok := f.branches.value[specifier]; ok {
		id = head
	}
	if _, ok := f.commits[id]; !ok {
		return "", fail("CommitDoesNotExistException")
	}
	return id, nil
}

func (f *fakeCodeCommit) build(projectName, version string, status ...any) *fakeBuild {
	buildStatus, complete := "SUCCEEDED", true
	if len(status) > 0 {
		buildStatus = status[0].(string)
	}
	if len(status) > 1 {
		complete = status[1].(bool)
	}
	list, ok := f.builds[projectName]
	if !ok {
		f.buildKeys = append(f.buildKeys, projectName)
	}
	b := &fakeBuild{id: fmt.Sprintf("%s:%d", projectName, len(list)+1), projectName: projectName, resolvedSourceVersion: version,
		buildStatus: buildStatus, buildComplete: complete, startTime: 1_700_000_000_000 + int64(len(list))}
	f.builds[projectName] = append(list, b)
	return b
}

func (f *fakeCodeCommit) addPull(p *pullState) {
	if _, ok := f.pulls[p.id]; !ok {
		f.pullOrder = append(f.pullOrder, p.id)
	}
	f.pulls[p.id] = p
}

func (f *fakeCodeCommit) pullRequest(p *pullState) map[string]any {
	rules := []any{}
	for _, name := range p.rules.keys {
		rules = append(rules, map[string]any{"approvalRuleName": name, "approvalRuleContent": p.rules.value[name]})
	}
	author := p.author
	if author == "" {
		author = f.sessionArn
	}
	mergeBase := p.mergeBase
	if p.status == "OPEN" {
		if b := f.mergeBase(f.branch(p.source), f.branch(p.dest)); b != "" {
			mergeBase = b
		}
	}
	metadata := map[string]any{"isMerged": p.merged}
	if p.mergeCommit != "" {
		metadata["mergeCommitId"] = p.mergeCommit
	}
	target := map[string]any{
		"repositoryName":       "orders",
		"sourceReference":      "refs/heads/" + p.source,
		"destinationReference": "refs/heads/" + p.dest,
		"mergeBase":            mergeBase,
		"mergeMetadata":        metadata,
	}
	if c := f.branch(p.source); c != "" {
		target["sourceCommit"] = c
	}
	if c := f.branch(p.dest); c != "" {
		target["destinationCommit"] = c
	}
	return map[string]any{
		"pullRequestId": p.id, "title": p.title, "description": p.description, "pullRequestStatus": p.status,
		"authorArn": author, "revisionId": "rev-" + p.id, "approvalRules": rules, "pullRequestTargets": []any{target},
	}
}

func str(v any) string {
	switch x := v.(type) {
	case nil:
		return "undefined"
	case string:
		return x
	case float64:
		return strconv.FormatFloat(x, 'f', -1, 64)
	}
	return fmt.Sprint(v)
}

func (f *fakeCodeCommit) handle(name string, input map[string]any) (any, error) {
	if f.before != nil {
		if err := f.before(name, input); err != nil {
			return nil, err
		}
	}
	if f.intercept != nil {
		if answer, err, handled := f.intercept(name, input); handled {
			return answer, err
		}
	}
	return f.respond(name, input)
}

func (f *fakeCodeCommit) respond(name string, input map[string]any) (any, error) {
	if f.denied[name] {
		return nil, fail("AccessDeniedException")
	}
	if f.failing[name] {
		return nil, fail("ServiceUnavailableException")
	}
	return f.execute(name, input)
}

func blobOf(path string, e *entry) any {
	if e == nil {
		return nil
	}
	mode := "100644"
	if e.mode == "EXECUTABLE" {
		mode = "100755"
	}
	return map[string]any{"path": path, "blobId": oid(base64.StdEncoding.EncodeToString(e.content)), "mode": mode}
}

func (f *fakeCodeCommit) execute(name string, input map[string]any) (any, error) {
	if repo, ok := input["repositoryName"]; ok && repo != "orders" {
		return nil, fail("RepositoryDoesNotExistException")
	}
	switch name {
	case "GetRepository":
		return map[string]any{"repositoryMetadata": map[string]any{
			"repositoryId": "repo-uuid", "repositoryName": "orders",
			"cloneUrlHttp": "https://git-codecommit.ap-northeast-1.amazonaws.com/v1/repos/orders", "Arn": repositoryARN,
		}}, nil
	case "GetBranch":
		commitID := f.branch(str(input["branchName"]))
		if commitID == "" {
			return nil, fail("BranchDoesNotExistException")
		}
		return map[string]any{"branch": map[string]any{"branchName": input["branchName"], "commitId": commitID}}, nil
	case "GetFolder":
		specifier := str(input["commitSpecifier"])
		t, err := f.tree(specifier)
		if err != nil {
			return nil, err
		}
		folder := strings.TrimLeft(str(input["folderPath"]), "/")
		prefix := ""
		if folder != "" {
			prefix = folder + "/"
		}
		files := []any{}
		var subs []string
		for _, path := range t.keys {
			e := t.files[path]
			if !strings.HasPrefix(path, prefix) {
				continue
			}
			rest := path[len(prefix):]
			if i := strings.Index(rest, "/"); i >= 0 {
				sub := prefix + rest[:i]
				found := false
				for _, s := range subs {
					found = found || s == sub
				}
				if !found {
					subs = append(subs, sub)
				}
			} else {
				files = append(files, map[string]any{"absolutePath": path, "blobId": oid(base64.StdEncoding.EncodeToString(e.content)), "fileMode": e.mode})
			}
		}
		subFolders := []any{}
		for _, s := range subs {
			subFolders = append(subFolders, map[string]any{"absolutePath": s})
		}
		commitID := specifier
		if head := f.branch(specifier); head != "" {
			commitID = head
		}
		return map[string]any{"commitId": commitID, "folderPath": input["folderPath"], "files": files, "subFolders": subFolders}, nil
	case "GetBlob":
		content, ok := f.blobs[str(input["blobId"])]
		if !ok {
			return nil, fail("BlobIdDoesNotExistException")
		}
		return map[string]any{"content": base64.StdEncoding.EncodeToString(content)}, nil
	case "GetFile":
		t, err := f.tree(str(input["commitSpecifier"]))
		if err != nil {
			return nil, err
		}
		e, ok := t.get(str(input["filePath"]))
		if !ok {
			return nil, fail("FileDoesNotExistException")
		}
		return map[string]any{"fileContent": base64.StdEncoding.EncodeToString(e.content), "fileMode": e.mode}, nil
	case "GetDifferences":
		before, err := f.tree(str(input["beforeCommitSpecifier"]))
		if err != nil {
			return nil, err
		}
		after, err := f.tree(str(input["afterCommitSpecifier"]))
		if err != nil {
			return nil, err
		}
		var paths []string
		seen := map[string]bool{}
		for _, list := range [][]string{before.keys, after.keys} {
			for _, p := range list {
				if !seen[p] {
					seen[p] = true
					paths = append(paths, p)
				}
			}
		}
		differences := []any{}
		for _, path := range paths {
			old, hasOld := before.get(path)
			next, hasNext := after.get(path)
			if hasOld && hasNext && bytes.Equal(old.content, next.content) && old.mode == next.mode {
				continue
			}
			difference := map[string]any{}
			change := "M"
			if hasOld {
				difference["beforeBlob"] = blobOf(path, &old)
			} else {
				change = "A"
			}
			if hasNext {
				difference["afterBlob"] = blobOf(path, &next)
			} else {
				change = "D"
			}
			difference["changeType"] = change
			differences = append(differences, difference)
		}
		return map[string]any{"differences": differences}, nil
	case "UpdatePullRequestStatus":
		p, ok := f.pulls[str(input["pullRequestId"])]
		if !ok {
			return nil, fail("PullRequestDoesNotExistException")
		}
		if p.status == "CLOSED" || input["pullRequestStatus"] != "CLOSED" {
			return nil, fail("InvalidPullRequestStatusUpdateException")
		}
		p.status = "CLOSED"
		return map[string]any{"pullRequest": f.pullRequest(p)}, nil
	case "DeleteBranch":
		name := str(input["branchName"])
		commit := f.branch(name)
		if commit == "" {
			return nil, fail("BranchDoesNotExistException")
		}
		f.branches.remove(name)
		return map[string]any{"deletedBranch": map[string]any{"branchName": name, "commitId": commit}}, nil
	case "CreateBranch":
		if _, ok := f.commits[str(input["commitId"])]; !ok {
			return nil, fail("CommitDoesNotExistException")
		}
		if f.branch(str(input["branchName"])) != "" {
			return nil, fail("BranchNameExistsException")
		}
		f.setBranch(str(input["branchName"]), str(input["commitId"]))
		return map[string]any{}, nil
	case "CreateCommit":
		parent := str(input["parentCommitId"])
		if _, ok := f.commits[parent]; !ok {
			return nil, fail("ParentCommitDoesNotExistException")
		}
		head := f.branch(str(input["branchName"]))
		if head == "" {
			return nil, fail("BranchDoesNotExistException")
		}
		if head != parent {
			return nil, fail("ParentCommitIdOutdatedException")
		}
		t := f.commits[parent].clone()
		for _, item := range list(input["putFiles"]) {
			file := item.(map[string]any)
			content, _ := base64.StdEncoding.DecodeString(str(file["fileContent"]))
			mode, _ := file["fileMode"].(string)
			if mode == "" {
				mode = "NORMAL"
			}
			t.set(str(file["filePath"]), entry{content: content, mode: mode})
		}
		for _, item := range list(input["deleteFiles"]) {
			path := str(item.(map[string]any)["filePath"])
			if _, ok := t.get(path); !ok {
				return nil, fail("FileDoesNotExistException")
			}
			t.remove(path)
		}
		for _, item := range list(input["setFileModes"]) {
			file := item.(map[string]any)
			e, _ := t.get(str(file["filePath"]))
			e.mode = str(file["fileMode"])
			t.set(str(file["filePath"]), e)
		}
		commitID := f.store(t, parent+str(input["commitMessage"]))
		f.parents[commitID] = []string{parent}
		f.setBranch(str(input["branchName"]), commitID)
		return map[string]any{"commitId": commitID}, nil
	case "CreateUnreferencedMergeCommit":
		// Three-way merge; conflicting paths take the source version under ACCEPT_SOURCE.
		src, err := f.commitOf(str(input["sourceCommitSpecifier"]))
		if err != nil {
			return nil, err
		}
		destination, err := f.commitOf(str(input["destinationCommitSpecifier"]))
		if err != nil {
			return nil, err
		}
		base := f.mergeBase(src, destination)
		if base == "" {
			return nil, fail("ManualMergeRequiredException")
		}
		ancestorTree, ours, theirs := f.commits[base], f.commits[destination], f.commits[src]
		same := func(l entry, lok bool, r entry, rok bool) bool {
			return (!lok && !rok) || (lok && rok && bytes.Equal(l.content, r.content) && l.mode == r.mode)
		}
		merged := newTree()
		seen := map[string]bool{}
		for _, keys := range [][]string{ancestorTree.keys, ours.keys, theirs.keys} {
			for _, path := range keys {
				if seen[path] {
					continue
				}
				seen[path] = true
				original, ook := ancestorTree.get(path)
				mine, mok := ours.get(path)
				other, tok := theirs.get(path)
				conflict := !same(original, ook, mine, mok) && !same(original, ook, other, tok) && !same(mine, mok, other, tok)
				if conflict && input["conflictResolutionStrategy"] != "ACCEPT_SOURCE" {
					return nil, fail("ManualMergeRequiredException")
				}
				if conflict || same(original, ook, mine, mok) {
					if tok {
						merged.set(path, other)
					}
				} else if mok {
					merged.set(path, mine)
				}
			}
		}
		commitID := f.store(merged, destination+src+str(input["commitMessage"]))
		f.parents[commitID] = []string{destination, src}
		return map[string]any{"commitId": commitID, "treeId": oid(commitID)}, nil
	case "MergeBranchesByFastForward":
		src, err := f.commitOf(str(input["sourceCommitSpecifier"]))
		if err != nil {
			return nil, err
		}
		target := str(input["destinationCommitSpecifier"])
		if t, ok := input["targetBranch"]; ok {
			target = str(t)
		}
		destination, err := f.commitOf(str(input["destinationCommitSpecifier"]))
		if err != nil {
			return nil, err
		}
		if f.branch(target) == "" {
			return nil, fail("BranchDoesNotExistException")
		}
		if !f.ancestor(destination, src) || !f.ancestor(f.branch(target), src) {
			return nil, fail("ManualMergeRequiredException")
		}
		f.setBranch(target, src)
		return map[string]any{"commitId": src, "treeId": oid(src)}, nil
	case "CreatePullRequest":
		target := list(input["targets"])[0].(map[string]any)
		if target["sourceReference"] == target["destinationReference"] {
			return nil, fail("SourceAndDestinationAreSameException")
		}
		token, _ := input["clientRequestToken"].(string)
		for _, id := range f.pullOrder {
			if p := f.pulls[id]; p.token != "" && p.token == token {
				return map[string]any{"pullRequest": f.pullRequest(p)}, nil
			}
		}
		description := ""
		if d, ok := input["description"]; ok {
			description = str(d)
		}
		p := &pullState{
			id: strconv.Itoa(len(f.pulls) + 1), title: str(input["title"]), description: description,
			source: str(target["sourceReference"]), dest: str(target["destinationReference"]), status: "OPEN",
			token: token, mergeBase: f.branch(str(target["destinationReference"])), rules: newRules(),
		}
		f.addPull(p)
		return map[string]any{"pullRequest": f.pullRequest(p)}, nil
	case "GetCommit":
		id := str(input["commitId"])
		if _, ok := f.commits[id]; !ok {
			return nil, fail("CommitDoesNotExistException")
		}
		email := f.authors[id]
		if email == "" {
			email = "milo@example.test"
		}
		parents := []any{}
		for _, p := range f.parents[id] {
			parents = append(parents, p)
		}
		commit := map[string]any{"commitId": id, "parents": parents, "author": map[string]any{"email": email}}
		if at, ok := f.committed[id]; ok {
			commit["committer"] = map[string]any{"email": email, "date": strconv.FormatInt(at, 10) + " +0900"}
		}
		return map[string]any{"commit": commit}, nil
	case "GetCommentsForPullRequest":
		p, ok := f.pulls[str(input["pullRequestId"])]
		if !ok {
			return nil, fail("PullRequestDoesNotExistException")
		}
		comments := []any{}
		for _, r := range p.records {
			comments = append(comments, r)
		}
		return map[string]any{"commentsForPullRequestData": []any{map[string]any{"comments": comments}}}, nil
	case "GetPullRequest":
		p, ok := f.pulls[str(input["pullRequestId"])]
		if !ok {
			return nil, fail("PullRequestDoesNotExistException")
		}
		return map[string]any{"pullRequest": f.pullRequest(p)}, nil
	case "ListPullRequests":
		ids := []any{}
		for _, id := range f.pullOrder {
			if f.pulls[id].status == input["pullRequestStatus"] {
				ids = append(ids, id)
			}
		}
		return map[string]any{"pullRequestIds": ids}, nil
	case "UpdatePullRequestTitle":
		f.pulls[str(input["pullRequestId"])].title = str(input["title"])
		return map[string]any{}, nil
	case "UpdatePullRequestDescription":
		f.pulls[str(input["pullRequestId"])].description = str(input["description"])
		return map[string]any{}, nil
	case "EvaluatePullRequestApprovalRules":
		return map[string]any{"evaluation": map[string]any{"approved": f.approval.approved, "overridden": f.approval.overridden}}, nil
	case "GetMergeConflicts":
		destination, err := f.commitOf(str(input["destinationCommitSpecifier"]))
		if err != nil {
			return nil, err
		}
		src, err := f.commitOf(str(input["sourceCommitSpecifier"]))
		if err != nil {
			return nil, err
		}
		if input["mergeOption"] != "FAST_FORWARD_MERGE" {
			answer := map[string]any{"mergeable": true}
			if b := f.mergeBase(destination, src); b != "" {
				answer["baseCommitId"] = b
			}
			return answer, nil
		}
		return map[string]any{"mergeable": f.ancestor(destination, src)}, nil
	case "MergePullRequestByFastForward":
		p, ok := f.pulls[str(input["pullRequestId"])]
		if !ok {
			return nil, fail("PullRequestDoesNotExistException")
		}
		source := str(input["sourceCommitId"])
		if f.branch(p.source) != source {
			return nil, fail("TipOfSourceReferenceIsDifferentException")
		}
		if !f.ancestor(f.branch(p.dest), source) {
			return nil, fail("ManualMergeRequiredException")
		}
		f.setBranch(p.dest, source)
		p.merged, p.mergeCommit, p.status = true, source, "CLOSED"
		return map[string]any{}, nil
	case "CreatePullRequestApprovalRule", "UpdatePullRequestApprovalRuleContent", "DeletePullRequestApprovalRule",
		"GetPullRequestApprovalStates", "PostCommentForPullRequest":
		// Like the service's input validation, identical commits are refused before the request is looked up.
		if name == "PostCommentForPullRequest" && input["beforeCommitId"] == input["afterCommitId"] {
			return nil, fail("BeforeCommitIdAndAfterCommitIdAreSameException")
		}
		p, ok := f.pulls[str(input["pullRequestId"])]
		if !ok {
			return nil, fail("PullRequestDoesNotExistException")
		}
		switch name {
		case "PostCommentForPullRequest":
			p.comments = append(p.comments, str(input["content"]))
			commentID := fmt.Sprintf("comment-%d", len(p.records))
			p.records = append(p.records, map[string]any{"commentId": commentID, "content": str(input["content"]), "authorArn": f.sessionArn})
			return map[string]any{"comment": map[string]any{"commentId": commentID}}, nil
		case "DeletePullRequestApprovalRule":
			p.rules.remove(str(input["approvalRuleName"]))
		case "GetPullRequestApprovalStates":
			return map[string]any{"approvals": []any{}}, nil
		default:
			content, ok := input["approvalRuleContent"]
			if !ok {
				content = input["newRuleContent"]
			}
			p.rules.set(str(input["approvalRuleName"]), str(content))
		}
		return map[string]any{}, nil
	case "ListBuildsForProject":
		builds, ok := f.builds[str(input["projectName"])]
		if !ok {
			return nil, fail("ResourceNotFoundException")
		}
		// The service rejects an explicit sort order once a project has more than 100 builds.
		if _, sorted := input["sortOrder"]; sorted && len(builds) > 100 {
			return nil, fail("InvalidInputException")
		}
		var ids []any
		for i := len(builds) - 1; i >= 0; i-- {
			ids = append(ids, builds[i].id)
		}
		start := 0
		if token, ok := input["nextToken"]; ok {
			start, _ = strconv.Atoi(str(token))
		}
		end := start + buildPage
		answer := map[string]any{"ids": ids[min(start, len(ids)):min(end, len(ids))]}
		if answer["ids"] == nil {
			answer["ids"] = []any{}
		}
		if end < len(ids) {
			answer["nextToken"] = strconv.Itoa(end)
		}
		return answer, nil
	case "BatchGetBuilds":
		ids := list(input["ids"])
		if len(ids) > buildPage {
			return nil, fail("InvalidInputException")
		}
		var all []*fakeBuild
		for _, key := range f.buildKeys {
			all = append(all, f.builds[key]...)
		}
		readable := func(id string) bool {
			if f.unreadable[id] {
				return false
			}
			for _, b := range all {
				if b.id == id {
					return true
				}
			}
			return false
		}
		builds, notFound := []any{}, []any{}
		wanted := map[string]bool{}
		for _, id := range ids {
			wanted[str(id)] = true
			if !readable(str(id)) {
				notFound = append(notFound, id)
			}
		}
		for _, b := range all {
			if wanted[b.id] && readable(b.id) {
				phases := []any{}
				for _, ph := range b.phases {
					contexts := []any{}
					for _, c := range ph.contexts {
						contexts = append(contexts, map[string]any{"statusCode": c.statusCode, "message": c.message})
					}
					item := map[string]any{"phaseType": ph.phaseType, "contexts": contexts}
					if ph.phaseStatus != "" {
						item["phaseStatus"] = ph.phaseStatus
					}
					phases = append(phases, item)
				}
				builds = append(builds, map[string]any{
					"id": b.id, "projectName": b.projectName, "resolvedSourceVersion": b.resolvedSourceVersion,
					"buildStatus": b.buildStatus, "buildComplete": b.buildComplete,
					"startTime": epoch(float64(b.startTime) / 1000), "phases": phases,
				})
			}
		}
		return map[string]any{"builds": builds, "buildsNotFound": notFound}, nil
	case "StartBuild":
		return map[string]any{"build": map[string]any{"id": str(input["projectName"]) + ":started"}}, nil
	case "GetUser":
		arn, ok := f.users[strings.ToLower(str(input["UserName"]))]
		if !ok {
			return nil, fail("NoSuchEntity")
		}
		parts := strings.Split(arn, "/")
		return xmlAnswer("GetUser", "<User><Arn>"+escape(arn)+"</Arn><UserName>"+escape(parts[len(parts)-1])+"</UserName></User>"), nil
	case "GetRole":
		r, ok := f.roles[strings.ToLower(str(input["RoleName"]))]
		if !ok {
			return nil, fail("NoSuchEntity")
		}
		return xmlAnswer("GetRole", "<Role><Arn>"+escape(r.arn)+"</Arn><Path>"+escape(r.path)+"</Path><RoleName>"+escape(r.name)+"</RoleName></Role>"), nil
	case "SimulatePrincipalPolicy":
		decision, ok := f.decisions[str(input["PolicySourceArn"])]
		if !ok {
			return nil, fail("NoSuchEntity")
		}
		var b strings.Builder
		b.WriteString("<EvaluationResults>")
		for _, action := range list(input["ActionNames"]) {
			b.WriteString("<member><EvalActionName>" + escape(str(action)) + "</EvalActionName><EvalDecision>" + escape(decision) + "</EvalDecision></member>")
		}
		b.WriteString("</EvaluationResults>")
		return xmlAnswer("SimulatePrincipalPolicy", b.String()), nil
	}
	return nil, fmt.Errorf("unexpected %s", name)
}

func list(v any) []any {
	l, _ := v.([]any)
	return l
}

func escape(s string) string {
	var b bytes.Buffer
	_ = xml.EscapeText(&b, []byte(s))
	return b.String()
}

// xmlBody is an awsQuery answer.
type xmlBody string

func xmlAnswer(action, result string) xmlBody {
	return xmlBody("<" + action + "Response><" + action + "Result>" + result + "</" + action + "Result><ResponseMetadata><RequestId>r</RequestId></ResponseMetadata></" + action + "Response>")
}

// queryInput reads an awsQuery form into the operation's input: `X.member.N` lists become lists.
func queryInput(form url.Values) map[string]any {
	input := map[string]any{}
	listed := map[string]map[int]string{}
	for key, values := range form {
		if key == "Action" || key == "Version" {
			continue
		}
		if i := strings.Index(key, ".member."); i >= 0 {
			n, _ := strconv.Atoi(key[i+len(".member."):])
			if listed[key[:i]] == nil {
				listed[key[:i]] = map[int]string{}
			}
			listed[key[:i]][n] = values[0]
			continue
		}
		input[key] = values[0]
	}
	for key, members := range listed {
		var ns []int
		for n := range members {
			ns = append(ns, n)
		}
		sort.Ints(ns)
		var l []any
		for _, n := range ns {
			l = append(l, members[n])
		}
		input[key] = l
	}
	return input
}

// ServeHTTP answers every AWS service the adapter reaches, by the request's original host.
func (f *fakeCodeCommit) ServeHTTP(w http.ResponseWriter, r *http.Request) {
	body, _ := io.ReadAll(r.Body)
	host := r.Host
	if strings.HasPrefix(host, "sts.") || strings.HasPrefix(host, "iam.") {
		form, _ := url.ParseQuery(string(body))
		name := form.Get("Action")
		input := queryInput(form)
		f.mu.Lock()
		if name == "AssumeRole" {
			f.assumed = append(f.assumed, input)
			failName := f.assumeFail
			f.assumeFail = ""
			f.mu.Unlock()
			if failName != "" {
				queryError(w, failName)
				return
			}
			expiration := time.Now().Add(900 * time.Second).UTC().Format(time.RFC3339)
			writeXML(w, xmlAnswer("AssumeRole", "<Credentials><AccessKeyId>ASIASYNTHETIC</AccessKeyId><SecretAccessKey>synthetic-secret</SecretAccessKey><SessionToken>synthetic-session</SessionToken><Expiration>"+expiration+"</Expiration></Credentials>"))
			return
		}
		f.calls = append(f.calls, call{name: name, input: input, host: host, auth: r.Header.Get("Authorization")})
		answer, err := f.handle(name, input)
		lost := err == nil && f.lose[name]
		if lost {
			delete(f.lose, name)
		}
		f.mu.Unlock()
		if lost {
			panic(http.ErrAbortHandler)
		}
		if err != nil {
			queryError(w, errName(err))
			return
		}
		switch a := answer.(type) {
		case xmlBody:
			writeXML(w, a)
		default:
			writeXML(w, xmlAnswer(name, ""))
		}
		return
	}
	if strings.HasPrefix(host, "codebuild.") {
		f.serveCBOR(w, r, host, body)
		return
	}
	target := r.Header.Get("X-Amz-Target")
	name := target[strings.Index(target, ".")+1:]
	input := map[string]any{}
	decoder := json.NewDecoder(bytes.NewReader(body))
	_ = decoder.Decode(&input)
	f.mu.Lock()
	f.calls = append(f.calls, call{name: name, input: input, host: host, auth: r.Header.Get("Authorization")})
	answer, err := f.handle(name, input)
	lost := err == nil && f.lose[name]
	if lost {
		delete(f.lose, name)
	}
	f.mu.Unlock()
	if lost {
		panic(http.ErrAbortHandler)
	}
	if err != nil {
		jsonError(w, errName(err))
		return
	}
	data, _ := json.Marshal(answer)
	w.Header().Set("Content-Type", "application/x-amz-json-1.1")
	_, _ = w.Write(data)
}

func errName(err error) string {
	if a, ok := err.(apiError); ok {
		return a.name
	}
	return "InternalFailure"
}

func jsonError(w http.ResponseWriter, name string) {
	w.Header().Set("Content-Type", "application/x-amz-json-1.1")
	w.WriteHeader(400)
	body := map[string]any{"message": detail}
	if name != "" {
		body["__type"] = name
	}
	data, _ := json.Marshal(body)
	_, _ = w.Write(data)
}

func queryError(w http.ResponseWriter, name string) {
	w.Header().Set("Content-Type", "text/xml")
	w.WriteHeader(400)
	_, _ = w.Write([]byte("<ErrorResponse><Error><Type>Sender</Type><Code>" + escape(name) + "</Code><Message>" + detail + "</Message></Error><RequestId>r</RequestId></ErrorResponse>"))
}

func writeXML(w http.ResponseWriter, body xmlBody) {
	w.Header().Set("Content-Type", "text/xml")
	_, _ = w.Write([]byte(body))
}

// rewrite sends every request to the fake server while keeping the production host it was addressed to.
type rewrite struct{ to *url.URL }

func (r rewrite) RoundTrip(req *http.Request) (*http.Response, error) {
	out := req.Clone(req.Context())
	out.Host = req.URL.Host
	out.URL.Scheme, out.URL.Host = r.to.Scheme, r.to.Host
	return http.DefaultTransport.RoundTrip(out)
}

// harness is one test's fake AWS and the adapter's wiring to it.
type harness struct {
	t      *testing.T
	repo   *fakeCodeCommit
	server *httptest.Server
	client *http.Client
}

func defaultFiles() []struct {
	path string
	e    entry
} {
	return []struct {
		path string
		e    entry
	}{
		{"README.md", text("# Orders\n")},
		{"src/order.ts", text("export const total = 1\n")},
		{"scripts/run.sh", entry{content: []byte("#!/bin/sh\n"), mode: "EXECUTABLE"}},
		{".env", text("SECRET=value\n")},
	}
}

func newHarness(t *testing.T) *harness {
	t.Helper()
	previous := wait
	wait = func(context.Context, time.Duration) error { return nil }
	t.Cleanup(func() { wait = previous })
	h := &harness{t: t}
	h.repo = newFake(defaultFiles())
	h.server = httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) { h.repo.ServeHTTP(w, r) }))
	t.Cleanup(h.server.Close)
	to, _ := url.Parse(h.server.URL)
	h.client = &http.Client{Transport: rewrite{to: to}}
	return h
}

// reset replaces the fake's repository, keeping the server.
func (h *harness) reset(files []struct {
	path string
	e    entry
}) {
	h.repo = newFake(files)
}

func (h *harness) adapter(origins ...string) *Source {
	if len(origins) == 0 {
		origins = []string{testOrigin, testCodeBuild, IAMOrigin}
	}
	a := New(origins)
	a.HTTPClient = h.client
	a.Credentials = aws.CredentialsProviderFunc(func(context.Context) (aws.Credentials, error) {
		return aws.Credentials{AccessKeyID: "AKIAMILO", SecretAccessKey: "milo-secret"}, nil
	})
	return a
}

// sent are the recorded calls of one operation.
func (h *harness) sent(name string) []call {
	h.repo.mu.Lock()
	defer h.repo.mu.Unlock()
	var out []call
	for _, c := range h.repo.calls {
		if c.name == name {
			out = append(out, c)
		}
	}
	return out
}

func (h *harness) callCount() int {
	h.repo.mu.Lock()
	defer h.repo.mu.Unlock()
	return len(h.repo.calls)
}

func (h *harness) callsFrom(from int) []call {
	h.repo.mu.Lock()
	defer h.repo.mu.Unlock()
	return append([]call(nil), h.repo.calls[from:]...)
}

func (h *harness) clearCalls() {
	h.repo.mu.Lock()
	defer h.repo.mu.Unlock()
	h.repo.calls = nil
}

func (h *harness) assumedCount() int {
	h.repo.mu.Lock()
	defer h.repo.mu.Unlock()
	return len(h.repo.assumed)
}

var credential = source.Credential{Token: `{"roleArn":"` + testRole + `","externalId":"milo-external-id"}`}

func probeTarget() source.Target {
	return source.Target{SourceConnection: cstore.SourceConnection{Provider: cstore.Codecommit, Origin: testOrigin, Repository: "orders", Branch: "main"}}
}

func ciTarget() source.Target {
	t := probeTarget()
	t.RequiredCI = []string{"orders-ci"}
	return t
}

func connection() cstore.SourceConnection {
	return cstore.SourceConnection{
		Provider: cstore.Codecommit, Origin: testOrigin, Repository: "orders", Branch: "main",
		RepositoryID: "codecommit:" + testOrigin + ":repo-uuid",
		CloneURL:     "https://git-codecommit.ap-northeast-1.amazonaws.com/v1/repos/orders",
		CredentialID: "credential",
		Capabilities: cstore.Capabilities{Read: source.Ptr(true), Publish: source.Ptr(true), Checks: source.Ptr(false), Merge: source.Ptr(false), Reasons: []string{}},
	}
}

func withCI(c cstore.SourceConnection) source.Target {
	return source.Target{SourceConnection: c, RequiredCI: []string{"orders-ci"}}
}

func allow(context.Context) error { return nil }

// counter is an authorize that counts its calls and records them in order.
type counter struct {
	mu    sync.Mutex
	n     int
	order *[]string
	err   error
}

func (c *counter) authorize(context.Context) error {
	c.mu.Lock()
	defer c.mu.Unlock()
	c.n++
	if c.order != nil {
		*c.order = append(*c.order, "authorize")
	}
	return c.err
}

// epoch is a timestamp in epoch seconds, as RPC v2 CBOR tags it.
type epoch float64

// serveCBOR answers CodeBuild's Smithy RPC v2 CBOR protocol.
func (f *fakeCodeCommit) serveCBOR(w http.ResponseWriter, r *http.Request, host string, body []byte) {
	name := r.URL.Path[strings.LastIndex(r.URL.Path, "/")+1:]
	input := map[string]any{}
	if len(body) > 0 {
		if decoded, err := cbor.Decode(body); err == nil {
			if m, ok := fromCBOR(decoded).(map[string]any); ok {
				input = m
			}
		}
	}
	f.mu.Lock()
	f.calls = append(f.calls, call{name: name, input: input, host: host, auth: r.Header.Get("Authorization")})
	answer, err := f.handle(name, input)
	lost := err == nil && f.lose[name]
	if lost {
		delete(f.lose, name)
	}
	f.mu.Unlock()
	if lost {
		panic(http.ErrAbortHandler)
	}
	w.Header().Set("Content-Type", "application/cbor")
	w.Header().Set("Smithy-Protocol", "rpc-v2-cbor")
	if err != nil {
		w.WriteHeader(400)
		errorBody := map[string]any{"message": detail}
		if n := errName(err); n != "" {
			errorBody["__type"] = n
		}
		_, _ = w.Write(cbor.Encode(toCBOR(errorBody)))
		return
	}
	_, _ = w.Write(cbor.Encode(toCBOR(answer)))
}

func fromCBOR(v cbor.Value) any {
	switch x := v.(type) {
	case cbor.Map:
		m := map[string]any{}
		for k, item := range x {
			m[k] = fromCBOR(item)
		}
		return m
	case cbor.List:
		l := []any{}
		for _, item := range x {
			l = append(l, fromCBOR(item))
		}
		return l
	case cbor.String:
		return string(x)
	case cbor.Uint:
		return float64(x)
	case cbor.Bool:
		return bool(x)
	case cbor.Float64:
		return float64(x)
	}
	return nil
}

func toCBOR(v any) cbor.Value {
	switch x := v.(type) {
	case map[string]any:
		m := cbor.Map{}
		for k, item := range x {
			m[k] = toCBOR(item)
		}
		return m
	case []any:
		l := cbor.List{}
		for _, item := range x {
			l = append(l, toCBOR(item))
		}
		return l
	case string:
		return cbor.String(x)
	case bool:
		return cbor.Bool(x)
	case int:
		return cbor.Uint(x)
	case epoch:
		return &cbor.Tag{ID: 1, Value: cbor.Float64(x)}
	case float64:
		return cbor.Float64(x)
	}
	return &cbor.Nil{}
}
