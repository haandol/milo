// Package runcost estimates what a run cost from the installation's prices: the amount the write that ends a
// run freezes on its record, and the owning ADR paths a run's cost log line may name. An estimate is never a
// bill, and nothing here is a condition of any work.
package runcost

import (
	"errors"
	"regexp"
	"slices"
	"strconv"

	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain/budget"
)

// Prices are the installation's four prices, each nil while unset: input, cached input and output tokens in USD
// per million tokens, and Code Runtime active time in USD per hour. Milo has no default price.
type Prices struct {
	InputPerMillion       *float64
	CachedInputPerMillion *float64
	OutputPerMillion      *float64
	RuntimePerHour        *float64
}

// Complete reports whether all four prices are set; only then is an amount estimated.
func (p Prices) Complete() bool {
	return p.InputPerMillion != nil && p.CachedInputPerMillion != nil && p.OutputPerMillion != nil && p.RuntimePerHour != nil
}

// price is a non-negative decimal: up to nine digits, and up to nine after a point. The installation's template
// constrains its price parameters to the same form, empty allowed.
var price = regexp.MustCompile(`^[0-9]{1,9}(?:\.[0-9]{1,9})?$`)

// ErrPrice is a price setting that is neither empty nor a non-negative decimal.
var ErrPrice = errors.New("a price must be empty or a non-negative decimal")

// ParsePrice reads one price setting: nil when empty (unset), its value when a non-negative decimal, ErrPrice
// otherwise.
func ParsePrice(text string) (*float64, error) {
	if text == "" {
		return nil, nil
	}
	if !price.MatchString(text) {
		return nil, ErrPrice
	}
	value, err := strconv.ParseFloat(text, 64)
	if err != nil {
		return nil, ErrPrice
	}
	return &value, nil
}

// Tokens are a run's input, cached input and output tokens as its usage records them: none without usage, and
// the cached input never more than the input.
func Tokens(run *cstore.RunsClass) (input, cached, output float64) {
	if run.Usage == nil {
		return 0, 0, 0
	}
	input, output = run.Usage.InputTokens, run.Usage.OutputTokens
	if run.Usage.CachedInputTokens != nil {
		cached = min(*run.Usage.CachedInputTokens, input)
	}
	return input, cached, output
}

// Estimate is the cost of run as it ends at, at prices: (input − cached input) × input price + cached input ×
// cached price + output × output price, each per million tokens, plus the run's active time in hours × the hour
// price, in USD. It is nil while any price is unset.
func Estimate(run *cstore.RunsClass, prices Prices, at float64) *cstore.RunCostEstimate {
	if !prices.Complete() {
		return nil
	}
	input, cached, output := Tokens(run)
	tokens := (input-cached)**prices.InputPerMillion + cached**prices.CachedInputPerMillion + output**prices.OutputPerMillion
	usd := tokens/1_000_000 + budget.EndedActiveMS(run, at)/3_600_000**prices.RuntimePerHour
	return &cstore.RunCostEstimate{
		Usd: usd,
		Prices: cstore.CostPrices{
			InputPerMillion:       *prices.InputPerMillion,
			CachedInputPerMillion: *prices.CachedInputPerMillion,
			OutputPerMillion:      *prices.OutputPerMillion,
			RuntimePerHour:        *prices.RuntimePerHour,
		},
		At: at,
	}
}

// OwnerPathsMax bounds the owning ADR paths one cost log line names.
const OwnerPathsMax = 10

// plainPath is a plain repository path: segments of ASCII letters, digits, dots, underscores and hyphens,
// separated by single slashes, at most 256 characters.
var plainPath = regexp.MustCompile(`^[A-Za-z0-9._-]+(?:/[A-Za-z0-9._-]+)*$`)

// PlainPath reports whether path is a plain repository path: no other character, no `.` or `..` segment.
func PlainPath(path string) bool {
	if len(path) > 256 || !plainPath.MatchString(path) {
		return false
	}
	for start, i := 0, 0; i <= len(path); i++ {
		if i == len(path) || path[i] == '/' {
			if segment := path[start:i]; segment == "." || segment == ".." {
				return false
			}
			start = i + 1
		}
	}
	return true
}

// OwnerPaths are the owning ADR paths the approved decisions among decisions point to (their scope's owner
// path): plain repository paths only, each once, sorted, at most OwnerPathsMax.
func OwnerPaths(decisions []cstore.Decision) []string {
	paths := []string{}
	for _, decision := range decisions {
		if decision.Status != cstore.Approved || decision.Scope == nil {
			continue
		}
		if path := decision.Scope.Owner.Path; PlainPath(path) && !slices.Contains(paths, path) {
			paths = append(paths, path)
		}
	}
	slices.Sort(paths)
	if len(paths) > OwnerPathsMax {
		paths = paths[:OwnerPathsMax]
	}
	return paths
}
