package runsdomain

import (
	"crypto/sha256"
	"encoding/hex"
	"slices"

	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/js"
	"github.com/haandol/milo/server/internal/jsjson"
)

// Progress is what one recorded change round contributes to its run's progress.
type Progress struct {
	// Start is the fixed start point the round worked from: the checkpoint's round (nil: the base commit) and
	// the digest of its changes.
	Start cstore.RoundStart
	// RoundPaths are the paths the round changed relative to that start, in UTF-16 order.
	RoundPaths []string
	// Checkpoint is the checkpoint the next round starts from (nil: the base commit).
	Checkpoint *cstore.RunCheckpoint
}

// RoundProgress is what the round's changes contribute to a run whose checkpoint is checkpoint (nil: none
// yet): the start point it worked from, the paths it changed relative to that start, and the checkpoint the
// next round starts from. A round that advances the run becomes the checkpoint, as round `round` with the
// digest of its changes. A round that does not advance the run (it left the approved scope, or it stays
// evidence only) keeps the earlier checkpoint, so its changes never become another round's start point.
func RoundProgress(checkpoint *cstore.RunCheckpoint, changes []cstore.FileChange, round float64, advances bool) Progress {
	var startRound *float64
	var startChanges []cstore.FileChange
	if checkpoint != nil {
		startRound, startChanges = ptr(checkpoint.Round), checkpoint.Changes
	}
	progress := Progress{
		Start:      cstore.RoundStart{Round: startRound, Digest: ChangesDigest(startChanges)},
		RoundPaths: ChangedPaths(startChanges, changes),
		Checkpoint: checkpoint,
	}
	if advances {
		progress.Checkpoint = &cstore.RunCheckpoint{Round: round, Digest: ChangesDigest(changes), Changes: changes}
	}
	return progress
}

// ChangesDigest is the digest of a change set: the SHA-256, in hex, of its JSON with each change's keys in
// the order the runtime contract defines them (path, content, encoding, then executable when present).
func ChangesDigest(changes []cstore.FileChange) string {
	list := make([]any, len(changes))
	for i, change := range changes {
		list[i] = changeJSON(change)
	}
	sum := sha256.Sum256(jsjson.MustStringify(list))
	return hex.EncodeToString(sum[:])
}

func changeJSON(change cstore.FileChange) *jsjson.Object {
	var content any
	if change.Content != nil {
		content = *change.Content
	}
	value := jsjson.Obj("path", change.Path, "content", content, "encoding", string(change.Encoding))
	if change.Executable != nil {
		value.Set("executable", *change.Executable)
	}
	return value
}

// ChangedPaths are the paths whose content, encoding, mode or presence differs between two change sets on the
// same base commit, in UTF-16 order. A removed file's encoding does not count, and a change that does not say
// whether its file is executable reads as one that does not say so. When a set names a path twice, its last
// change counts.
func ChangedPaths(before, after []cstore.FileChange) []string {
	earlier, later := byPath(before), byPath(after)
	var paths []string
	seen := map[string]bool{}
	for _, set := range [][]cstore.FileChange{before, after} {
		for _, change := range set {
			if seen[change.Path] {
				continue
			}
			seen[change.Path] = true
			if changeState(earlier[change.Path]) != changeState(later[change.Path]) {
				paths = append(paths, change.Path)
			}
		}
	}
	slices.SortFunc(paths, js.CompareUTF16)
	if paths == nil {
		paths = []string{}
	}
	return paths
}

func byPath(changes []cstore.FileChange) map[string]*cstore.FileChange {
	paths := map[string]*cstore.FileChange{}
	for i := range changes {
		paths[changes[i].Path] = &changes[i]
	}
	return paths
}

// changeState is the JSON of what a path's change makes of it: its content, its encoding unless removed, and
// whether it is executable when the change says so; null when the set does not change the path.
func changeState(change *cstore.FileChange) string {
	if change == nil {
		return "null"
	}
	var content, encoding, executable any
	if change.Content != nil {
		content, encoding = *change.Content, string(change.Encoding)
	}
	if change.Executable != nil {
		executable = *change.Executable
	}
	return string(jsjson.MustStringify([]any{content, encoding, executable}))
}
