package platform

import (
	"errors"
	"math"
	"regexp"
	"strconv"
	"time"

	"github.com/haandol/milo/server/internal/jsjson"
)

// The installation-wide concurrent work: the default and the most an operator may choose. Core settings,
// defined here because the Go domain settings do not hold them yet.
const (
	DefaultConcurrency = 10
	MaxConcurrency     = 50
)

// The installation's rolling token cap: the total tokens its runs may record within DailyTokenWindowMS before
// no new work is assigned, by default and at most.
const (
	DefaultDailyTokenLimit = 400_000_000
	MaxDailyTokenLimit     = 1_000_000_000_000
	DailyTokenWindowMS     = 24 * 60 * 60 * 1000
)

// DefaultNamespace is the installation namespace of a component its environment names none for.
const DefaultNamespace = "milo"

// ErrDailyTokenLimit is a daily token limit setting that is not an integer from 1 to MaxDailyTokenLimit.
var ErrDailyTokenLimit = errors.New("the daily token limit must be an integer from 1 to " + strconv.Itoa(MaxDailyTokenLimit))

// ErrConcurrency is a concurrency setting that is not an integer from 1 to MaxConcurrency.
var ErrConcurrency = errors.New("concurrency must be an integer from 1 to " + strconv.Itoa(MaxConcurrency))

var (
	decimalNumber = regexp.MustCompile(`^[+-]?(?:[0-9]+\.?[0-9]*|\.[0-9]+)(?:[eE][+-]?[0-9]+)?$`)
	prefixedInt   = regexp.MustCompile(`^0(?:[xX][0-9a-fA-F]+|[oO][0-7]+|[bB][01]+)$`)
)

// jsNumber is a text read as JavaScript's Number reads it, NaN when it is not a number.
func jsNumber(text string) float64 {
	text = jsjson.Trim(text)
	switch {
	case text == "":
		return 0
	case decimalNumber.MatchString(text):
		// Out of range is ±Inf or 0, as in JavaScript.
		value, _ := strconv.ParseFloat(text, 64)
		return value
	case prefixedInt.MatchString(text):
		value, err := strconv.ParseUint(text[2:], map[byte]int{'x': 16, 'X': 16, 'o': 8, 'O': 8, 'b': 2, 'B': 2}[text[1]], 64)
		if err == nil {
			return float64(value)
		}
		return 1e300 // beyond any setting
	}
	return nan()
}

func nan() float64 { return math.NaN() }

// ConcurrencySetting reads the operator's concurrency setting: DefaultConcurrency when empty, otherwise a
// number as JavaScript reads it that must be an integer from 1 to MaxConcurrency (ErrConcurrency otherwise).
func ConcurrencySetting(value string) (int, error) {
	parsed, err := integerSetting(value, DefaultConcurrency, MaxConcurrency, ErrConcurrency)
	return int(parsed), err
}

// DailyTokenLimitSetting reads the operator's daily token limit: DefaultDailyTokenLimit when empty, otherwise a
// number as JavaScript reads it that must be an integer from 1 to MaxDailyTokenLimit (ErrDailyTokenLimit
// otherwise).
func DailyTokenLimitSetting(value string) (float64, error) {
	return integerSetting(value, DefaultDailyTokenLimit, MaxDailyTokenLimit, ErrDailyTokenLimit)
}

// integerSetting reads an operator's integer setting: fallback when empty, otherwise a number as JavaScript
// reads it that must be an integer from 1 to most (invalid otherwise).
func integerSetting(value string, fallback, most float64, invalid error) (float64, error) {
	if value == "" {
		return fallback, nil
	}
	parsed := jsNumber(value)
	if parsed != parsed || parsed < 1 || parsed > most || parsed != math.Trunc(parsed) {
		return 0, invalid
	}
	return parsed, nil
}

func systemNow() int64 { return time.Now().UnixMilli() }
