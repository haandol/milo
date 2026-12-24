package workspace

import (
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io/fs"
	"os"
	"path/filepath"
	"sort"
	"strings"

	contract "github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/js"
)

// manifestName is the file in session storage that names the request and base commit the cached workspace
// was made for.
const manifestName = "milo-workspace.json"

type manifest struct {
	Key       string `json:"key"`
	SourceSHA string `json:"sourceSha"`
	// Prepared is true once the workspace passed its preparation: after_create succeeded, or the profile has
	// none.
	Prepared bool `json:"prepared"`
	// Ended is the digest of the changes the workspace held when its last round ended; nil while a round runs
	// in it.
	Ended *string `json:"ended"`
}

// ChangesDigest is one value for a set of file changes, whatever their order: what a workspace held at a
// round's end.
func ChangesDigest(changes []contract.Change) string {
	sorted := append([]contract.Change(nil), changes...)
	sort.SliceStable(sorted, func(i, j int) bool { return js.DecodedLess(sorted[i].Path, sorted[j].Path) })
	var b strings.Builder
	b.WriteByte('[')
	for index, change := range sorted {
		if index > 0 {
			b.WriteByte(',')
		}
		b.WriteByte('[')
		writeQuoted(&b, change.Path)
		b.WriteByte(',')
		writeQuoted(&b, string(change.Encoding))
		b.WriteByte(',')
		if change.Content == nil {
			b.WriteString("null")
		} else {
			writeQuoted(&b, *change.Content)
		}
		if change.Executable != nil && *change.Executable {
			b.WriteString(",true]")
		} else {
			b.WriteString(",false]")
		}
	}
	b.WriteByte(']')
	sum := sha256.Sum256([]byte(b.String()))
	return hex.EncodeToString(sum[:])
}

// RoundOptions are what a modifying round opens its workspace with.
type RoundOptions struct {
	// Root is the task root, where a workspace outside session storage is made.
	Root string
	// CacheRoot is session storage; empty means the runtime has none.
	CacheRoot string
	// Key names the request the cache belongs to.
	Key string
	// Snapshot and Changes are the round's fixed start point.
	Snapshot contract.RuntimeSnapshot
	Changes  []contract.Change
	// Continuing is true when an earlier round of the same request ran, so a missing cache means the
	// platform removed it.
	Continuing bool
	// Discard runs on a cached workspace before it is removed for a rebuild (the before_remove hook).
	Discard func(ctx context.Context, workspace string) error
}

// Round is the workspace a modifying round got, and how it got it.
type Round struct {
	Workspace *Workspace
	// Created is true when the workspace was made for this round rather than reused.
	Created bool
	Cache   contract.RuntimeWorkResultWorkspace
}

// OpenRound gives one modifying round its workspace. Without session storage it is new in the task root.
// With it, the rounds of one request keep a single workspace there as a cache: a round reuses it only when
// it is exactly the fixed start point, and otherwise removes it (after Discard) and makes it again from that
// start point. A manifest names the request and base commit it was made for; it is removed before a
// rebuild, so an interrupted rebuild is never reused. The cache is reused only after a round ended in it
// (CloseRound) with its preparation passed and with exactly the changes the new start point holds: a round
// whose result did not become the start point, or that did not end, may have left files the comparison of
// tracked files cannot see. Session storage that fails while the workspace is made leaves the round on a
// new workspace outside it; a runtime failure (an invalid start point, Git, cancellation) is returned.
func OpenRound(ctx context.Context, options RoundOptions) (Round, error) {
	if options.CacheRoot == "" {
		workspace, err := Prepare(ctx, options.Root, options.Snapshot, options.Changes)
		if err != nil {
			return Round{}, err
		}
		return Round{Workspace: workspace, Created: true, Cache: contract.RuntimeWorkResultWorkspace{State: contract.Off}}, nil
	}
	path := filepath.Join(options.CacheRoot, "workspace")
	manifestPath := filepath.Join(options.CacheRoot, manifestName)
	current := readManifest(manifestPath)
	info, err := os.Stat(path)
	exists := err == nil && info.IsDir()
	var reason *contract.RuntimeWorkResultWorkspaceReason
	because := func(r contract.RuntimeWorkResultWorkspaceReason) { reason = &r }
	switch {
	case current != nil && exists && current.Key == options.Key && current.SourceSHA == options.Snapshot.SHA:
		usable := current.Prepared && current.Ended != nil && *current.Ended == ChangesDigest(options.Changes)
		if usable {
			reused, ok, err := Reuse(ctx, path, options.Snapshot, options.Changes)
			if err != nil {
				return Round{}, err
			}
			if ok {
				// Until this round ends in it, the workspace may hold anything this round writes.
				running := *current
				running.Ended = nil
				if err := writeManifest(manifestPath, running); err != nil {
					return Round{}, err
				}
				return Round{Workspace: reused, Cache: contract.RuntimeWorkResultWorkspace{State: contract.Reused}}, nil
			}
		}
		because(contract.RuntimeWorkResultWorkspaceReasonMismatch)
	case current != nil && exists && current.Key == options.Key:
		because(contract.BaseChanged)
	case options.Continuing:
		because(contract.Missing)
	}
	workspace, err := rebuild(ctx, options, path, manifestPath, exists)
	if err == nil {
		use := contract.RuntimeWorkResultWorkspace{State: contract.RuntimeWorkResultWorkspaceStateCreated}
		if reason != nil {
			use = contract.RuntimeWorkResultWorkspace{State: contract.Rebuilt, Reason: reason}
		}
		return Round{Workspace: workspace, Created: true, Cache: use}, nil
	}
	if isRuntimeFailure(err) {
		return Round{}, err
	}
	_ = os.RemoveAll(path)
	workspace, err = Prepare(ctx, options.Root, options.Snapshot, options.Changes)
	if err != nil {
		return Round{}, err
	}
	unavailable := contract.RuntimeWorkResultWorkspaceReasonUnavailable
	return Round{
		Workspace: workspace,
		Created:   true,
		Cache:     contract.RuntimeWorkResultWorkspace{State: contract.Off, Reason: &unavailable},
	}, nil
}

// rebuild removes the manifest and any cached workspace, makes the workspace again in session storage, and
// records a manifest for it that no round ended in yet.
func rebuild(ctx context.Context, options RoundOptions, path, manifestPath string, exists bool) (*Workspace, error) {
	if err := removeIfPresent(manifestPath); err != nil {
		return nil, err
	}
	if exists {
		if options.Discard != nil {
			if err := options.Discard(ctx, path); err != nil {
				return nil, err
			}
		}
		if err := os.RemoveAll(path); err != nil {
			return nil, fmt.Errorf("remove cached workspace: %w", err)
		}
	}
	workspace, err := Prepare(ctx, options.CacheRoot, options.Snapshot, options.Changes)
	if err != nil {
		return nil, err
	}
	made := manifest{Key: options.Key, SourceSHA: options.Snapshot.SHA}
	if err := writeManifest(manifestPath, made); err != nil {
		return nil, err
	}
	return workspace, nil
}

// CloseRound records that a round ended in the cached workspace holding changes, and whether the workspace
// passed its preparation. A later round reuses the workspace only on that record. Without a manifest
// nothing is recorded.
func CloseRound(cacheRoot string, changes []contract.Change, prepared bool) error {
	manifestPath := filepath.Join(cacheRoot, manifestName)
	current := readManifest(manifestPath)
	if current == nil {
		return nil
	}
	ended := ChangesDigest(changes)
	current.Prepared = current.Prepared || prepared
	current.Ended = &ended
	return writeManifest(manifestPath, *current)
}

// Discarded is what removing a request's cached workspace did.
type Discarded struct {
	// Discarded is true when a cached workspace was removed.
	Discarded bool
	// Hook is the before_remove hook's result; nil when none ran.
	Hook *contract.HookResult
}

// DiscardCache removes a request's cached workspace once the request ended, after beforeRemove (the adopted
// profile's before_remove hook) ran on it; a hook that could not run counts as failed. The manifest goes
// first, so no later round can reuse a workspace whose removal did not finish. Without session storage
// (an empty cacheRoot), or without a cached workspace, nothing is removed.
func DiscardCache(
	ctx context.Context,
	cacheRoot string,
	beforeRemove func(ctx context.Context, workspace string) (contract.HookResult, error),
) (Discarded, error) {
	if cacheRoot == "" {
		return Discarded{}, nil
	}
	path := filepath.Join(cacheRoot, "workspace")
	if err := removeIfPresent(filepath.Join(cacheRoot, manifestName)); err != nil {
		return Discarded{}, err
	}
	if info, err := os.Stat(path); err != nil || !info.IsDir() {
		return Discarded{}, nil
	}
	var hook *contract.HookResult
	if beforeRemove != nil {
		result, err := beforeRemove(ctx, path)
		if err != nil {
			result = contract.HookResult{Hook: contract.BeforeRemove, Status: contract.HookResultStatusFailed}
		}
		hook = &result
	}
	if err := os.RemoveAll(path); err != nil {
		return Discarded{}, fmt.Errorf("remove cached workspace: %w", err)
	}
	return Discarded{Discarded: true, Hook: hook}, nil
}

// removeIfPresent removes a file; one that is already gone is not an error.
func removeIfPresent(path string) error {
	if err := os.Remove(path); err != nil && !errors.Is(err, fs.ErrNotExist) {
		return fmt.Errorf("remove workspace manifest: %w", err)
	}
	return nil
}

// readManifest reads the manifest at path; a missing, unreadable or malformed manifest means there is no
// reusable workspace.
func readManifest(path string) *manifest {
	data, err := os.ReadFile(path)
	if err != nil {
		return nil
	}
	var fields map[string]json.RawMessage
	if json.Unmarshal(data, &fields) != nil || fields == nil {
		return nil
	}
	var m manifest
	if !jsonString(fields["key"], &m.Key) || !jsonString(fields["sourceSha"], &m.SourceSHA) {
		return nil
	}
	prepared, ok := fields["prepared"]
	if !ok || (string(prepared) != "true" && string(prepared) != "false") {
		return nil
	}
	m.Prepared = string(prepared) == "true"
	ended, ok := fields["ended"]
	if !ok {
		return nil
	}
	if string(ended) != "null" {
		var digest string
		if !jsonString(ended, &digest) {
			return nil
		}
		m.Ended = &digest
	}
	return &m
}

// jsonString decodes raw into target when raw is a JSON string.
func jsonString(raw json.RawMessage, target *string) bool {
	return len(raw) > 0 && raw[0] == '"' && json.Unmarshal(raw, target) == nil
}

func writeManifest(path string, m manifest) error {
	var b bytes.Buffer
	encoder := json.NewEncoder(&b)
	encoder.SetEscapeHTML(false)
	if err := encoder.Encode(m); err != nil {
		return fmt.Errorf("encode workspace manifest: %w", err)
	}
	if err := os.WriteFile(path, bytes.TrimSuffix(b.Bytes(), []byte("\n")), 0o666); err != nil {
		return fmt.Errorf("write workspace manifest: %w", err)
	}
	return nil
}
