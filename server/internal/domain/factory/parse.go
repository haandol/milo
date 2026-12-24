package factory

import (
	"encoding/json"
	"strconv"
	"strings"

	"github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/contract/schemaset"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/jsjson"
)

// The problems of a definition that cannot be read; they never echo the file's values.
const (
	ProblemUnclosed = "머리말이 `---` 줄로 닫히지 않았습니다."
	ProblemYAML     = "머리말이 올바른 YAML이 아닙니다."
	ProblemMapping  = "머리말은 키-값 맵이어야 합니다."
)

// ProblemBody is why a body is too long.
var ProblemBody = "본문은 " + strconv.Itoa(BodyMax) + "자를 넘을 수 없습니다."

// Parsed is a valid definition: its settings, its Markdown body (trimmed), and what reading it ignored and
// moved (see Readable).
type Parsed struct {
	Definition runtime.FactoryDefinition
	Body       string
	Ignored    []string
	Adjusted   []cstore.FactoryAdjustment
}

// TemplateCheck is why a body is no strict work prompt template its work can render, or "" when it is one:
// the profile domain's TemplateProblem.
type TemplateCheck func(body string) string

// Parse splits a factory definition (MILO.md, or .milo/factory/MILO.md for the factory goal) into YAML front
// matter and a Markdown body and validates the settings, as the TypeScript server judges it. A file without
// front matter is all body. text is the file's JavaScript string (WTF-8). A refused definition answers its
// problems instead: at most ProblemsMax, each naming the offending key (`path: message`, `(root)` for the
// whole map), in the order the schema finds them; a body that is no strict template is refused with the
// problem template gives, once the settings are valid.
func Parse(text string, goal cstore.FactoryGoal, template TemplateCheck) (*Parsed, []string) {
	normalized := strings.ReplaceAll(strings.TrimPrefix(text, "\uFEFF"), "\r\n", "\n")
	front, body := "", normalized
	if strings.HasPrefix(normalized, "---\n") {
		end := strings.Index(normalized[4:], "\n---")
		if end == -1 {
			return nil, []string{ProblemUnclosed}
		}
		end += 4
		if end+4 < len(normalized) && normalized[end+4] != '\n' {
			return nil, []string{ProblemUnclosed}
		}
		front = normalized[4:end]
		body = strings.TrimPrefix(normalized[end+4:], "\n")
	}
	if jsjson.Length(body) > BodyMax {
		return nil, []string{ProblemBody}
	}
	var value any = jsjson.NewObject()
	if jsjson.Trim(front) != "" {
		parsed, err := readYAML(front)
		if err != nil {
			return nil, []string{ProblemYAML}
		}
		if parsed != nil {
			value = parsed
		}
	}
	if !isMapping(value) {
		return nil, []string{ProblemMapping}
	}
	readable := ReadableDefinition(value, goal)
	result := &payload{value: readable.Value}
	definitionSchema.run(result)
	if len(result.issues) > 0 {
		issues := result.issues
		if len(issues) > ProblemsMax {
			issues = issues[:ProblemsMax]
		}
		problems := make([]string, len(issues))
		for i, item := range issues {
			path := strings.Join(item.path, ".")
			if path == "" {
				path = "(root)"
			}
			if item.code == "unrecognized_keys" {
				problems[i] = path + ": 알 수 없는 키 " + strings.Join(item.keys, ", ")
			} else {
				problems[i] = path + ": " + item.message
			}
		}
		return nil, problems
	}
	trimmed := jsjson.Trim(body)
	if template != nil {
		if problem := template(trimmed); problem != "" {
			return nil, []string{problem}
		}
	}
	definition := decodeDefinition(result.value.(*jsjson.Object))
	return &Parsed{Definition: definition, Body: trimmed, Ignored: readable.Ignored, Adjusted: readable.Adjusted}, nil
}

// decodeDefinition reads the validated value into the contract type.
func decodeDefinition(o *jsjson.Object) runtime.FactoryDefinition {
	var d runtime.FactoryDefinition
	d.Name = nullableOf(o, "name", text)
	d.Checks = nullableOf(o, "checks", func(v any) []runtime.Check {
		items := v.([]any)
		checks := make([]runtime.Check, len(items))
		for i, item := range items {
			c := item.(*jsjson.Object)
			name, _ := c.String("name")
			command, _ := c.Get("command")
			checks[i] = runtime.Check{Name: name, Command: texts(command)}
			if kind, ok := c.String("kind"); ok {
				declared := runtime.CheckKind(kind)
				checks[i].Kind = &declared
			}
			if limit, ok := c.Number("timeoutMs"); ok {
				ms := int64(limit)
				checks[i].TimeoutMS = &ms
			}
		}
		return checks
	})
	d.RequiredCi = nullableOf(o, "requiredCi", texts)
	d.Limits = nullableOf(o, "limits", func(v any) runtime.FactoryDefinitionLimits {
		s := v.(*jsjson.Object)
		return runtime.FactoryDefinitionLimits{Rounds: nullableOf(s, "rounds", whole), ActiveMinutes: nullableOf(s, "activeMinutes", whole),
			Tokens: nullableOf(s, "tokens", whole)}
	})
	d.Tracker = nullableOf(o, "tracker", func(v any) runtime.FactoryDefinitionTracker {
		s := v.(*jsjson.Object)
		return runtime.FactoryDefinitionTracker{
			WriteBack: nullableOf(s, "writeBack", boolean),
			States: nullableOf(s, "states", func(v any) runtime.FactoryDefinitionTrackerStates {
				t := v.(*jsjson.Object)
				return runtime.FactoryDefinitionTrackerStates{
					TicketReviewed: nullableOf(t, "ticketReviewed", text),
					Started:        nullableOf(t, "started", text),
					Review:         nullableOf(t, "review", text),
					Done:           nullableOf(t, "done", text),
				}
			}),
			ActiveStates:   nullableOf(s, "active_states", texts),
			TerminalStates: nullableOf(s, "terminal_states", texts),
			RequiredLabels: nullableOf(s, "required_labels", texts),
		}
	})
	d.Landing = nullableOf(o, "landing", func(v any) runtime.FactoryDefinitionLanding {
		s := v.(*jsjson.Object)
		return runtime.FactoryDefinitionLanding{Enabled: nullableOf(s, "enabled", boolean), CiRetries: nullableOf(s, "ciRetries", whole)}
	})
	d.Preview = nullableOf(o, "preview", func(v any) runtime.FactoryDefinitionPreview {
		s := v.(*jsjson.Object)
		return runtime.FactoryDefinitionPreview{
			Command:      nullableOf(s, "command", texts),
			Port:         nullableOf(s, "port", whole),
			Routes:       nullableOf(s, "routes", texts),
			ReadySeconds: nullableOf(s, "readySeconds", whole),
		}
	})
	d.UITest = nullableOf(o, "uiTest", decoded[runtime.FactoryDefinitionUITest])
	d.Polling = nullableOf(o, "polling", func(v any) runtime.FactoryDefinitionPolling {
		return runtime.FactoryDefinitionPolling{IntervalMS: nullableOf(v.(*jsjson.Object), "interval_ms", whole)}
	})
	d.Agent = nullableOf(o, "agent", func(v any) runtime.FactoryDefinitionAgent {
		s := v.(*jsjson.Object)
		return runtime.FactoryDefinitionAgent{
			MaxConcurrentAgents: nullableOf(s, "max_concurrent_agents", whole),
			MaxConcurrentAgentsByState: nullableOf(s, byState, func(v any) schemaset.Record[int64] {
				r := v.(*jsjson.Object)
				record := schemaset.Record[int64]{}
				for _, key := range r.Keys() {
					item, _ := r.Get(key)
					record = append(record, schemaset.Entry[int64]{Key: key, Value: whole(item)})
				}
				return record
			}),
			MaxTurns:          nullableOf(s, "max_turns", whole),
			MaxRetryBackoffMS: nullableOf(s, "max_retry_backoff_ms", whole),
		}
	})
	d.Codex = nullableOf(o, "codex", func(v any) runtime.FactoryDefinitionCodex {
		s := v.(*jsjson.Object)
		return runtime.FactoryDefinitionCodex{
			StallTimeoutMS: nullableOf(s, "stall_timeout_ms", whole),
			TurnTimeoutMS:  nullableOf(s, "turn_timeout_ms", whole),
			ReadTimeoutMS:  nullableOf(s, "read_timeout_ms", whole),
		}
	})
	d.Hooks = nullableOf(o, "hooks", func(v any) runtime.FactoryDefinitionHooks {
		s := v.(*jsjson.Object)
		return runtime.FactoryDefinitionHooks{
			AfterCreate:  nullableOf(s, "after_create", text),
			BeforeRun:    nullableOf(s, "before_run", text),
			AfterRun:     nullableOf(s, "after_run", text),
			BeforeRemove: nullableOf(s, "before_remove", text),
			TimeoutMS:    nullableOf(s, "timeout_ms", whole),
		}
	})
	d.Tools = nullableOf(o, "tools", func(v any) runtime.Record[string] {
		r := v.(*jsjson.Object)
		record := runtime.Record[string]{}
		for _, key := range r.Keys() {
			item, _ := r.Get(key)
			record = append(record, schemaset.Entry[string]{Key: key, Value: item.(string)})
		}
		return record
	})
	d.Schedule = nullableOf(o, "schedule", func(v any) runtime.PatternSchedule {
		s := v.(*jsjson.Object)
		unit, _ := s.String("unit")
		clock, _ := s.String("time")
		zone, _ := s.String("timezone")
		schedule := runtime.PatternSchedule{Unit: runtime.PatternScheduleUnit(unit), Time: clock, Timezone: zone}
		if day, ok := s.Get("weekday"); ok {
			n := whole(day)
			schedule.Weekday = &n
		}
		if day, ok := s.Get("monthDay"); ok {
			n := whole(day)
			schedule.MonthDay = &n
		}
		return schedule
	})
	d.Metrics = nullableOf(o, "metrics", func(v any) runtime.FactoryDefinitionMetrics {
		s := v.(*jsjson.Object)
		return runtime.FactoryDefinitionMetrics{
			Goal: nullableOf(s, "goal", func(v any) runtime.FactoryDefinitionMetricsGoal {
				return runtime.FactoryDefinitionMetricsGoal(v.(string))
			}),
			Tension: nullableOf(s, "tension", func(v any) runtime.FactoryDefinitionMetricsTension {
				return runtime.FactoryDefinitionMetricsTension(v.(string))
			}),
			WindowDays: nullableOf(s, "window_days", whole),
		}
	})
	return d
}

func nullableOf[T any](o *jsjson.Object, key string, read func(any) T) schemaset.Nullable[T] {
	v, ok := o.Get(key)
	switch {
	case !ok || isUndefined(v):
		return schemaset.Nullable[T]{}
	case v == nil:
		return schemaset.Null[T]()
	}
	return schemaset.Of(read(v))
}

// decoded is a validated value read into its contract type, whose fields are the schema's keys.
func decoded[T any](v any) T {
	var value T
	if err := json.Unmarshal(jsjson.MustStringify(v), &value); err != nil {
		panic(err)
	}
	return value
}

func text(v any) string  { return v.(string) }
func boolean(v any) bool { return v.(bool) }
func whole(v any) int64  { return int64(v.(float64)) }
func texts(v any) []string {
	items := v.([]any)
	out := make([]string, len(items))
	for i, item := range items {
		out[i] = item.(string)
	}
	return out
}
