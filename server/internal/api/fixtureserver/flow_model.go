package main

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"regexp"
	"strings"
	"sync"
	"time"

	runtimeplatform "github.com/haandol/milo/server/internal/api/platform/runtime"
	rt "github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/jsjson"
)

const (
	guidePath     = "docs/guide.md"
	guideTestPath = "tests/guide.test.mjs"
	probePath     = ".milo-evaluation/guide.mjs"
)

// What a ticket of the flow says, a line each: the guide text it asks for, once a person wrote it, why, and where
// the text goes when it names a file.
var (
	expectedLine = regexp.MustCompile(`(?m)^Expected: (.+)$`)
	whyLine      = regexp.MustCompile(`(?m)^Why: (.+)$`)
	whereLine    = regexp.MustCompile(`(?m)^Where: (.+)$`)
)

// said is the first captured text of line in body, "" when body has no such line.
func said(line *regexp.Regexp, body string) string {
	if match := line.FindStringSubmatch(body); match != nil {
		return strings.TrimSpace(match[1])
	}
	return ""
}

// scripted is what the model answers for one kind of model process: the command it runs first, if any, then its
// final text.
type scripted struct {
	command string
	final   any
}

// script is the model provider's substitute behind the runtime's gateway: it answers each model process by the
// job its instructions name, with what the runner expected of the work it started last. The runtime, its isolation,
// the pinned Codex, every command and every check around it are the real ones.
type script struct {
	mu      sync.Mutex
	answers map[string]scripted
	// calls counts the answered requests by job.
	calls map[string]int
}

func newScript() *script { return &script{answers: map[string]scripted{}, calls: map[string]int{}} }

func (s *script) expect(answers map[string]scripted) {
	s.mu.Lock()
	defer s.mu.Unlock()
	for job, answer := range answers {
		s.answers[job] = answer
	}
}

// jobs name each model process by a sentence only its instructions hold, the most specific first.
var jobs = []struct{ job, sentence string }{
	{"plan", "Plan phase of a change run"},
	{"probes", "Write the evaluation probes of the adopted plan"},
	{"judge", "Choose what follows this evaluation"},
	{"assess", "Review the actual pull request diff read-only"},
	{"step", "Perform only the supplied workflow step"},
}

func jobOf(input string) string {
	for _, entry := range jobs {
		if strings.Contains(input, entry.sentence) {
			return entry.job
		}
	}
	return "work"
}

// Probe is the configured model's identity, which the substitute always confirms.
func (s *script) Probe(context.Context) error { return nil }

// Respond answers one Responses request: the job's command while it has not run, then its final text.
func (s *script) Respond(_ context.Context, body []byte) (*http.Response, error) {
	var request struct {
		Input json.RawMessage `json:"input"`
		Tools []struct {
			Name       string `json:"name"`
			Parameters struct {
				Properties map[string]any `json:"properties"`
			} `json:"parameters"`
		} `json:"tools"`
	}
	if err := json.Unmarshal(body, &request); err != nil {
		return nil, err
	}
	input := string(request.Input)
	job := jobOf(input)
	s.mu.Lock()
	answer, known := s.answers[job]
	s.calls[job]++
	count := s.calls[job]
	s.mu.Unlock()
	if !known {
		return nil, errors.New("the flow's model was asked for a job it has no answer for: " + job)
	}
	id := fmt.Sprintf("%s-%d", job, count)
	item := jsjson.Obj("id", "msg_"+id, "type", "message", "role", "assistant", "status", "completed",
		"content", []any{jsjson.Obj("type", "output_text", "text", string(jsjson.MustStringify(answer.final)), "annotations", []any{})})
	if answer.command != "" && !strings.Contains(input, `"function_call_output"`) {
		for _, tool := range request.Tools {
			if tool.Name != "exec_command" && tool.Name != "shell_command" && tool.Name != "shell" {
				continue
			}
			arguments := jsjson.Obj("cmd", answer.command, "workdir", "/workspace", "yield_time_ms", 30_000)
			if _, classic := tool.Parameters.Properties["command"]; classic {
				arguments = jsjson.Obj("command", answer.command, "workdir", "/workspace")
			}
			item = jsjson.Obj("id", "fc_"+id, "type", "function_call", "call_id", "call_"+id, "name", tool.Name,
				"arguments", string(jsjson.MustStringify(arguments)), "status", "completed")
			break
		}
	}
	response := jsjson.Obj("id", "resp_"+id, "object", "response", "created_at", time.Now().Unix(), "status", "completed",
		"model", "flow-substitute", "output", []any{item}, "usage", jsjson.Obj("input_tokens", 100, "output_tokens", 10, "total_tokens", 110,
			"input_tokens_details", jsjson.Obj("cached_tokens", 0), "output_tokens_details", jsjson.Obj("reasoning_tokens", 0)))
	var stream bytes.Buffer
	for index, event := range []*jsjson.Object{
		jsjson.Obj("type", "response.created", "response", spread(response, "status", "in_progress", "output", []any{})),
		jsjson.Obj("type", "response.output_item.added", "output_index", 0, "item", item),
		jsjson.Obj("type", "response.output_item.done", "output_index", 0, "item", item),
		jsjson.Obj("type", "response.completed", "response", response),
	} {
		fmt.Fprintf(&stream, "event: %s\ndata: %s\n\n", str(event, "type"), jsjson.MustStringify(event.Set("sequence_number", index)))
	}
	return &http.Response{StatusCode: http.StatusOK, Header: http.Header{"Content-Type": {"text/event-stream"}},
		Body: io.NopCloser(&stream)}, nil
}

// flowRunner is the real Code Runtime client, which tells the model's substitute what to answer for each work it
// starts. The answers are the fixture's candidates for the work's own input.
type flowRunner struct {
	*runtimeplatform.AgentCoreRunner
	candidates *candidates
	reviewer   *runner
	script     *script
}

var _ runtimeplatform.Runner = (*flowRunner)(nil)

// starts reports whether a call starts new work instead of following an execution an earlier step started.
func starts(lifecycle *runtimeplatform.Lifecycle) bool {
	return lifecycle == nil || lifecycle.Attach == ""
}

func (r *flowRunner) Perform(ctx context.Context, input any, lifecycle *runtimeplatform.Lifecycle) (*runtimeplatform.WorkResult, error) {
	if work, ok := input.(*jsjson.Object); ok && starts(lifecycle) {
		r.script.expect(r.answers(work))
	}
	return r.AgentCoreRunner.Perform(ctx, input, lifecycle)
}

func (r *flowRunner) Assess(ctx context.Context, input *jsjson.Object, lifecycle *runtimeplatform.Lifecycle) (*rt.RuntimeReviewResult, error) {
	if starts(lifecycle) {
		assessed, err := r.reviewer.Assess(ctx, input, nil)
		if err != nil {
			return nil, err
		}
		encoded, err := json.Marshal(assessed.Review)
		if err != nil {
			return nil, err
		}
		r.script.expect(map[string]scripted{"assess": {final: object(encoded)}})
	}
	return r.AgentCoreRunner.Assess(ctx, input, lifecycle)
}

// answers are what the model answers for one work, from its own input.
func (r *flowRunner) answers(work *jsjson.Object) map[string]scripted {
	kind, phase, body := str(work, "run", "kind"), str(work, "phase"), str(work, "request", "body")
	expected := said(expectedLine, body)
	scenarios := list(work, "analysis", "workScope", "scenarios")
	step := func(answer scripted) map[string]scripted {
		return map[string]scripted{"work": answer,
			"step": {command: answer.command, final: jsjson.Obj("candidate", answer.final, "artifacts", []any{})}}
	}
	switch {
	case kind == "change" && phase == "plan" && said(whereLine, body) != "" && said(whereLine, body) != guidePath:
		return map[string]scripted{"plan": {final: jsjson.Obj("scenarios", []any{}, "notes", "",
			"scenarioProblems", mapped(scenarios, func(scenario any) any {
				return jsjson.Obj("scenarioId", str(scenario, "id"), "reason", "The repository has no "+said(whereLine, body)+".")
			}))}}
	case kind == "change" && phase == "plan":
		return map[string]scripted{"plan": {final: jsjson.Obj(
			"scenarios", mapped(scenarios, func(scenario any) any {
				return jsjson.Obj("scenarioId", str(scenario, "id"),
					"interface", guidePath+" at the repository root holds the guide as one line of plain text.",
					"testMethod", "Read "+guidePath+" from the repository root and compare it to the expected outcome.")
			}),
			"notes", "No dependency is needed to read the guide.", "scenarioProblems", []any{})}}
	case kind == "change" && phase == "evaluate":
		// The probe writer sees the plan alone, whose scenario holds the approved outcome.
		probe := "import { readFileSync } from 'node:fs'\n" +
			"const guide = readFileSync('" + guidePath + "', 'utf8').trim()\n" +
			"process.exit(guide === " + string(jsjson.MustStringify(expected)) + " ? 0 : 1)\n"
		return map[string]scripted{
			"probes": {
				command: "mkdir -p .milo-evaluation && printf '%s' " + quoted(probe) + " > " + probePath,
				final: jsjson.Obj("probes", mapped(scenarios, func(scenario any) any {
					return jsjson.Obj("scenarioId", str(scenario, "id"), "paths", []any{probePath}, "command", []any{"node", probePath})
				})),
			},
			"judge": {final: jsjson.Obj("next", "rebuild", "feedback", "The guide does not hold the expected text.")},
		}
	case kind == "change":
		command := "printf '%s\\n' " + quoted(expected) + " > " + guidePath
		return step(scripted{command: command, final: jsjson.Obj("kind", "change", "changes", []any{}, "checks", []any{},
			"summary", "Rewrote the guide as requested.", "scopeChanged", false)})
	}
	analysisKind := "bug"
	if strings.Contains(body, "This is new functionality.") {
		analysisKind = "feature"
	}
	var review any
	if kind == "analysis" && obj(work, "ticketReview") != nil && at(work, "ticketReview", "fixed") == nil {
		why := said(whyLine, body)
		review = jsjson.Obj("intent", jsjson.Obj("present", why != "", "text", why),
			"goal", jsjson.Obj("present", true, "text", "The guide reads: "+expected),
			"kpi", jsjson.Obj("source", "none", "text", ""), "tension", jsjson.Obj("source", "none", "text", ""))
	}
	candidate := r.candidates.candidate(work, analysisKind, review)
	if analysis := obj(candidate, "analysis"); analysis != nil {
		for _, item := range append(list(analysis, "workScope", "scenarios"), list(analysis, "discrepancies")...) {
			key := "expectedOutcome"
			if at(item, "scenarioId") != nil {
				key = "expected"
			}
			item.(*jsjson.Object).Set(key, expected)
		}
	}
	return step(scripted{final: candidate})
}

// quoted is text as one word of a shell command.
func quoted(text string) string { return "'" + strings.ReplaceAll(text, "'", `'\''`) + "'" }
