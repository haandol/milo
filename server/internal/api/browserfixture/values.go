package main

import (
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"os"
	"path/filepath"
	"sort"

	rt "github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/jsjson"
)

// sha is the fixture's commit name of a text: the first 40 hex digits of its SHA-256.
func sha(text string) string { return digest(text)[:40] }

// digest is a text's SHA-256 in hex.
func digest(text string) string {
	sum := sha256.Sum256([]byte(text))
	return hex.EncodeToString(sum[:])
}

// base is the default branch head of every fixture repository that has none of its own.
var base = sha("base")

// fixtureIdentity is the identity the fixture connection writes as: it opens every pull request Milo publishes.
const fixtureIdentity = "milo-fixture-bot"

// orderContractPath is the order lookup ADR every fixture repository holds.
const orderContractPath = "docs/adr/orders/0001-order.md"

// baseFiles are the files of every fixture repository at its base.
func baseFiles() map[string]string {
	mapping, _ := json.Marshal(map[string]any{"categories": map[string]any{"orders": map[string]any{
		"adrs": []any{map[string]any{"path": orderContractPath, "status": "Accepted (2026-01-01)",
			"summary": "Authorized order lookup"}}, "dependsOn": []any{}}}})
	return map[string]string{
		"AGENTS.md":              "Use node --test. Preserve the approved order lookup contract.\n",
		"DESIGN.md":              "The order lookup screen uses labelled keyboard controls.\n",
		"docs/adr/.mapping.json": string(mapping),
		orderContractPath: "# Order lookup\n\n## Status\n\nAccepted (2026-01-01)\n\nOnly authorized users may read orders.\n" +
			"The customer requests an order lookup and receives only the permitted order.\n",
		"src/order.ts":  "export const message = \"broken\"\n",
		"docs/guide.md": "Order lookup guide has a spelling eror.\n",
	}
}

// fileOrder is the order the fixture's snapshots list the base files in; files a change adds follow, by name.
var fileOrder = []string{"AGENTS.md", "DESIGN.md", "docs/adr/.mapping.json", orderContractPath, "src/order.ts", "docs/guide.md"}

// with is files with the named files replaced or added.
func with(files map[string]string, changes map[string]string) map[string]string {
	next := map[string]string{}
	for path, content := range files {
		next[path] = content
	}
	for path, content := range changes {
		next[path] = content
	}
	return next
}

// snapshot is a complete text snapshot of files at commit.
func snapshot(files map[string]string, commit string) *rt.RuntimeSnapshot {
	paths := []string{}
	seen := map[string]bool{}
	for _, path := range fileOrder {
		if _, ok := files[path]; ok {
			paths = append(paths, path)
			seen[path] = true
		}
	}
	extra := []string{}
	for path := range files {
		if !seen[path] {
			extra = append(extra, path)
		}
	}
	sort.Strings(extra)
	paths = append(paths, extra...)
	result := &rt.RuntimeSnapshot{SHA: commit, Complete: true, Files: []rt.RuntimeSnapshotFile{}}
	for _, path := range paths {
		content := files[path]
		result.Files = append(result.Files, rt.RuntimeSnapshotFile{Path: path, Content: &content, Digest: digest(content),
			Encoding: rt.EEncoding("utf8"), Kind: rt.RuntimeSnapshotFileKind("text"), Reason: nil})
	}
	return result
}

// filesOf are a snapshot's text files by path.
func filesOf(value *rt.RuntimeSnapshot) map[string]string {
	files := map[string]string{}
	for _, file := range value.Files {
		if file.Content != nil {
			files[file.Path] = *file.Content
		} else {
			files[file.Path] = ""
		}
	}
	return files
}

func yes() *bool { value := true; return &value }

func boolean(value bool) *bool { return &value }

func text(value string) *string { return &value }

// remote is a fixture pull request: one guide spelling fix on example-<id>, open, checked and approved.
func remote(id string) *cstore.RemotePull {
	head := sha("head-" + id)
	return &cstore.RemotePull{
		RemoteID: id, URL: "https://example.test/repository/pull/" + id, Branch: "example-" + id, BaseBranch: "main",
		HeadSHA: head, BaseSHA: base, State: cstore.RemotePullState("open"), Draft: false, Title: "Fix spelling",
		Files: []cstore.DiffFile{guideDiff()}, Complete: true, Labels: []string{},
		Checks: []cstore.CiCheck{{Name: "test", HeadSHA: head, BaseSHA: text(base), Status: cstore.CiCheckStatusPassed,
			Trusted: true, Enforced: true}},
		ApprovalsSatisfied: yes(), ProtectionSatisfied: yes(), Conflict: boolean(false), MergeQueued: false,
	}
}

func guideDiff() cstore.DiffFile {
	return cstore.DiffFile{Path: "docs/guide.md", PreviousPath: nil, Additions: 1, Deletions: 1, Patch: text("-eror\n+error"),
		Kind: cstore.FileKind("text")}
}

// clone is a deep copy of a JSON-encodable value.
func clone[T any](value *T) *T {
	if value == nil {
		return nil
	}
	encoded, err := json.Marshal(value)
	if err != nil {
		panic(err)
	}
	var copied T
	if err := json.Unmarshal(encoded, &copied); err != nil {
		panic(err)
	}
	return &copied
}

// object parses JSON into an ordered object, nil when it is none.
func object(raw []byte) *jsjson.Object {
	value, err := jsjson.ParseBytes(raw)
	if err != nil {
		return nil
	}
	parsed, _ := value.(*jsjson.Object)
	return parsed
}

// fixtureFile is a file of tests/fixtures under the repository root.
func fixtureFile(root, name string) string {
	content, err := os.ReadFile(filepath.Join(root, "tests", "fixtures", name))
	if err != nil {
		panic(err)
	}
	return string(content)
}
