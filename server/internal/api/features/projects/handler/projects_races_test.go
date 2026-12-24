package projectshandler

import (
	"context"
	"errors"
	"maps"
	"slices"
	"sync"
	"testing"

	"github.com/haandol/milo/server/internal/api/features/projects/handler/replaytest"
	"github.com/haandol/milo/server/internal/api/platform"
	sourceport "github.com/haandol/milo/server/internal/connectors/source"
	rt "github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
)

// failingAudit is a store whose audit insert fails, as a database trigger makes it fail.
type failingAudit struct{ platform.StateStore }

func (failingAudit) Audit(context.Context, string, string, string, string, int64) error {
	return errors.New("test audit failure")
}

func sameRecords(t *testing.T, got, want map[string]map[string]string) {
	t.Helper()
	if !maps.EqualFunc(got, want, func(a, b map[string]string) bool { return maps.Equal(a, b) }) {
		t.Fatalf("records\n got %v\nwant %v", got, want)
	}
}

func secretCount(t *testing.T, w *replaytest.World) int {
	t.Helper()
	var n int
	if err := w.Pool.QueryRow(t.Context(), "SELECT COUNT(*) FROM secrets").Scan(&n); err != nil {
		t.Fatal(err)
	}
	return n
}

// tests/project-access.test.ts (rolls back project, credential, and membership writes if the audit insert
// fails): the connection is one transaction, so a failed audit insert leaves no project, profile, membership or
// sealed credential, and its failure carries neither the database's text nor the credential.
func TestCreateRollsBackWhenTheAuditFails(t *testing.T) {
	f := servicesFixture(t)
	c := succeeded(t, f, "create")
	w := replaytest.Start(t, f, c, c.Source, func(d *platform.Dependencies) { d.Store = failingAudit{d.Store} })
	before, secrets := w.Records(t), secretCount(t, w)
	args := replaytest.Object(t, c.Args)
	actor, _ := args.Get("actor")
	raw, _ := args.Get("raw")
	_, err := projectsOf(w).Create(t.Context(), replaytest.Actor(t, actor), raw)
	if err == nil || replaytest.Code(err) != "" || w.Source.Calls() != len(c.Source) {
		t.Fatalf("failure = %v after %d provider calls, want the audit's after %d", err, w.Source.Calls(), len(c.Source))
	}
	sameRecords(t, w.Records(t), before)
	if n := secretCount(t, w); n != secrets {
		t.Fatalf("%d sealed credentials, want %d", n, secrets)
	}
}

// demotingSource demotes the actor while the provider reads the workflow's source evidence.
type demotingSource struct {
	*replaytest.Source
	demote func(ctx context.Context)
	once   sync.Once
}

func (s *demotingSource) Snapshot(ctx context.Context, connection cstore.SourceConnection, credential sourceport.Credential, sha string) (*rt.RuntimeSnapshot, error) {
	s.once.Do(func() { s.demote(ctx) })
	return s.Source.Snapshot(ctx, connection, credential, sha)
}

// tests/workflow-profile.test.ts (checks the current administrator again after resolving workflow source
// evidence): an administrator demoted to viewer while the provider reads the selected workflow's evidence
// selects nothing (forbidden), and the project stands as it did right after the demotion.
func TestActivationRechecksTheAdministratorAfterSourceEvidence(t *testing.T) {
	f := servicesFixture(t)
	reviewed := f.Find(t, "checks the current administrator again after resolving workflow source evidence", "profile", 0)
	args := replaytest.Object(t, reviewed.Args)
	actorValue, _ := args.Get("actor")
	actor := replaytest.Actor(t, actorValue)
	project, _ := args.String("projectId")
	expected, _ := args.Number("expected")
	profileID, _ := replaytest.Object(t, reviewed.Result).String("id")
	// The selection reads the same source evidence the candidate's review read.
	after := reviewed
	after.Before = reviewed.After
	var demoted map[string]map[string]string
	var source *demotingSource
	w := replaytest.Start(t, f, after, reviewed.Source, func(d *platform.Dependencies) {
		source = &demotingSource{Source: d.Source.(*replaytest.Source)}
		d.Source = source
	})
	source.demote = func(ctx context.Context) {
		admin, err := w.Ctx.Administrator(ctx, project)
		if err != nil || admin == nil {
			t.Fatal("no administrator", err)
		}
		viewer := cstore.Viewer
		if err := projectsOf(w).Member(ctx, admin, project, actor.ID, &viewer, nil); err != nil {
			t.Fatal(err)
		}
		demoted = w.Records(t)
	}
	_, err := projectsOf(w).ActivateProfile(t.Context(), actor, project, profileID, int64(expected))
	if replaytest.Code(err) != domain.Forbidden {
		t.Fatalf("failure = %v, want forbidden", err)
	}
	if demoted == nil {
		t.Fatal("the source evidence was not read")
	}
	sameRecords(t, w.Records(t), demoted)
}

// Two administrators changing a project at the same revision at once: one change is stored, the other is a
// conflict, and the project moves one revision and one authority epoch.
func TestConcurrentChangesAdmitOne(t *testing.T) {
	f := servicesFixture(t)
	c := succeeded(t, f, "change")
	w := replaytest.Start(t, f, c, nil)
	args := replaytest.Object(t, c.Args)
	actor, _ := args.Get("actor")
	project, _ := args.String("projectId")
	raw, _ := args.Get("raw")
	before := typed[cstore.Project](t, "projects", mustGet(t, w, project))
	var wait sync.WaitGroup
	failures := make([]error, 2)
	for i := range failures {
		wait.Add(1)
		go func() {
			defer wait.Done()
			_, failures[i] = projectsOf(w).Change(context.Background(), replaytest.Actor(t, actor), project, raw)
		}()
	}
	wait.Wait()
	stored := 0
	for _, err := range failures {
		switch {
		case err == nil:
			stored++
		case replaytest.Code(err) != domain.Conflict:
			t.Fatalf("failure = %v, want conflict", err)
		}
	}
	after := typed[cstore.Project](t, "projects", mustGet(t, w, project))
	if stored != 1 || after.Revision != before.Revision+1 || after.AuthorityEpoch != before.AuthorityEpoch+1 {
		t.Fatalf("%d stored, revision %v → %v, epoch %v → %v", stored, before.Revision, after.Revision, before.AuthorityEpoch, after.AuthorityEpoch)
	}
	entries, err := w.Store.History(t.Context(), project, 0, 100)
	if err != nil || len(entries) != 1 || entries[0].Action != "project.changed" {
		t.Fatalf("audit %+v (%v)", entries, err)
	}
}

// succeeded is the first recorded call of the kind that succeeded.
func succeeded(t *testing.T, f *replaytest.Fixture, call string) replaytest.Case {
	t.Helper()
	for _, c := range f.Cases {
		if c.Call == call && c.Failure == nil {
			return c
		}
	}
	t.Fatalf("no recorded %s call succeeded", call)
	return replaytest.Case{}
}

func mustGet(t *testing.T, w *replaytest.World, id string) []byte {
	t.Helper()
	raw, err := w.Store.Require(t.Context(), "projects", id)
	if err != nil {
		t.Fatal(err)
	}
	return raw
}

// racingSource runs a race while the provider answers the reconnection's probe.
type racingSource struct {
	*replaytest.Source
	race func(ctx context.Context)
	once sync.Once
}

func (s *racingSource) Probe(ctx context.Context, target sourceport.Target, credential sourceport.Credential) (*sourceport.ProbeResult, error) {
	result, err := s.Source.Probe(ctx, target, credential)
	s.once.Do(func() { s.race(ctx) })
	return result, err
}

// tests/connection-recovery.test.ts (preserves the winning connection and credentials when a pending reconnect
// becomes stale, revoked, downgraded or disabled): a reconnection whose project changed, or whose administrator
// lost the role or was disabled, while the provider answered stores nothing — no connection, no replacement
// credential, no audit entry — and fails as conflict, forbidden or unauthenticated.
func TestPendingReconnectKeepsTheWinningConnection(t *testing.T) {
	f := servicesFixture(t)
	c := f.Find(t, "does not overwrite a newer connection with the failed result of an older probe", "reconnect", 0)
	for _, race := range []struct {
		name string
		want domain.Code
	}{{"stale", domain.Conflict}, {"revoked", domain.Forbidden}, {"downgraded", domain.Forbidden}, {"disabled", domain.Unauthenticated}} {
		t.Run(race.name, func(t *testing.T) {
			var source *racingSource
			w := replaytest.Start(t, f, c, c.Source, func(d *platform.Dependencies) {
				source = &racingSource{Source: d.Source.(*replaytest.Source)}
				d.Source = source
			})
			ctx := t.Context()
			args := replaytest.Object(t, c.Args)
			adminValue, _ := args.Get("actor")
			admin := replaytest.Actor(t, adminValue)
			projectID, _ := args.String("projectId")
			userRaw, err := w.Store.Require(ctx, "users", admin.ID)
			if err != nil {
				t.Fatal(err)
			}
			reconnector, _ := record(userRaw)
			reconnector = reconnector.Clone().Set("id", "reconnector").Set("revision", 0.0).Set("name", "reconnector").Set("operator", false)
			if err := w.Store.Atomic(ctx, func(ctx context.Context) error {
				_, err := w.Store.Put(ctx, "users", jsjson.MustStringify(reconnector), 0)
				return err
			}); err != nil {
				t.Fatal(err)
			}
			role := cstore.Admin
			if err := projectsOf(w).Member(ctx, admin, projectID, "reconnector", &role, nil); err != nil {
				t.Fatal(err)
			}
			project := typed[cstore.Project](t, "projects", mustGet(t, w, projectID))
			var won map[string]map[string]string
			var history []string
			secrets := -1
			source.race = func(ctx context.Context) {
				switch race.name {
				case "stale":
					_, err = projectsOf(w).Change(ctx, admin, projectID, jsjson.Obj("revision", project.Revision, "ontologyEnabled", true))
				case "disabled":
					err = w.Store.Atomic(ctx, func(ctx context.Context) error {
						raw, err := w.Store.Require(ctx, "users", "reconnector")
						if err != nil {
							return err
						}
						user, _ := record(raw)
						_, err = w.Store.Put(ctx, "users", jsjson.MustStringify(user.Clone().Set("enabled", false)), 1)
						return err
					})
				default:
					var changed *cstore.RoleEnum
					if race.name == "downgraded" {
						contributor := cstore.Contributor
						changed = &contributor
					}
					err = projectsOf(w).Member(ctx, admin, projectID, "reconnector", changed, nil)
				}
				if err != nil {
					t.Fatal(err)
				}
				won, history, secrets = w.Records(t), auditOf(t, w, projectID), secretCount(t, w)
			}
			input := replaytest.Object(t, c.Args)
			raw, _ := input.Get("raw")
			raw = raw.(*jsjson.Object).Clone().Set("revision", project.Revision)
			_, err = projectsOf(w).Reconnect(ctx, replaytest.Actor(t, replaytest.Value(t, jsjson.MustStringify(reconnector))), projectID, raw)
			if replaytest.Code(err) != race.want {
				t.Fatalf("failure = %v, want %s", err, race.want)
			}
			if won == nil {
				t.Fatal("the provider was not asked")
			}
			sameRecords(t, w.Records(t), won)
			if got := auditOf(t, w, projectID); !slices.Equal(got, history) {
				t.Fatalf("audit %q, want %q", got, history)
			}
			if n := secretCount(t, w); n != secrets {
				t.Fatalf("%d sealed credentials, want %d", n, secrets)
			}
		})
	}
}

func auditOf(t *testing.T, w *replaytest.World, projectID string) []string {
	t.Helper()
	entries, err := w.Store.History(t.Context(), projectID, 0, 100)
	if err != nil {
		t.Fatal(err)
	}
	out := make([]string, len(entries))
	for i, entry := range entries {
		out[i] = entry.ActorID + " " + entry.Action + " " + entry.TargetID
	}
	return out
}
