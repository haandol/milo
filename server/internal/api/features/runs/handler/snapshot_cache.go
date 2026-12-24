package runshandler

import (
	"context"
	"strings"
	"sync"

	sourceport "github.com/haandol/milo/server/internal/connectors/source"
	rt "github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
)

// snapshotCacheEntries is how many source snapshots a process keeps for the steps that follow a running round.
// A snapshot takes at most the source adapters' 48 MiB as encoded (sourceport.SnapshotMaxBytes), so the cache
// stays well inside a step's memory.
const snapshotCacheEntries = 4

// snapshotCache keeps the source snapshots this process read for runs, most recent last. A snapshot is the
// content of one commit, which never changes, so a later step of the same project, connection and commit can
// use it instead of reading the whole repository again.
type snapshotCache struct {
	mu      sync.Mutex
	entries []snapshotEntry
}

type snapshotEntry struct {
	key      string
	snapshot *rt.RuntimeSnapshot
}

// snapshotKey names a snapshot by the project, the connection it was read through and the commit.
func snapshotKey(projectID string, connection cstore.SourceConnection, sha string) string {
	return strings.Join([]string{projectID, string(connection.Provider), connection.Origin, connection.Repository,
		connection.RepositoryID, connection.CloneURL, connection.CredentialID, sha}, "\x00")
}

func (c *snapshotCache) get(key string) *rt.RuntimeSnapshot {
	c.mu.Lock()
	defer c.mu.Unlock()
	for i, entry := range c.entries {
		if entry.key == key {
			c.entries = append(append(c.entries[:i:i], c.entries[i+1:]...), entry)
			return entry.snapshot
		}
	}
	return nil
}

func (c *snapshotCache) put(key string, snapshot *rt.RuntimeSnapshot) {
	c.mu.Lock()
	defer c.mu.Unlock()
	for i, entry := range c.entries {
		if entry.key == key {
			c.entries = append(c.entries[:i:i], c.entries[i+1:]...)
			break
		}
	}
	if len(c.entries) >= snapshotCacheEntries {
		c.entries = c.entries[len(c.entries)-snapshotCacheEntries+1:]
	}
	c.entries = append(c.entries, snapshotEntry{key: key, snapshot: snapshot})
}

// runSnapshot is the source snapshot of the run's commit. A run starting a round reads it from the provider; a
// step that follows a round already running takes this process's earlier read of the same commit when it has
// one. Callers must not change the snapshot or its files in place.
func (r *Runs) runSnapshot(ctx context.Context, project *cstore.Project, credential sourceport.Credential, sha string, following bool) (*rt.RuntimeSnapshot, error) {
	key := snapshotKey(project.ID, project.Connection, sha)
	if following {
		if cached := r.snapshots.get(key); cached != nil {
			return cached, nil
		}
	}
	read, err := r.ctx.Source.Snapshot(ctx, project.Connection, credential, sha)
	if err != nil {
		return nil, err
	}
	if read.Complete && read.SHA == sha {
		r.snapshots.put(key, read)
	}
	return read, nil
}

// followedSourceUnavailable reports whether a source read failed only because the provider did not answer now.
func followedSourceUnavailable(err error) bool { return codeOf(err) == domain.ProviderUnavailable }
