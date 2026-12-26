package main

import (
	"encoding/json"
	"io"
	"log"
	"net"
	"net/http"
	"regexp"
	"strconv"
	"strings"
	"sync"
	"time"
)

// maxRequestBytes bounds a request body the fixture provider reads.
const maxRequestBytes = 8 * 1024 * 1024

// commandTool is the name of a command tool the pinned CLI advertises.
var commandTool = regexp.MustCompile(`exec_command|shell_command|shell$`)

// provider is the local Responses provider behind the model gateway. It answers each model process by the job
// its instructions name: the first request of a command job calls the real command tool, every other answers
// the job's final text.
type provider struct {
	node       string
	key        string
	digest     string
	listener   net.Listener
	server     *http.Server
	mu         sync.Mutex
	calls      map[string]int
	toolCalls  int
	authorized int
}

// startProvider listens on an ephemeral loopback port. node is the Node.js the isolation mounts, which runs
// the commands the provider calls.
func startProvider(node, key, beforeDigest string) (*provider, error) {
	listener, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		return nil, err
	}
	p := &provider{node: node, key: key, digest: beforeDigest, listener: listener, calls: map[string]int{}}
	p.server = &http.Server{Handler: http.HandlerFunc(p.serve), ErrorLog: log.New(io.Discard, "", 0)}
	go func() { _ = p.server.Serve(listener) }()
	return p, nil
}

func (p *provider) port() int { return p.listener.Addr().(*net.TCPAddr).Port }

// close stops the provider and every connection it holds.
func (p *provider) close() { _ = p.server.Close() }

// count is how many requests of job the provider answered, and whether any was.
func (p *provider) count(job string) (int, bool) {
	p.mu.Lock()
	defer p.mu.Unlock()
	n, ok := p.calls[job]
	return n, ok
}

func (p *provider) totals() (toolCalls, authorized int) {
	p.mu.Lock()
	defer p.mu.Unlock()
	return p.toolCalls, p.authorized
}

// serve answers one request; a request that breaks an expectation gets its connection dropped without an
// answer, so the model process fails.
func (p *provider) serve(w http.ResponseWriter, r *http.Request) {
	body, err := io.ReadAll(io.LimitReader(r.Body, maxRequestBytes+1))
	if err != nil || len(body) > maxRequestBytes {
		panic(http.ErrAbortHandler)
	}
	answer, ok := p.answer(r, body)
	if !ok {
		panic(http.ErrAbortHandler)
	}
	w.Header().Set("content-type", "text/event-stream")
	w.Header().Set("cache-control", "no-store")
	w.WriteHeader(http.StatusOK)
	_, _ = w.Write(answer)
}

// answer is the event stream for one request, or false when the request breaks an expectation.
func (p *provider) answer(r *http.Request, body []byte) (stream []byte, ok bool) {
	defer func() {
		if recover() != nil {
			stream, ok = nil, false
		}
	}()
	ensure(r.RequestURI == "/v1/responses", "unexpected path")
	ensure(r.Header.Get("authorization") == "Bearer "+p.key, "unexpected authorization")
	p.mu.Lock()
	defer p.mu.Unlock()
	p.authorized++
	var request map[string]any
	must(json.Unmarshal(body, &request))
	input, present := request["input"]
	ensure(present, "request without input")
	prompt := string(encode(input))
	job := classify(prompt)
	reasoning, _ := request["reasoning"].(map[string]any)
	ensure(reasoning["effort"] == jobEffort(job), "Each stage must ask for its own reasoning effort.")
	workflowCheck := job == "workflow" && strings.Contains(prompt, "Inspect the delivered change and fixed request for this step.")
	if job == "probes" || job == "uiprobes" || job == "judge" {
		for _, hidden := range []string{"native-business", "command.mjs", "check.mjs", "docs/adr", p.digest} {
			ensure(!strings.Contains(prompt, hidden), "The evaluator must never receive repository input.")
		}
		// The evaluator learns the test accounts by name alone; their values reach only the trusted runner.
		for _, hidden := range []string{uiUsername, uiPassword} {
			ensure(!strings.Contains(prompt, hidden), "The evaluator must never receive an account value.")
		}
	}
	finalText := string(encode(final(job, workflowCheck, p.node)))
	count := p.calls[job] + 1
	p.calls[job] = count
	if job == "review" && count > 1 {
		ensure(strings.Contains(prompt, "native-review-readonly-ok"), "review lacks its command output")
	}
	if (job == "probes" || job == "uiprobes") && count > 1 {
		ensure(strings.Contains(prompt, "native-evaluator-isolated"), "probe writer lacks its command output")
	}
	// Codex knows the model by its catalog entry: it offers the patch tool, and no other agent or tool search.
	advertised := string(encode(request["tools"]))
	ensure(!catalogued(request["model"]) || strings.Contains(advertised, `"apply_patch"`), "Codex must offer the model its patch tool.")
	for _, absent := range []string{`"collaboration"`, `"tool_search"`} {
		ensure(!strings.Contains(advertised, absent), "Codex must offer only the runtime's tools.")
	}
	tool := findCommandTool(request["tools"])
	var item object
	if count == 1 && job != "plan" && job != "judge" {
		ensure(tool != nil, "Pinned CLI must advertise a real command tool.")
		p.toolCalls++
		var command string
		switch job {
		case "probes":
			command = shellQuote(p.node) + " -e " + shellQuote(probeWriter)
		case "uiprobes":
			command = shellQuote(p.node) + " -e " + shellQuote(uiProbeWriter)
		case "cancel":
			command = shellQuote(p.node) + " cancel.mjs"
		case "review":
			command = shellQuote(p.node) + " review.mjs"
		default:
			command = shellQuote(p.node) + " command.mjs"
		}
		var args object
		if properties, _ := tool.parameters["properties"].(map[string]any); hasKey(properties, "command") {
			args = obj("command", command, "workdir", "/workspace")
		} else {
			// Codex answers an exec_command once its yield time passes, the command still running. The gate's
			// commands must end within the call (a slow host takes seconds to start Node.js in the isolation), or
			// the turn ends before the change is written and the round's checks see the tree half done.
			args = obj("cmd", command, "workdir", "/workspace", "yield_time_ms", 30_000, "max_output_tokens", 200)
		}
		item = obj(
			"id", "fc_native_"+job,
			"type", "function_call",
			"call_id", "call_native_"+job,
			"name", tool.name,
			"arguments", string(encode(args)),
			"status", "completed",
		)
	} else {
		item = obj(
			"id", "msg_native_"+job,
			"type", "message",
			"role", "assistant",
			"status", "completed",
			"content", []any{obj("type", "output_text", "text", finalText, "annotations", []any{})},
		)
	}
	return events(job, count, item, finalText), true
}

// catalogued reports whether the request names an inference profile, as the gate's model does.
func catalogued(model any) bool {
	name, _ := model.(string)
	return strings.Contains(name, ".openai.")
}

// uiLaneSentence opens the probe writer's instruction to also write UI tests, which only an evaluation with the
// UI test lane carries.
const uiLaneSentence = "Also write UI tests: the trusted runner later drives them in a browser"

// classify names the model process by its instructions. The plan phase, the probe writer and the judge are
// separate model processes; the evaluator's never carry the request or a repository file. A probe writer told
// about the UI test lane is a job of its own, so the lane's round counts its model calls apart.
func classify(prompt string) string {
	switch {
	case strings.Contains(prompt, "Plan phase of a change run"):
		return "plan"
	case strings.Contains(prompt, "Write the evaluation probes of the adopted plan") && strings.Contains(prompt, uiLaneSentence):
		return "uiprobes"
	case strings.Contains(prompt, "Write the evaluation probes of the adopted plan"):
		return "probes"
	case strings.Contains(prompt, "Choose what follows this evaluation"):
		return "judge"
	case strings.Contains(prompt, "native-business"):
		return "business"
	case strings.Contains(prompt, "native-cancel"):
		return "cancel"
	case strings.Contains(prompt, "native-workflow"):
		return "workflow"
	case strings.Contains(prompt, "native-review"):
		return "review"
	}
	return "complete"
}

// jobEffort is the reasoning effort each request of job names: medium for the probe writer and the review of
// finished work, high for every other job of the gate, which plans, builds, judges or reads for a build.
func jobEffort(job string) string {
	switch job {
	case "probes", "uiprobes", "review":
		return "medium"
	}
	return "high"
}

// finalCandidate is the change candidate a command job ends with.
var finalCandidate = obj(
	"kind", "change",
	"changes", []any{},
	"checks", []any{},
	"summary", "Native fixture complete.",
	"scopeChanged", false,
)

// final is the final answer of job.
func final(job string, workflowCheck bool, node string) any {
	switch job {
	case "plan":
		return obj(
			"scenarios", []any{obj(
				"scenarioId", "answer-after",
				"interface", "answer.txt at the repository root holds the stored answer as plain text.",
				"testMethod", "Read answer.txt with node:fs from the repository root and compare it to after.",
			)},
			"notes", "No dependency is needed to read the answer.",
			"scenarioProblems", []any{},
		)
	case "probes":
		return obj("probes", []any{obj(
			"scenarioId", "answer-after",
			"paths", []any{".milo-evaluation/answer.mjs"},
			"command", []any{node, ".milo-evaluation/answer.mjs"},
		)})
	case "uiprobes":
		return obj("probes", []any{obj(
			"scenarioId", "answer-after",
			"paths", []any{uiProbeFile},
			"command", []any{node, uiProbeFile},
		)})
	case "judge":
		return obj("next", "rebuild", "feedback", "The stored answer is still before; the build must store after.")
	case "workflow":
		var candidate any = finalCandidate
		if workflowCheck {
			candidate = nil
		}
		return obj("candidate", candidate, "artifacts", []any{})
	case "review":
		return obj("kind", "review", "assessment", obj(
			"summary", "Read-only native review observed the fixed evidence.",
			"findings", []any{obj(
				"id", "native-finding",
				"verdict", "unknown",
				"summary", "The source scope requires owner confirmation.",
				"contextIds", []any{},
				"ruleIds", []any{},
				"handoffIds", []any{},
				"scenarioIds", []any{},
				"evidenceIds", []any{"native-observation"},
			)},
			"impacts", obj(
				"ontology", obj("status", "unknown", "reason", "Ontology is disabled."),
				"workflow", obj("status", "unknown", "reason", "No complete business scope was supplied."),
			),
			"proposals", []any{},
			"uncertainties", []any{"Business scope is unavailable in this native fixture."},
		))
	}
	return finalCandidate
}

// probeWriter is the probe writer's command: its workspace holds only the plan, and it writes one probe beside
// it. The pinned Codex mounts empty read-only placeholders over the directories it protects (`.agents`, `.aws`,
// `.codex`) inside the workspace its commands see; they hold nothing of the repository.
var probeWriter = strings.Join([]string{
	"const fs=require('node:fs')",
	"const guarded=['.agents','.aws','.codex'],entries=fs.readdirSync('/workspace').sort()",
	"if(entries.filter((entry)=>!guarded.includes(entry)).join(',')!=='.git,PLAN.json')process.exit(3)",
	"if(entries.some((entry)=>guarded.includes(entry)&&fs.readdirSync('/workspace/'+entry).length))process.exit(4)",
	"fs.mkdirSync('.milo-evaluation',{recursive:true})",
	"fs.writeFileSync('.milo-evaluation/answer.mjs'," + quoted("import fs from 'node:fs'\nprocess.exit(fs.readFileSync('answer.txt','utf8')==='after'?0:1)\n") + ")",
	"process.stdout.write('native-evaluator-isolated')",
}, ";")

// uiTest is the UI test the lane's probe writer writes: signed in as the account by the declared login, the
// dashboard greets the user and shows the "New order" button, which only the candidate has.
var uiTest = obj(
	"scenarioId", "answer-after",
	"account", uiAccount,
	"steps", []any{
		obj("action", "expect", "assert", obj("kind", "path", "route", "/dashboard")),
		obj("action", "expect", "assert", obj("kind", "text", "text", "Welcome")),
		obj("action", "expect", "assert", obj("kind", "visible", "target", obj("by", "role", "role", "button", "name", "New order"))),
		obj("action", "screenshot", "label", "dashboard"),
	},
)

// uiProbeWriter is the lane's probe writer's command: from the plan alone, as probeWriter, it writes a probe
// that the candidate's app offers "New order", and the UI test beside it.
var uiProbeWriter = strings.Join([]string{
	"const fs=require('node:fs')",
	"const guarded=['.agents','.aws','.codex'],entries=fs.readdirSync('/workspace').sort()",
	"if(entries.filter((entry)=>!guarded.includes(entry)).join(',')!=='.git,PLAN.json')process.exit(3)",
	"if(entries.some((entry)=>guarded.includes(entry)&&fs.readdirSync('/workspace/'+entry).length))process.exit(4)",
	"fs.mkdirSync('.milo-evaluation/ui',{recursive:true})",
	"fs.writeFileSync(" + quoted(uiProbeFile) + "," + quoted("import fs from 'node:fs'\nprocess.exit(fs.readFileSync('app/server.mjs','utf8').includes('New order')?0:1)\n") + ")",
	"fs.writeFileSync(" + quoted(uiTestFile) + "," + quoted(string(encode(uiTest))) + ")",
	"process.stdout.write('native-evaluator-isolated')",
}, ";")

// tool is an advertised tool, with a namespace's tools flattened under `namespace.name`.
type tool struct {
	name       string
	parameters map[string]any
}

// findCommandTool is the first advertised command tool, or nil.
func findCommandTool(advertised any) *tool {
	list := []any{}
	if advertised != nil {
		var ok bool
		list, ok = advertised.([]any)
		ensure(ok, "tools are not a list")
	}
	flattened := []tool{}
	for _, entry := range list {
		t, ok := entry.(map[string]any)
		ensure(ok, "a tool is not an object")
		if t["type"] == "namespace" {
			children := []any{}
			if t["tools"] != nil {
				children, ok = t["tools"].([]any)
				ensure(ok, "namespace tools are not a list")
			}
			for _, child := range children {
				c, ok := child.(map[string]any)
				ensure(ok, "a namespace tool is not an object")
				parameters, _ := c["parameters"].(map[string]any)
				flattened = append(flattened, tool{name: name(t["name"]) + "." + name(c["name"]), parameters: parameters})
			}
			continue
		}
		parameters, _ := t["parameters"].(map[string]any)
		n, _ := t["name"].(string)
		flattened = append(flattened, tool{name: n, parameters: parameters})
	}
	for i := range flattened {
		if commandTool.MatchString(flattened[i].name) {
			return &flattened[i]
		}
	}
	return nil
}

// name is a tool name as JavaScript concatenates it.
func name(value any) string {
	if text, ok := value.(string); ok {
		return text
	}
	return "undefined"
}

func hasKey(m map[string]any, key string) bool {
	_, ok := m[key]
	return ok
}

// events is the Responses event stream that delivers item as the job's count-th response.
func events(job string, count int, item object, finalText string) []byte {
	usage := obj(
		"input_tokens", 1,
		"output_tokens", 1,
		"total_tokens", 2,
		"input_tokens_details", obj("cached_tokens", 0),
		"output_tokens_details", obj("reasoning_tokens", 0),
	)
	completed := obj(
		"id", "resp_native_"+job+strconv.Itoa(count),
		"object", "response",
		"created_at", time.Now().Unix(),
		"status", "completed",
		"model", "milo-native-fixture",
		"output", []any{item},
		"usage", usage,
	)
	var out []byte
	sequence := 0
	event := func(kind string, data object) {
		message := append(obj("type", kind, "sequence_number", sequence), data...)
		sequence++
		out = append(out, "event: "+kind+"\ndata: "...)
		out = append(out, encode(message)...)
		out = append(out, "\n\n"...)
	}
	event("response.created", obj("response", completed.with("status", "in_progress", "output", []any{})))
	id := item.get("id")
	if item.get("type") == "function_call" {
		arguments := item.get("arguments")
		event("response.output_item.added", obj("output_index", 0, "item", item.with("status", "in_progress", "arguments", "")))
		event("response.function_call_arguments.delta", obj("item_id", id, "output_index", 0, "delta", arguments))
		event("response.function_call_arguments.done", obj("item_id", id, "output_index", 0, "arguments", arguments))
	} else {
		event("response.output_item.added", obj("output_index", 0, "item", item.with("status", "in_progress", "content", []any{})))
		event("response.content_part.added", obj("item_id", id, "output_index", 0, "content_index", 0,
			"part", obj("type", "output_text", "text", "", "annotations", []any{})))
		event("response.output_text.delta", obj("item_id", id, "output_index", 0, "content_index", 0, "delta", finalText))
		event("response.output_text.done", obj("item_id", id, "output_index", 0, "content_index", 0, "text", finalText))
		event("response.content_part.done", obj("item_id", id, "output_index", 0, "content_index", 0,
			"part", obj("type", "output_text", "text", finalText, "annotations", []any{})))
	}
	event("response.output_item.done", obj("output_index", 0, "item", item))
	event("response.completed", obj("response", completed))
	return out
}
