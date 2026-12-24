package control

import (
	"compress/gzip"
	"context"
	"encoding/json"
	"io"
	"os"
	"strings"
	"sync"
	"testing"

	"github.com/haandol/milo/server/internal/api/apitest"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
)

// This file loads what the TypeScript tests did in the control plane, as the recorded TypeScript behavior,
// testdata/typescript-control.json.gz, holds it: every entry call a passing TypeScript test made — a dispatcher
// pass ("dispatchPass"), a conductor step ("conductorStep"), the record of a conductor's end
// ("recordConductorEnd"), the control jobs ("jobs.enqueue", "jobs.tick", "jobs.idle", "jobs.detach",
// "jobs.handOver", "jobs.recover", "jobs.close"), the local worker's work ("worker.recover", "worker.tick",
// "worker.close") and the runs service's step ("runs.advance") — in the order the test made them, each with the
// clock, the records, the project secrets and the registered values it started from, the calls it made on its
// ports, and the records, clock and answer or failure it ended with. A Go test seeds a store with a call's records
// (seedState), enacts the TypeScript test against the Go port and compares (stateRecords, recStoreRecords).
//
// The names this file gives the package: fixture, recordedTestCase, recordedCall, recordedPortCall, recordedSecret,
// recordedFixture, recordedTest, seedState, stateRecords and recStoreRecords.

// recordedKinds are the document kinds the recorder read (the kinds testdata/typescript-control.json.gz records).
var recordedKinds = []string{"users", "memberships", "reviewers", "projects", "profiles", "baselines", "ontologies",
	"requests", "decisions", "runs", "pulls", "examples", "policies", "operations", "feedback", "reviews", "evolutions",
	"evaluationCases", "benchmarks", "patternPeriods", "factoryDefinitions", "factoryLoopDefinitions", "factoryDrafts",
	"authFlows", "controlJobs", "runtimeExecutions", "ticketStatuses", "ticketReviews", "screens", "eventConnections",
	"eventReceipts"}

// fixture is the recorder's output: every record and record set kept once, and the tests naming them by index.
type fixture struct {
	Limits struct {
		// CallsPerTest is how many calls of a test were recorded at most, the first ones.
		CallsPerTest int `json:"callsPerTest"`
		// FullPerTest is how many calls of a test keep their records afterwards and port calls.
		FullPerTest int    `json:"fullPerTest"`
		Note        string `json:"note"`
	} `json:"limits"`
	// Records are record texts as the TypeScript store kept them.
	Records []string `json:"records"`
	// States are record sets: by kind, the indexes of their records in Records, in id order.
	States []map[string][]int `json:"states"`
	Tests  []recordedTestCase `json:"tests"`

	// parsed are the records' ids and texts in jsjson's form, each record parsed once per fixture (see
	// recordAt); nothing else edits them.
	parsed  sync.Once
	records []parsedRecord
}

// parsedRecord is a recorded record's id and its JSON in jsjson's form.
type parsedRecord struct{ id, text string }

// recordAt is the fixture's record at index as recRecord reads it. The records are parsed on the first call, once
// per fixture; what it answers are strings, which no caller can change for another.
func (f *fixture) recordAt(t testing.TB, index int) parsedRecord {
	t.Helper()
	f.parsed.Do(func() {
		records := make([]parsedRecord, len(f.Records))
		for i, text := range f.Records {
			id, canonical := recRecord(t, []byte(text))
			records[i] = parsedRecord{id: id, text: canonical}
		}
		f.records = records
	})
	if len(f.records) != len(f.Records) {
		t.Fatal("the fixture's records were not read")
	}
	return f.records[index]
}

// recordedTestCase is one passing TypeScript test and the entry calls it made.
type recordedTestCase struct {
	// Name is "file > describe > it".
	Name    string `json:"name"`
	File    string `json:"file"`
	Outcome string `json:"outcome"`
	// Total is how many entry calls the test made, recorded or not.
	Total int            `json:"total"`
	Calls []recordedCall `json:"calls"`
}

// recordedCall is one entry call of a test.
type recordedCall struct {
	Call string `json:"call"`
	// Args are the call's arguments: for dispatchPass {options} (functions as "[function]"), for conductorStep
	// {event, sliceMs, telemetryWaitMs}, for recordConductorEnd {event, stateMachineArn}, for the control jobs and
	// the runs service the argument list (an actor as its id), for the worker's work [].
	Args json.RawMessage `json:"args"`
	// Now is the services' clock when the call began; NowAfter when it ended.
	Now      int64 `json:"now"`
	NowAfter int64 `json:"nowAfter"`
	// Before is the record set the call began with; After the one it ended with, nil past Limits.FullPerTest.
	Before    int              `json:"before"`
	After     *int             `json:"after"`
	Secrets   []recordedSecret `json:"secrets"`
	Sensitive []string         `json:"sensitive"`
	// Answer is the call's answer (null for none); Failure its failure's code (a domain code, "invalid_input" for a
	// schema failure, "thrown" for any other), nil when it answered.
	Answer  json.RawMessage `json:"answer"`
	Failure *string         `json:"failure"`
	// Overlapping is true when another entry call of the test, or a write of another caller (the test, the work an
	// earlier call started beside itself), ran while this call did: its records before and after may hold those
	// writes.
	Overlapping bool `json:"overlapping"`
	// Ports are the calls it made on the runner, the conductors, the source provider and the trackers ("events"),
	// in the order it made them; nil past Limits.FullPerTest. A tracker's capabilities are in Capabilities instead.
	Ports        []recordedPortCall         `json:"ports"`
	PortsDropped int                        `json:"portsDropped"`
	Capabilities map[string]json.RawMessage `json:"capabilities"`
}

// recordedPortCall is one call a recorded call made on a port, its arguments in brief: a credential as
// "[credential]", a signal as "[signal]", a function as "[function]", objects two levels deep and a deeper record as
// {id, revision}.
type recordedPortCall struct {
	Port      string          `json:"port"`
	Operation string          `json:"operation"`
	Args      json.RawMessage `json:"args"`
	Answer    json.RawMessage `json:"answer"`
	Failure   *string         `json:"failure"`
	// Kind is the failure's kind: domain, infrastructure, detached or thrown.
	Kind *string `json:"kind"`
	// Pending is true when the port had not answered by the time the call ended.
	Pending bool `json:"pending"`
}

// recordedSecret is a project's sealed secret.
type recordedSecret struct {
	ProjectID  string           `json:"projectId"`
	ID         string           `json:"id"`
	Credential store.Credential `json:"credential"`
}

var (
	recOnce    sync.Once
	recLoaded  *fixture
	recLoadErr error
)

// recordedFixture is the recorded fixture, read once per test process.
func recordedFixture(t testing.TB) *fixture {
	t.Helper()
	recOnce.Do(func() { recLoaded, recLoadErr = recReadFixture("testdata/typescript-control.json.gz") })
	if recLoadErr != nil {
		t.Fatal(recLoadErr)
	}
	return recLoaded
}

func recReadFixture(path string) (*fixture, error) {
	file, err := os.Open(path)
	if err != nil {
		return nil, err
	}
	defer file.Close()
	reader, err := gzip.NewReader(file)
	if err != nil {
		return nil, err
	}
	data, err := io.ReadAll(reader)
	if err != nil {
		return nil, err
	}
	var f fixture
	if err := json.Unmarshal(data, &f); err != nil {
		return nil, err
	}
	return &f, nil
}

// recordedTest is the one recorded test whose name holds name; it fails when none or several do.
func recordedTest(t testing.TB, name string) *recordedTestCase {
	t.Helper()
	f := recordedFixture(t)
	var found []*recordedTestCase
	for i := range f.Tests {
		if strings.Contains(f.Tests[i].Name, name) {
			found = append(found, &f.Tests[i])
		}
	}
	switch len(found) {
	case 0:
		t.Fatalf("no recorded test holds %q", name)
	case 1:
		return found[0]
	}
	names := make([]string, len(found))
	for i, c := range found {
		names[i] = c.Name
	}
	t.Fatalf("%d recorded tests hold %q:\n  %s", len(found), name, strings.Join(names, "\n  "))
	return nil
}

// call is the n-th (from 0) recorded call of the test named name ("dispatchPass", "jobs.tick", ...).
func (c *recordedTestCase) call(t testing.TB, name string, n int) *recordedCall {
	t.Helper()
	seen := 0
	for i := range c.Calls {
		if c.Calls[i].Call == name {
			if seen == n {
				return &c.Calls[i]
			}
			seen++
		}
	}
	t.Fatalf("%s: %d recorded %s calls, none at %d", c.Name, seen, name, n)
	return nil
}

// seedState writes into s, an empty store such as apitest.NewDatabase(t).Store(), the records the call began with,
// each at its recorded revision (every revision up to it is put, so later conditional writes find it), the project
// secrets and the registered sensitive values.
func seedState(t testing.TB, s *store.Store, f *fixture, call *recordedCall) {
	t.Helper()
	err := s.Atomic(context.Background(), func(ctx context.Context) error {
		for kind, items := range f.States[call.Before] {
			for _, item := range items {
				raw := json.RawMessage(f.Records[item])
				var entity struct {
					Revision int64 `json:"revision"`
				}
				if err := json.Unmarshal(raw, &entity); err != nil {
					return err
				}
				for expected := int64(0); expected < max(entity.Revision, 1); expected++ {
					if _, err := s.Put(ctx, store.Kind(kind), raw, expected); err != nil {
						return err
					}
				}
			}
		}
		for _, secret := range call.Secrets {
			if err := s.SaveSecret(ctx, secret.ProjectID, secret.ID, secret.Credential); err != nil {
				return err
			}
		}
		return nil
	})
	if err != nil {
		t.Fatal(err)
	}
	for _, value := range call.Sensitive {
		s.RegisterSensitiveValue(value)
	}
}

// stateRecords are the records of the fixture's record set index by kind and id, each as its JSON in jsjson's form.
// The maps are the caller's own.
func stateRecords(t testing.TB, f *fixture, index int) map[string]map[string]string {
	t.Helper()
	out := map[string]map[string]string{}
	for kind, items := range f.States[index] {
		out[kind] = map[string]string{}
		for _, item := range items {
			r := f.recordAt(t, item)
			out[kind][r.id] = r.text
		}
	}
	return out
}

// recStoreRecords are every record of the store by kind and id, in the form of stateRecords.
func recStoreRecords(t testing.TB, s *store.Store) map[string]map[string]string {
	t.Helper()
	out := map[string]map[string]string{}
	for _, kind := range recordedKinds {
		raws, err := s.List(context.Background(), store.Kind(kind), nil)
		if err != nil {
			t.Fatal(err)
		}
		if len(raws) == 0 {
			continue
		}
		out[kind] = map[string]string{}
		for _, raw := range raws {
			id, text := recRecord(t, raw)
			out[kind][id] = text
		}
	}
	return out
}

func recRecord(t testing.TB, raw []byte) (string, string) {
	t.Helper()
	value, err := jsjson.ParseBytes(raw)
	if err != nil {
		t.Fatal(err)
	}
	object, ok := value.(*jsjson.Object)
	if !ok {
		t.Fatalf("a record is not an object: %s", raw)
	}
	id, _ := object.String("id")
	return id, string(jsjson.MustStringify(object))
}

// TestRecordedFixtureSeeds loads the fixture, seeds a store with a recorded call's records and reads them back as
// they were recorded.
func TestRecordedFixtureSeeds(t *testing.T) {
	t.Parallel()
	f := recordedFixture(t)
	if len(f.Tests) == 0 {
		t.Fatal("the fixture records no test")
	}
	files := map[string]bool{}
	for _, c := range f.Tests {
		files[c.File] = true
	}
	for _, file := range []string{"control-steps.test.ts", "dispatch-ticks.test.ts", "control-jobs.test.ts"} {
		if !files[file] {
			t.Errorf("the fixture records no test of %s", file)
		}
	}
	// The call that began with the most records.
	var chosen *recordedCall
	size := func(call *recordedCall) int {
		n := 0
		for _, items := range f.States[call.Before] {
			n += len(items)
		}
		return n
	}
	for i := range f.Tests {
		for j := range f.Tests[i].Calls {
			if call := &f.Tests[i].Calls[j]; chosen == nil || size(call) > size(chosen) {
				chosen = call
			}
		}
	}
	s := apitest.NewDatabase(t).Store()
	seedState(t, s, f, chosen)
	want := stateRecords(t, f, chosen.Before)
	got := recStoreRecords(t, s)
	for kind, records := range want {
		for id, text := range records {
			if got[kind][id] != text {
				t.Errorf("%s %s:\n got %s\nwant %s", kind, id, got[kind][id], text)
			}
		}
		if len(got[kind]) != len(records) {
			t.Errorf("%s: %d records, want %d", kind, len(got[kind]), len(records))
		}
	}
	for _, secret := range chosen.Secrets {
		credential, err := s.Secret(context.Background(), secret.ProjectID, secret.ID)
		if err != nil || credential.Token != secret.Credential.Token {
			t.Errorf("secret %s: %v", secret.ID, err)
		}
	}
	// A recorded test is found by part of its name, and its calls by name and order.
	c := recordedTest(t, f.Tests[0].Name)
	if first := c.call(t, c.Calls[0].Call, 0); first != &c.Calls[0] {
		t.Error("the first call of a test is not found by its name")
	}
}
