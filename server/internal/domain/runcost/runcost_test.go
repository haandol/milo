package runcost

import (
	"errors"
	"math"
	"testing"

	cstore "github.com/haandol/milo/server/internal/contract/store"
)

func priced(value float64) *float64 { return &value }

func allPrices() Prices {
	return Prices{InputPerMillion: priced(2), CachedInputPerMillion: priced(0.5), OutputPerMillion: priced(8), RuntimePerHour: priced(0.36)}
}

func near(a, b float64) bool { return math.Abs(a-b) < 1e-12 }

// The amount is (input − cached) × input + cached × cached + output × output, per million tokens, plus active
// hours × the hour price, at the prices given.
func TestEstimateIsTheContractsFormula(t *testing.T) {
	t.Parallel()
	cached := 400_000.0
	run := &cstore.RunsClass{ActiveMS: 1_800_000,
		Usage: &cstore.Usage{InputTokens: 1_000_000, CachedInputTokens: &cached, OutputTokens: 250_000}}
	got := Estimate(run, allPrices(), 1000)
	// 0.6M × 2 + 0.4M × 0.5 + 0.25M × 8 = 1.2 + 0.2 + 2 = 3.4; half an hour × 0.36 = 0.18.
	if got == nil || !near(got.Usd, 3.58) || got.At != 1000 {
		t.Fatalf("estimate %+v", got)
	}
	if got.Prices != (cstore.CostPrices{InputPerMillion: 2, CachedInputPerMillion: 0.5, OutputPerMillion: 8, RuntimePerHour: 0.36}) {
		t.Fatalf("prices %+v", got.Prices)
	}
	// Live active time counts up to the end, as the end records it.
	since := 400.0
	live := &cstore.RunsClass{ActiveMS: 0, ActiveSince: &since}
	if got := Estimate(live, allPrices(), since+3_600_000); got == nil || !near(got.Usd, 0.36) {
		t.Fatalf("live estimate %+v", got)
	}
	// No usage is no tokens; time is still priced.
	if got := Estimate(&cstore.RunsClass{ActiveMS: 3_600_000}, allPrices(), 0); got == nil || !near(got.Usd, 0.36) {
		t.Fatalf("estimate without usage %+v", got)
	}
}

// Without any one of the four prices there is no amount.
func TestEstimateNeedsAllFourPrices(t *testing.T) {
	t.Parallel()
	run := &cstore.RunsClass{ActiveMS: 1, Usage: &cstore.Usage{InputTokens: 1, OutputTokens: 1}}
	for i, unset := range []func(*Prices){
		func(p *Prices) { p.InputPerMillion = nil },
		func(p *Prices) { p.CachedInputPerMillion = nil },
		func(p *Prices) { p.OutputPerMillion = nil },
		func(p *Prices) { p.RuntimePerHour = nil },
	} {
		prices := allPrices()
		unset(&prices)
		if prices.Complete() || Estimate(run, prices, 0) != nil {
			t.Fatalf("price %d unset still estimated", i)
		}
	}
	if Estimate(run, Prices{}, 0) != nil {
		t.Fatal("no prices still estimated")
	}
}

// Cached input is a part of the input: a usage that claims more is priced as all cached, never negative.
func TestTokensKeepCachedWithinInput(t *testing.T) {
	t.Parallel()
	cached := 9.0
	input, gotCached, output := Tokens(&cstore.RunsClass{Usage: &cstore.Usage{InputTokens: 5, CachedInputTokens: &cached, OutputTokens: 2}})
	if input != 5 || gotCached != 5 || output != 2 {
		t.Fatalf("tokens %v %v %v", input, gotCached, output)
	}
}

func TestParsePriceTakesEmptyOrANonNegativeDecimal(t *testing.T) {
	t.Parallel()
	for text, want := range map[string]*float64{"": nil, "0": priced(0), "12.5": priced(12.5), "0.000000001": priced(1e-9)} {
		got, err := ParsePrice(text)
		if err != nil || (got == nil) != (want == nil) || (got != nil && *got != *want) {
			t.Fatalf("ParsePrice(%q) = %v, %v", text, got, err)
		}
	}
	for _, text := range []string{"-1", "+1", "1e2", "1.", ".1", "NaN", "1 ", "1,0", "1234567890"} {
		if _, err := ParsePrice(text); !errors.Is(err, ErrPrice) {
			t.Fatalf("ParsePrice(%q) = %v, want refused", text, err)
		}
	}
}

// Only approved decisions' plain owner paths count, each once, sorted and bounded.
func TestOwnerPathsArePlainApprovedPaths(t *testing.T) {
	t.Parallel()
	decision := func(status cstore.DecisionStatus, path string) cstore.Decision {
		return cstore.Decision{Status: status, Scope: &cstore.DecisionScope{Owner: cstore.DecisionScopeOwner{Path: path}}}
	}
	decisions := []cstore.Decision{
		decision(cstore.Approved, "docs/adr/orders/0001-order.md"),
		decision(cstore.Approved, "docs/adr/orders/0001-order.md"),
		decision(cstore.Approved, "docs/adr/billing/0001-billing.md"),
		decision(cstore.DecisionStatusProposed, "docs/adr/draft/0001-draft.md"),
		decision(cstore.Approved, "docs/adr/../secret.md"),
		decision(cstore.Approved, "docs/adr/주문 상태.md"),
		{Status: cstore.Approved},
	}
	got := OwnerPaths(decisions)
	if len(got) != 2 || got[0] != "docs/adr/billing/0001-billing.md" || got[1] != "docs/adr/orders/0001-order.md" {
		t.Fatalf("owner paths %q", got)
	}
	many := []cstore.Decision{}
	for i := range OwnerPathsMax + 5 {
		many = append(many, decision(cstore.Approved, "docs/adr/a/"+string(rune('a'+i))+".md"))
	}
	if got := OwnerPaths(many); len(got) != OwnerPathsMax {
		t.Fatalf("%d owner paths, want %d", len(got), OwnerPathsMax)
	}
}
