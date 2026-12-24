package task

import (
	"bufio"
	"encoding/json"
	"os"
	"regexp"
	"strings"
	"testing"
	"time"

	contract "github.com/haandol/milo/server/internal/contract/runtime"
)

// fakeWorkerArgument marks a re-execution of the test binary as a stand-in runtime worker; the scenario and a log
// of every message it receives follow it.
const fakeWorkerArgument = "milo-fake-runtime-worker"

func TestMain(m *testing.M) {
	if len(os.Args) == 4 && os.Args[1] == fakeWorkerArgument {
		os.Exit(runFakeWorker(os.Args[2], os.Args[3]))
	}
	os.Exit(m.Run())
}

const readyJSON = `{"runtime":true,"codex":"` + contract.CodexVersion + `","adrWriter":"` + contract.ToolVersion + `","ontologyWriter":"` + contract.ToolVersion + `","modelConfigured":false}`

const workResultJSON = `{"candidate":{"kind":"change","changes":[],"checks":[],"summary":"Verified candidate.","scopeChanged":false},"model":"fixture-model","toolVersion":"` + contract.CodexVersion + `","usage":{"inputTokens":1,"outputTokens":2}}`

var credentialVariable = regexp.MustCompile(`^(AWS_|OPENAI_|CODEX_API_|NODE_OPTIONS)`)

// fakeWorker speaks the worker's side of the channel: one JSON document per line on the inherited descriptor.
type fakeWorker struct {
	channel *os.File
	log     *os.File
}

func (w *fakeWorker) send(message string) { w.channel.WriteString(message + "\n") }

func (w *fakeWorker) completed(result, errorCode string, activeMs int) {
	w.send(`{"type":"completed","outcome":{"result":` + result + `,"error":` + errorCode +
		`,"terminated":true,"activeMs":` + itoa(activeMs) + `}}`)
}

func itoa(n int) string { b, _ := json.Marshal(n); return string(b) }

// disconnect closes the channel, as a Node worker's process.disconnect does, and ends the worker normally.
func (w *fakeWorker) disconnect() int {
	w.channel.Close()
	return 0
}

func runFakeWorker(scenario, logPath string) int {
	log, err := os.OpenFile(logPath, os.O_APPEND|os.O_CREATE|os.O_WRONLY, 0o600)
	if err != nil {
		return 70
	}
	w := &fakeWorker{channel: os.NewFile(uintptr(ChannelFD), "channel"), log: log}
	if os.Getenv(ChannelVariable) != "3" || os.Getenv(SerializationVariable) != "json" {
		return 71
	}
	w.send(`{"type":"boot"}`)
	if scenario == "boot-twice" {
		w.send(`{"type":"boot"}`)
	}
	scanner := bufio.NewScanner(w.channel)
	scanner.Buffer(make([]byte, 1<<20), 1<<26)
	for scanner.Scan() {
		line := scanner.Text()
		log.WriteString(line + "\n")
		var message struct {
			Type    string `json:"type"`
			QuietMs int    `json:"quietMs"`
		}
		if json.Unmarshal([]byte(line), &message) != nil {
			return 72
		}
		if code, done := w.handle(scenario, message.Type, message.QuietMs); done {
			return code
		}
	}
	if scenario == "ignoring" {
		time.Sleep(time.Hour)
	}
	return 0
}

// handle answers one message the task sent; it reports the exit code once the worker should end.
func (w *fakeWorker) handle(scenario, kind string, quietMs int) (int, bool) {
	now := itoa(int(time.Now().UnixMilli()))
	switch scenario {
	case "credentials", "boot-twice":
		switch kind {
		case "launch":
			for _, variable := range os.Environ() {
				if credentialVariable.MatchString(strings.SplitN(variable, "=", 2)[0]) {
					return 9, true
				}
			}
			w.send(`{"type":"ready","readiness":` + readyJSON + `}`)
		case "run":
			w.send(`{"type":"started","at":` + now + `}`)
			time.Sleep(20 * time.Millisecond)
			w.completed(workResultJSON, "null", 20)
			return w.disconnect(), true
		}
	case "reported", "early":
		switch kind {
		case "launch":
			w.send(`{"type":"ready","readiness":` + readyJSON + `}`)
		case "run":
			if scenario == "early" {
				w.send(`{"type":"phase","phase":"checking"}`)
			}
			w.send(`{"type":"started","at":` + now + `}`)
			w.send(`{"type":"phase","phase":"evaluating"}`)
			time.Sleep(300 * time.Millisecond)
			w.completed(workResultJSON, "null", 20)
			return w.disconnect(), true
		}
	case "quiet":
		switch kind {
		case "launch":
			w.send(`{"type":"ready","readiness":` + readyJSON + `}`)
		case "run":
			w.send(`{"type":"started","at":` + now + `}`)
			w.send(`{"type":"model","event":"waiting"}`)
		case "stall":
			result := strings.Replace(workResultJSON, `"Verified candidate."`, `"stalled after `+itoa(quietMs)+`"`, 1)
			result = strings.TrimSuffix(result, "}") + `,"stalled":true,"stalledProcess":"modifying"}`
			w.send(`{"type":"model","event":"idle"}`)
			w.completed(result, "null", 20)
			return w.disconnect(), true
		}
	case "exit-without-start", "exit-after-start":
		switch kind {
		case "launch":
			if scenario == "exit-without-start" {
				w.completed(workResultJSON, "null", 0)
				return 2, true
			}
			w.send(`{"type":"ready","readiness":` + readyJSON + `}`)
		case "run":
			w.send(`{"type":"started","at":` + now + `}`)
			w.completed(workResultJSON, "null", 0)
			return 2, true
		}
	case "deadline":
		switch kind {
		case "launch":
			w.send(`{"type":"ready","readiness":` + readyJSON + `}`)
		case "run":
			w.send(`{"type":"started","at":` + now + `}`)
		case "cancel":
			result := strings.TrimSuffix(workResultJSON, "}") + `,"interrupted":true}`
			w.completed(result, `"cancelled"`, 50)
			return w.disconnect(), true
		}
	case "ignoring":
		switch kind {
		case "launch":
			w.send(`{"type":"ready","readiness":` + readyJSON + `}`)
		case "run":
			w.send(`{"type":"started","at":` + now + `}`)
		}
	case "tools-absent":
		// The worker's sandbox probe found no namespace tooling: it ends the round before any readiness.
		if kind == "launch" {
			w.send(`{"type":"completed","outcome":{"result":null,"error":"tool_unavailable","terminated":true,"activeMs":0}}`)
			return w.disconnect(), true
		}
	case "probed":
		if kind == "launch" {
			w.send(`{"type":"probed","readiness":` + readyJSON + `}`)
			return w.disconnect(), true
		}
	case "discard", "discard-exit":
		if kind == "launch" {
			w.send(`{"type":"discarded","discarded":true,"hook":{"hook":"beforeRemove","status":"passed","durationMs":3,"output":"stopped"}}`)
			w.channel.Close()
			if scenario == "discard-exit" {
				return 3, true
			}
			return 0, true
		}
	}
	return 0, false
}
