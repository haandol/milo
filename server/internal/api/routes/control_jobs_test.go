package routes_test

import (
	"context"
	"errors"
	"sync"
	"testing"

	"github.com/haandol/milo/server/internal/api/platform"
	"github.com/haandol/milo/server/internal/api/routes"
	"github.com/haandol/milo/server/internal/api/routes/routetest"
	"github.com/haandol/milo/server/internal/connectors/events"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
)

// trackers polls GitHub connections; nothing else is asked of it.
type trackers struct{ platform.EventPort }

func (trackers) Capabilities(provider string) events.Capabilities {
	if provider == "github" {
		return events.Capabilities{Creatable: true, Intake: true, Poll: true}
	}
	return events.Capabilities{}
}

type jobs struct {
	*routetest.Fixture
	project    string
	connection string
}

func setup(t *testing.T) jobs {
	f := routetest.New(t, routetest.Options{Events: trackers{}})
	project := f.CreateProject("Test project", "team/repository")
	projectID, _ := project.String("id")
	now := f.Now()
	f.Put("eventConnections", jsjson.Obj("id", "connection", "projectId", projectID, "revision", 0, "createdAt", now,
		"updatedAt", now, "ownerId", "admin", "provider", "github", "origin", "https://api.github.com", "scope",
		"team/repository", "credentialId", "credential", "enabled", true,
		"allowedKinds", []any{"created", "updated", "closed", "alarm", "recovered"}, "filter", "", "cursor", nil,
		"lastPolledAt", nil, "lastError", nil))
	return jobs{f, projectID, "connection"}
}

func code(err error) domain.Code {
	var public *domain.Error
	if errors.As(err, &public) {
		return public.Code
	}
	return ""
}

func (j jobs) queued(t *testing.T) []string {
	t.Helper()
	raws, err := j.Store.List(context.Background(), "controlJobs", nil)
	if err != nil {
		t.Fatal(err)
	}
	out := make([]string, len(raws))
	for i, raw := range raws {
		out[i] = string(raw)
	}
	return out
}

// control-jobs.test.ts: deduplicates concurrent enqueue requests (the intent is recorded once).
func TestDeduplicatesConcurrentEnqueueRequests(t *testing.T) {
	j := setup(t)
	ids := make([]string, 5)
	var wait sync.WaitGroup
	for i := range ids {
		wait.Add(1)
		go func() {
			defer wait.Done()
			job, err := routes.Enqueue(context.Background(), j.Ctx, j.Actor, j.project, cstore.EventsPoll, j.connection, nil, nil)
			if err != nil {
				t.Error(err)
				return
			}
			value, _ := jsjson.ParseBytes(job)
			ids[i], _ = value.(*jsjson.Object).String("id")
		}()
	}
	wait.Wait()
	for _, id := range ids {
		if id != ids[0] {
			t.Fatalf("jobs %v, want one", ids)
		}
	}
	queued := j.queued(t)
	if len(queued) != 1 {
		t.Fatalf("%d jobs recorded", len(queued))
	}
	record := j.Record("controlJobs", ids[0])
	keys := record.Keys()
	wantKeys := []string{"id", "projectId", "revision", "createdAt", "updatedAt", "action", "targetId", "expectedRevision",
		"exampleIds", "actorId", "state", "result", "error", "startedAt", "completedAt"}
	if len(keys) != len(wantKeys) {
		t.Fatalf("keys %v, want %v", keys, wantKeys)
	}
	for i := range keys {
		if keys[i] != wantKeys[i] {
			t.Fatalf("keys %v, want %v", keys, wantKeys)
		}
	}
	if state, _ := record.String("state"); state != "queued" {
		t.Fatalf("state %s", state)
	}
}

// control-jobs.test.ts: rejects missing or invalid reviewed revision before recording intent.
func TestRejectsMissingOrInvalidReviewedRevision(t *testing.T) {
	j := setup(t)
	zero, negative := int64(0), int64(-1)
	for _, revision := range []*int64{nil, &zero, &negative} {
		_, err := routes.Enqueue(context.Background(), j.Ctx, j.Actor, j.project, cstore.BaselineAdopt, "baseline", revision, nil)
		if code(err) != domain.InvalidInput {
			t.Fatalf("revision %v: %v", revision, err)
		}
	}
	if queued := j.queued(t); len(queued) != 0 {
		t.Fatalf("jobs %v", queued)
	}
}

// control-jobs.test.ts: rejects unknown actions and targets from another project.
func TestRejectsUnknownActionsAndTargetsFromAnotherProject(t *testing.T) {
	j := setup(t)
	other := j.CreateProject("Other", "team/other")
	otherID, _ := other.String("id")
	if _, err := routes.Enqueue(context.Background(), j.Ctx, j.Actor, j.project, "__proto__", j.connection, nil, nil); code(err) != domain.InvalidInput {
		t.Fatalf("unknown action: %v", err)
	}
	if _, err := routes.Enqueue(context.Background(), j.Ctx, j.Actor, otherID, cstore.EventsPoll, j.connection, nil, nil); code(err) != domain.NotFound {
		t.Fatalf("another project's target: %v", err)
	}
	if queued := j.queued(t); len(queued) != 0 {
		t.Fatalf("jobs %v", queued)
	}
}

// A job needs the action's standing: a viewer cannot record a poll, and nothing is recorded.
func TestRefusesAnActorWithoutTheActionsStanding(t *testing.T) {
	j := setup(t)
	viewer := j.AddUser("viewer")
	if err := j.Services.Projects.Member(context.Background(), j.Actor, j.project, viewer.ID, ptr(cstore.Viewer), nil); err != nil {
		t.Fatal(err)
	}
	if _, err := routes.Enqueue(context.Background(), j.Ctx, viewer, j.project, cstore.EventsPoll, j.connection, nil, nil); code(err) != domain.Forbidden {
		t.Fatalf("viewer: %v", err)
	}
	if queued := j.queued(t); len(queued) != 0 {
		t.Fatalf("jobs %v", queued)
	}
}

func ptr[T any](value T) *T { return &value }
