package platform

import (
	"errors"
	"math"
	"regexp"

	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/runcost"
	metrics "github.com/haandol/milo/server/internal/domain/telemetry"
	"github.com/haandol/milo/server/internal/jsjson"
)

// OperationsLogEntry is one operational log entry: an event name and the identifiers that find it again. It
// never carries request text, secrets, model output or provider errors; only closed-set codes and counts.
// Empty strings and nil numbers are absent.
type OperationsLogEntry struct {
	Event        string
	At           int64
	ProjectID    string
	RequestID    string
	RunID        string
	SessionID    string
	ConnectionID string
	Code         string
	// Ticket is the source ticket's human identifier, when it is a plain key such as `ABC-123` or `#7`.
	Ticket   string
	Failures *float64
	DueAt    *float64
	// Cost is a `run.cost` entry's estimate of the run's cost; nil on every other entry.
	Cost *CostLog
}

// CostLog is what a `run.cost` entry adds to its keys: the run's kind and model, its input, cached input and
// output tokens and active time, the four prices it was estimated at (nil while unset), the estimate in USD (nil:
// no price), whether it is canary work, and the plain owning ADR paths of its request's approved decisions.
type CostLog struct {
	Kind              string
	Model             string
	InputTokens       float64
	CachedInputTokens float64
	OutputTokens      float64
	ActiveMS          float64
	Prices            runcost.Prices
	USD               *float64
	Canary            bool
	ADRPaths          []string
}

// Object is the entry as the TypeScript server writes it: event, at, the identifiers, the ticket, the counts;
// a cost entry then has every cost member, null where a price or the estimate is missing.
func (e OperationsLogEntry) Object() *jsjson.Object {
	object := jsjson.Obj("event", e.Event, "at", e.At)
	for _, field := range []struct{ key, value string }{
		{"projectId", e.ProjectID}, {"requestId", e.RequestID}, {"runId", e.RunID}, {"sessionId", e.SessionID},
		{"connectionId", e.ConnectionID}, {"code", e.Code}, {"ticket", e.Ticket},
	} {
		if field.value != "" {
			object.Set(field.key, field.value)
		}
	}
	if e.Failures != nil {
		object.Set("failures", *e.Failures)
	}
	if e.DueAt != nil {
		object.Set("dueAt", *e.DueAt)
	}
	if cost := e.Cost; cost != nil {
		number := func(value *float64) any {
			if value == nil {
				return nil
			}
			return *value
		}
		var model any
		if cost.Model != "" {
			model = cost.Model
		}
		paths := make([]any, len(cost.ADRPaths))
		for i, path := range cost.ADRPaths {
			paths[i] = path
		}
		object.Set("kind", cost.Kind).Set("model", model).
			Set("inputTokens", cost.InputTokens).Set("cachedInputTokens", cost.CachedInputTokens).
			Set("outputTokens", cost.OutputTokens).Set("activeMs", cost.ActiveMS).
			Set("inputPricePerMillion", number(cost.Prices.InputPerMillion)).
			Set("cachedInputPricePerMillion", number(cost.Prices.CachedInputPerMillion)).
			Set("outputPricePerMillion", number(cost.Prices.OutputPerMillion)).
			Set("runtimePricePerHour", number(cost.Prices.RuntimePerHour)).
			Set("estimatedUsd", number(cost.USD)).Set("canary", cost.Canary).Set("adrPaths", paths)
	}
	return object
}

// Line is the entry's operational log line: its JSON after `"log":"milo_operations"`, then, for an entry of a
// run, the run's trace (`traceId`), which its execution spans and agent traces carry.
func (e OperationsLogEntry) Line() []byte {
	line := jsjson.Obj("log", "milo_operations")
	entry := e.Object()
	for _, key := range entry.Keys() {
		value, _ := entry.Get(key)
		line.Set(key, value)
	}
	if e.RunID != "" {
		line.Set("traceId", metrics.RunTraceID(e.RunID))
	}
	return append(jsjson.MustStringify(line), '\n')
}

// LogKeys are what an operational log entry is keyed by; values that are not plain keys are left out.
type LogKeys struct {
	ProjectID    string
	RequestID    string
	Ticket       string
	RunID        string
	SessionID    string
	ConnectionID string
	Code         string
	Failures     *float64
	DueAt        *float64
	// Cost makes the entry a cost entry (see CostLog).
	Cost *CostLog
}

var (
	logIdentifier = regexp.MustCompile(`^[A-Za-z0-9][A-Za-z0-9._:-]{0,127}$`)
	logTicket     = regexp.MustCompile(`^#?[A-Za-z0-9][A-Za-z0-9._-]{0,63}$`)
	// logModel is a model name or inference profile, an ARN included.
	logModel = regexp.MustCompile(`^[A-Za-z0-9][A-Za-z0-9._:/-]{0,255}$`)
)

// Logging reports whether operational log entries are kept anywhere.
func (c *Context) Logging() bool { return c.operationsLog != nil }

// Log writes one operational log entry keyed by request, ticket, run and session. Identifiers that are not
// plain keys and numbers that are not finite are left out, and logging never fails the work it describes.
func (c *Context) Log(event string, keys LogKeys) {
	if c.operationsLog == nil {
		return
	}
	defer func() { _ = recover() }()
	entry := OperationsLogEntry{Event: event, At: c.Now()}
	identifier := func(value string) string {
		if logIdentifier.MatchString(value) {
			return value
		}
		return ""
	}
	entry.ProjectID, entry.RequestID, entry.RunID = identifier(keys.ProjectID), identifier(keys.RequestID), identifier(keys.RunID)
	entry.SessionID, entry.ConnectionID, entry.Code = identifier(keys.SessionID), identifier(keys.ConnectionID), identifier(keys.Code)
	if logTicket.MatchString(keys.Ticket) {
		entry.Ticket = keys.Ticket
	}
	finite := func(value *float64) *float64 {
		if value == nil || math.IsInf(*value, 0) || math.IsNaN(*value) {
			return nil
		}
		copied := *value
		return &copied
	}
	entry.Failures, entry.DueAt = finite(keys.Failures), finite(keys.DueAt)
	if cost := keys.Cost; cost != nil {
		count := func(value float64) float64 {
			if math.IsInf(value, 0) || math.IsNaN(value) || value < 0 {
				return 0
			}
			return value
		}
		kept := &CostLog{Kind: identifier(cost.Kind), InputTokens: count(cost.InputTokens),
			CachedInputTokens: count(cost.CachedInputTokens), OutputTokens: count(cost.OutputTokens),
			ActiveMS: count(cost.ActiveMS), USD: finite(cost.USD), Canary: cost.Canary, ADRPaths: []string{},
			Prices: runcost.Prices{InputPerMillion: finite(cost.Prices.InputPerMillion),
				CachedInputPerMillion: finite(cost.Prices.CachedInputPerMillion),
				OutputPerMillion:      finite(cost.Prices.OutputPerMillion), RuntimePerHour: finite(cost.Prices.RuntimePerHour)}}
		if logModel.MatchString(cost.Model) {
			kept.Model = cost.Model
		}
		for _, path := range cost.ADRPaths {
			if runcost.PlainPath(path) && len(kept.ADRPaths) < runcost.OwnerPathsMax {
				kept.ADRPaths = append(kept.ADRPaths, path)
			}
		}
		entry.Cost = kept
	}
	c.operationsLog(entry)
}

// ErrPanicked marks a failure that was a recovered panic; LogUnrecorded logs it as `control_panic`.
var ErrPanicked = errors.New("control work panicked")

// LogUnrecorded writes, as the operational log entry `control.<part>_failed`, the failure of a part of the control
// work whose failure no record keeps and the next pass tries again, so the failure is seen while it repeats.
// The entry's code is the failure's public category: `control_panic` for a recovered panic (see ErrPanicked), the
// code of a domain failure, `internal_error` for any other. The failure itself, which may hold provider or
// repository text, is never logged. A nil failure logs nothing.
func (c *Context) LogUnrecorded(part string, err error, keys LogKeys) {
	if err == nil {
		return
	}
	code := string(domain.InternalError)
	var public *domain.Error
	switch {
	case errors.Is(err, ErrPanicked):
		code = "control_panic"
	case errors.As(err, &public):
		code = string(public.Code)
	}
	keys.Code = code
	c.Log("control."+part+"_failed", keys)
}
