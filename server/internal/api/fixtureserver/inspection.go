package main

import (
	"context"
	"encoding/json"
	"math"
	"net/http"

	factoryloopdomain "github.com/haandol/milo/server/internal/api/features/factory-loop/domain"
	profilehandler "github.com/haandol/milo/server/internal/api/features/profile/handler"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
)

// The controls a test of the installation agent's client uses: Milo's own time passing, the baseline
// verification's answer, the provider's base files and merges, and reads of what Milo and the provider hold.
func (f *fixture) agentControls() map[string]func(ctx context.Context, input map[string]json.RawMessage) (answer, error) {
	return map[string]func(ctx context.Context, input map[string]json.RawMessage) (answer, error){
		"advance":      f.advance,
		"verification": f.verificationMode,
		"base-files":   f.setBaseFiles,
		"merge-pull":   f.mergePull,
		"records":      f.records,
		"history":      f.history,
		"source-state": f.sourceState,
		"add-user":     f.addUser,
		"can-merge":    f.canMerge,
		"defaults":     f.defaults,
	}
}

// addUser records an enabled user who is no operator, with the token test-<id>-token.
func (f *fixture) addUser(ctx context.Context, input map[string]json.RawMessage) (answer, error) {
	id, given := field[string](input, "id")
	if !given || id == "" {
		return refusal(http.StatusBadRequest, "id is required"), nil
	}
	if err := f.user(ctx, id, id, false, "test-"+id+"-token"); err != nil {
		return answer{}, err
	}
	raw, err := f.store.Require(ctx, "users", id)
	if err != nil {
		return answer{}, err
	}
	return ok(map[string]any{"user": raw}), nil
}

// canMerge makes the provider answer every repository with or without the conditional merge.
func (f *fixture) canMerge(_ context.Context, input map[string]json.RawMessage) (answer, error) {
	value, given := field[bool](input, "value")
	if !given {
		return refusal(http.StatusBadRequest, "value is required"), nil
	}
	f.source.mu.Lock()
	f.source.cannotMerge = !value
	f.source.mu.Unlock()
	return ok(map[string]any{"ok": true}), nil
}

// defaults are Milo's own factory loop definition, which a baseline proposes when a repository has none.
func (f *fixture) defaults(context.Context, map[string]json.RawMessage) (answer, error) {
	return ok(map[string]any{"factoryLoopDefinition": factoryloopdomain.DefaultFactoryLoopDefinition}), nil
}

// advance moves Milo's clock on by ms and runs Milo's own work meanwhile: queued work runs to its end and every
// project's default branch is observed.
func (f *fixture) advance(ctx context.Context, input map[string]json.RawMessage) (answer, error) {
	ms, _ := field[int64](input, "ms")
	f.offset.Add(ms)
	if err := f.services.Runs.Tick(ctx); err != nil {
		return answer{}, err
	}
	if err := f.services.Runs.Idle(ctx); err != nil {
		return answer{}, err
	}
	if err := f.services.FactoryDefinitions.ObserveAll(ctx, math.Inf(1)); err != nil {
		return answer{}, err
	}
	return ok(map[string]any{"ok": true}), nil
}

func (f *fixture) verificationMode(_ context.Context, input map[string]json.RawMessage) (answer, error) {
	mode, _ := field[string](input, "mode")
	if mode != "" && mode != "lint-excluded" && mode != "other-digest" {
		return refusal(http.StatusBadRequest, "mode is lint-excluded or other-digest"), nil
	}
	f.runner.mu.Lock()
	f.runner.verification = mode
	f.runner.mu.Unlock()
	return ok(map[string]any{"ok": true}), nil
}

func (f *fixture) setBaseFiles(_ context.Context, input map[string]json.RawMessage) (answer, error) {
	files, given := field[map[string]string](input, "files")
	if !given {
		return refusal(http.StatusBadRequest, "files are required"), nil
	}
	f.source.setBaseFiles(files)
	return ok(map[string]any{"ok": true}), nil
}

// mergePull has a person merge the project's first pull request at the provider: the default branch is then
// at its head.
func (f *fixture) mergePull(ctx context.Context, input map[string]json.RawMessage) (answer, error) {
	projectID, given := field[string](input, "projectId")
	if !given {
		return refusal(http.StatusBadRequest, "projectId is required"), nil
	}
	project, err := f.project(ctx, projectID)
	if err != nil {
		return answer{}, err
	}
	pull, err := f.firstPull(ctx, projectID)
	if err != nil || pull == nil {
		return refusal(http.StatusNotFound, "no pull request"), err
	}
	head := ""
	f.source.update(str(pull, "remote", "remoteId"), func(remote *cstore.RemotePull) {
		remote.State, head = cstore.RemotePullStateMerged, remote.HeadSHA
	})
	f.source.mu.Lock()
	f.source.branches[project.Connection.Repository] = head
	f.source.mu.Unlock()
	return ok(map[string]any{"ok": true}), nil
}

// records answers the stored records of a kind, of one project or of every one, or with id the one record
// (null when there is none); the product definition's record is named with definition instead of id.
func (f *fixture) records(ctx context.Context, input map[string]json.RawMessage) (answer, error) {
	kind, given := field[string](input, "kind")
	if !given {
		return refusal(http.StatusBadRequest, "kind is required"), nil
	}
	id, named := field[string](input, "id")
	if projectID, defined := field[string](input, "definition"); defined {
		id, named = profilehandler.FactoryDefinitionRecordID(projectID), true
	}
	if named {
		raw, err := f.store.Get(ctx, store.Kind(kind), id)
		if err != nil {
			return answer{}, err
		}
		var record any
		if raw != nil {
			record, _ = jsjson.ParseBytes(raw)
		}
		return ok(map[string]any{"record": json.RawMessage(jsjson.MustStringify(record))}), nil
	}
	var scope *string
	if projectID, scoped := field[string](input, "projectId"); scoped {
		scope = &projectID
	}
	raws, err := f.store.List(ctx, store.Kind(kind), scope)
	if err != nil {
		return answer{}, err
	}
	if raws == nil {
		raws = []json.RawMessage{}
	}
	return ok(map[string]any{"records": raws}), nil
}

func (f *fixture) history(ctx context.Context, input map[string]json.RawMessage) (answer, error) {
	projectID, given := field[string](input, "projectId")
	if !given {
		return refusal(http.StatusBadRequest, "projectId is required"), nil
	}
	entries := []store.AuditEntry{}
	for after := int64(0); ; {
		page, err := f.store.History(ctx, projectID, after, store.PageSize)
		if err != nil {
			return answer{}, err
		}
		entries = append(entries, page...)
		if len(page) < store.PageSize {
			break
		}
		after = page[len(page)-1].Sequence
	}
	return ok(map[string]any{"entries": entries}), nil
}

// sourceState is what the provider holds of Milo's writes: how many publications and merges it took, and the
// last publication's changes, description and draft flag.
func (f *fixture) sourceState(context.Context, map[string]json.RawMessage) (answer, error) {
	f.source.mu.Lock()
	defer f.source.mu.Unlock()
	var changes []cstore.FileChange
	var body any
	draft := false
	if f.source.lastPublish != nil {
		changes, body, draft = f.source.lastPublish.Changes, f.source.lastPublish.Body, f.source.lastPublish.Draft
	}
	return ok(map[string]any{"publishCount": f.source.publishCount, "mergeCount": f.source.mergeCount,
		"lastPublish": map[string]any{"changes": changes, "body": body, "draft": draft}}), nil
}
