package store

import (
	"strconv"
	"strings"
	"testing"

	"github.com/haandol/milo/server/internal/jsjson"
)

// operation is an operation record whose tier write is a tier label, with extra members spliced in: at the
// record's top level and inside the tier write.
func operation(top, tierWrite string) []byte {
	return []byte(`{"id":"o","projectId":"p","revision":1,"createdAt":1,"updatedAt":1,"key":"k","kind":"tier_label",` +
		`"actorId":"a","targetId":"t","state":"sent","fingerprint":"f","result":null,"transmissionStarted":true,` +
		`"tierWrite":{"kind":"tier_label","tier":"low"` + tierWrite + `}` + top + `}`)
}

func TestKnownLeavesAValidRecordAsStored(t *testing.T) {
	valid := operation("", "")
	if err := Validate("operations", valid); err != nil {
		t.Fatalf("the fixture is not a valid operation: %v", err)
	}
	if got := Records.Known("operations", valid); string(got) != string(valid) {
		t.Fatalf("a valid record changed: %s", got)
	}
}

// What a later release added, at any depth, is gone from the record read; everything else stays, in order.
func TestKnownDropsTheMembersALaterReleaseAdded(t *testing.T) {
	later := operation(`,"costEstimate":{"usd":1}`, `,"labelColor":"green"`)
	if Validate("operations", later) == nil {
		t.Fatal("the later release's record passed this release's contract")
	}
	known := Records.Known("operations", later)
	if err := Validate("operations", known); err != nil {
		t.Fatalf("the known record breaks the contract: %v\n%s", err, known)
	}
	if strings.Contains(string(known), "costEstimate") || strings.Contains(string(known), "labelColor") {
		t.Fatalf("an unknown member survived: %s", known)
	}
	if string(known) != string(operation("", "")) {
		t.Fatalf("known = %s", known)
	}
	var decoded Operation
	if err := Decode("operations", known, &decoded); err != nil || decoded.Key != "k" {
		t.Fatalf("decoded %+v, %v", decoded, err)
	}
}

// A union member is pruned by the branch its discriminator names: a member another branch knows is still
// unknown in this one.
func TestKnownPrunesAUnionByTheBranchItIs(t *testing.T) {
	// `digest` belongs to the tier comment branch, not to a tier label's.
	known := Records.Known("operations", operation("", `,"digest":"d"`))
	if strings.Contains(string(known), `"digest"`) || Validate("operations", known) != nil {
		t.Fatalf("known = %s", known)
	}
	comment := []byte(strings.Replace(string(operation("", "")), `"tierWrite":{"kind":"tier_label","tier":"low"}`,
		`"tierWrite":{"kind":"tier_comment","digest":"d","shows":true,"tier":"low"}`, 1))
	known = Records.Known("operations", comment)
	if strings.Contains(string(known), `"tier":"low"`) || !strings.Contains(string(known), `"digest":"d"`) ||
		Validate("operations", known) != nil {
		t.Fatalf("known = %s", known)
	}
}

// Another fault than an unknown member is left for the reader to refuse.
func TestKnownKeepsEveryOtherFault(t *testing.T) {
	missing := []byte(`{"id":"u","projectId":"installation","revision":1,"createdAt":1,"updatedAt":1,"name":"U","operator":false,"nickname":"x"}`)
	known := Records.Known("users", missing)
	if strings.Contains(string(known), "nickname") {
		t.Fatalf("known = %s", known)
	}
	if err := Validate("users", known); err == nil {
		t.Fatal("a user without enabled was accepted")
	}
	wrong := []byte(`{"id":"u","projectId":"installation","revision":"1","createdAt":1,"updatedAt":1,"name":"U","operator":false,"enabled":true}`)
	if got := Records.Known("users", wrong); string(got) != string(wrong) || Validate("users", got) == nil {
		t.Fatalf("known = %s", got)
	}
	for _, body := range []string{`not json`, `[]`} {
		if got := Records.Known("users", []byte(body)); string(got) != body {
			t.Fatalf("known %q = %s", body, got)
		}
	}
	if got := Records.Known("definitions/User", missing); string(got) != string(missing) {
		t.Fatalf("a non-kind was pruned: %s", got)
	}
}

func TestCheckRefusesAnUnknownMember(t *testing.T) {
	if err := Records.Check("operations", operation("", "")); err != nil {
		t.Fatal(err)
	}
	for _, body := range [][]byte{operation(`,"costEstimate":1`, ""), operation("", `,"labelColor":"green"`)} {
		if Records.Check("operations", body) == nil {
			t.Errorf("a record with an unknown member was accepted: %s", body)
		}
	}
}

// validatedFirst is Known as it was before it skipped validating a body with nothing to prune: the contract
// checked first, and only a body it refuses pruned.
func validatedFirst(t *testing.T, kind string, body []byte) []byte {
	if !isKind(kind) || Validate(kind, body) == nil {
		return body
	}
	value, err := jsjson.ParseBytes(body)
	if err != nil {
		return body
	}
	shapes, err := loadShapes()
	if err != nil {
		t.Fatal(err)
	}
	if !shapes.prune(kind+".json", value) {
		return body
	}
	known, err := jsjson.Stringify(value)
	if err != nil {
		return body
	}
	return known
}

// Known prunes before it validates, so a stored body is checked once on read, and returns what validating
// first returned.
func TestKnownReturnsWhatValidatingFirstDid(t *testing.T) {
	period := `{"id":"pp","projectId":"p","revision":1,"createdAt":1,"updatedAt":1,"trigger":"schedule","from":null,` +
		`"to":2,"requestIds":[],"outcome":"nothing","evaluated":[],"unevaluated":["r"],"reviewId":null,` +
		`"unevaluatedReasons":{"r":"allowance"}`
	if err := Validate("patternPeriods", []byte(period+`}`)); err != nil {
		t.Fatalf("the fixture is not a valid pattern period: %v", err)
	}
	cases := []struct{ name, kind, body string }{
		{"not JSON", "operations", `not json`},
		{"valid", "operations", string(operation("", ""))},
		{"invalid and unchanged", "users", `{"id":"u","projectId":"installation","revision":"1","createdAt":1,"updatedAt":1,"name":"U","operator":false,"enabled":true}`},
		{"invalid and changed", "operations", string(operation(`,"costEstimate":{"usd":1}`, `,"labelColor":"green"`))},
		{"valid with a member the contract leaves open", "patternPeriods", period + `}`},
		{"invalid with a member the contract leaves open", "patternPeriods", period + `,"later":true}`},
		{"not a kind", "definitions/User", `{"id":"u","nickname":"x"}`},
	}
	for _, c := range cases {
		want := validatedFirst(t, c.kind, []byte(c.body))
		if got := Records.Known(c.kind, []byte(c.body)); string(got) != string(want) {
			t.Errorf("%s: known = %s, want %s", c.name, got, want)
		}
	}
}

// A pass reads the same records again and again: a body Known already returned as stored is answered again
// without parsing it, and the same bytes come back.
func TestKnownAnswersABodyReadAgainWithoutParsingIt(t *testing.T) {
	body := []byte(strings.Replace(string(operation("", "")), `"key":"k"`, `"key":"read-again"`, 1))
	if got := Records.Known("operations", body); string(got) != string(body) {
		t.Fatalf("a valid record changed: %s", got)
	}
	parsing := testing.AllocsPerRun(20, func() { _, _ = jsjson.ParseBytes(body) })
	again := testing.AllocsPerRun(20, func() {
		if got := Records.Known("operations", body); string(got) != string(body) {
			t.Fatalf("a valid record changed: %s", got)
		}
	})
	if again >= parsing {
		t.Fatalf("reading the body again allocated %v times, parsing it once %v", again, parsing)
	}
	// A body with members to prune is pruned every time it is read.
	later := operation(`,"costEstimate":{"usd":1}`, "")
	for range 2 {
		if got := Records.Known("operations", later); strings.Contains(string(got), "costEstimate") {
			t.Fatalf("known = %s", got)
		}
	}
}

// What Known remembers stays bounded however many bodies a process reads.
func TestKnownRemembersABoundedNumberOfBodies(t *testing.T) {
	bodies := newStoredBodies()
	for i := range asStoredLimit + 1 {
		bodies.add(storedKey("operations", []byte(strconv.Itoa(i))))
	}
	if remembered := len(bodies.current) + len(bodies.previous); remembered > asStoredLimit {
		t.Fatalf("remembered %d bodies", remembered)
	}
	if !bodies.has(storedKey("operations", []byte(strconv.Itoa(asStoredLimit)))) {
		t.Fatal("the last body read was forgotten")
	}
}
