// Package telemetrytest is a local stand-in for CloudWatch's PromQL query endpoint in tests. It keeps the live
// service's limit on range selectors, so a query the live service rejects fails locally too; passing it is not
// evidence that the live service accepts or answers a query.
package telemetrytest

import (
	"fmt"
	"io"
	"net/http"
	"regexp"
	"strconv"
	"strings"
	"sync"
	"time"
)

// MaxRange is the longest range selector live CloudWatch PromQL accepts; a longer one is rejected with 400
// (`Range selector 604800000ms exceeds 86400000ms limit`).
const MaxRange = 24 * time.Hour

// rangeSelector is a range selector or a subquery's range: `[1d]`, `[1h30m]`, `[7d:1h]`.
var rangeSelector = regexp.MustCompile(`\[([0-9a-z]+)(?::[0-9a-z]*)?\]`)

var durationPart = regexp.MustCompile(`([0-9]+)(ms|s|m|h|d|w|y)`)

var units = map[string]time.Duration{
	"ms": time.Millisecond, "s": time.Second, "m": time.Minute, "h": time.Hour,
	"d": 24 * time.Hour, "w": 7 * 24 * time.Hour, "y": 365 * 24 * time.Hour,
}

// duration reads a PromQL duration such as `1d` or `1h30m`; false when it is not one.
func duration(text string) (time.Duration, bool) {
	parts := durationPart.FindAllStringSubmatch(text, -1)
	joined := ""
	var total time.Duration
	for _, part := range parts {
		joined += part[0]
		count, err := strconv.ParseInt(part[1], 10, 64)
		if err != nil {
			return 0, false
		}
		total += time.Duration(count) * units[part[2]]
	}
	return total, len(parts) > 0 && joined == text
}

// LongRange is the first range selector of the query longer than MaxRange, and whether there is one.
func LongRange(promql string) (time.Duration, bool) {
	for _, match := range rangeSelector.FindAllStringSubmatch(promql, -1) {
		if length, ok := duration(match[1]); ok && length > MaxRange {
			return length, true
		}
	}
	return 0, false
}

// Ranges are the query's range selectors, in order.
func Ranges(promql string) []time.Duration {
	var ranges []time.Duration
	for _, match := range rangeSelector.FindAllStringSubmatch(promql, -1) {
		if length, ok := duration(match[1]); ok {
			ranges = append(ranges, length)
		}
	}
	return ranges
}

// PromQL answers instant queries (`/api/v1/query`) as an HTTP client: a query with a range selector longer than
// MaxRange is rejected with 400 and the live service's kind of message, any other answers the scalar Value. It
// records every query it was asked.
type PromQL struct {
	Value   string
	mu      sync.Mutex
	queries []string
}

// Do answers one request.
func (p *PromQL) Do(request *http.Request) (*http.Response, error) {
	query := request.URL.Query().Get("query")
	p.mu.Lock()
	p.queries = append(p.queries, query)
	p.mu.Unlock()
	if request.URL.Path != "/api/v1/query" {
		return answer(http.StatusNotFound, `{"status":"error","errorType":"not_found"}`), nil
	}
	if length, long := LongRange(query); long {
		return answer(http.StatusBadRequest, fmt.Sprintf(`{"status":"error","errorType":"bad_data","error":"Range selector %dms exceeds %dms limit"}`,
			length.Milliseconds(), MaxRange.Milliseconds())), nil
	}
	return answer(http.StatusOK, `{"status":"success","data":{"resultType":"scalar","result":[1700000000,"`+p.Value+`"]}}`), nil
}

// Queries are the queries asked so far.
func (p *PromQL) Queries() []string {
	p.mu.Lock()
	defer p.mu.Unlock()
	return append([]string(nil), p.queries...)
}

func answer(status int, body string) *http.Response {
	return &http.Response{StatusCode: status, Body: io.NopCloser(strings.NewReader(body)), Header: http.Header{}}
}
