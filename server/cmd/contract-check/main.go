// Command contract-check validates contract instances against the Go server's embedded contract documents.
// It reads one JSON object per line, {"name": "<contract document>", "value": <instance>}, and writes one line
// per input, {"ok": true} or {"ok": false, "error": "..."}, so other languages' tests can compare their own
// judgement of the same instances with the Go one.
//
// With -contract http/auth, the name is a document of the authentication routes' HTTP contract, such as
// sessionRequest.
//
// With -contract store, the name is a record kind of the canonical store and the value a document body. The
// body must be valid, and decoding it into the kind's Go type and encoding it again must give the same JSON:
// absent, null and empty kept apart, and every record object's keys in their order. The answer also carries
// the encoded body as "value".
//
// With -contract definition, the name is a factory definition's goal (product or factory) and the value the
// definition file's text as a JSON string. The server's definition parser judges it: a valid definition
// answers {"definition", "body", "ignored", "adjusted"} as "value", a refused one its problems as "value".
package main

import (
	"bufio"
	"encoding/json"
	"flag"
	"fmt"
	"os"

	profiledomain "github.com/haandol/milo/server/internal/api/features/profile/domain"
	"github.com/haandol/milo/server/internal/contract/httpauth"
	"github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
)

type request struct {
	Name  string          `json:"name"`
	Value json.RawMessage `json:"value"`
}

type answer struct {
	OK    bool            `json:"ok"`
	Error string          `json:"error,omitempty"`
	Value json.RawMessage `json:"value,omitempty"`
}

func main() {
	contract := flag.String("contract", "runtime", "the contract the instances belong to: runtime, store, http/auth or definition")
	flag.Parse()
	check := map[string]func(request) answer{"runtime": checkRuntime, "store": checkStore, "http/auth": checkHTTPAuth,
		"definition": checkDefinition}[*contract]
	if check == nil {
		fmt.Fprintln(os.Stderr, "contract-check: unknown contract", *contract)
		os.Exit(2)
	}
	in := bufio.NewScanner(os.Stdin)
	in.Buffer(make([]byte, 0, 1<<20), 64<<20)
	out := json.NewEncoder(os.Stdout)
	for in.Scan() {
		var req request
		if err := json.Unmarshal(in.Bytes(), &req); err != nil {
			fmt.Fprintln(os.Stderr, "contract-check: unreadable request:", err)
			os.Exit(2)
		}
		if err := out.Encode(check(req)); err != nil {
			os.Exit(2)
		}
	}
	if err := in.Err(); err != nil {
		fmt.Fprintln(os.Stderr, "contract-check:", err)
		os.Exit(2)
	}
}

func checkRuntime(req request) answer {
	if err := runtime.Validate(req.Name, req.Value); err != nil {
		return answer{OK: false, Error: err.Error()}
	}
	return answer{OK: true}
}

func checkHTTPAuth(req request) answer {
	if err := httpauth.Validate(req.Name, req.Value); err != nil {
		return answer{OK: false, Error: err.Error()}
	}
	return answer{OK: true}
}

func checkDefinition(req request) answer {
	var text string
	if err := json.Unmarshal(req.Value, &text); err != nil {
		return answer{Error: "the definition is no JSON string"}
	}
	parsed, problems := profiledomain.ParseFactoryDefinition(text, cstore.FactoryGoal(req.Name))
	if problems != nil {
		encoded, _ := json.Marshal(problems)
		return answer{Error: "refused", Value: encoded}
	}
	ignored, adjusted := parsed.Ignored, parsed.Adjusted
	if ignored == nil {
		ignored = []string{}
	}
	if adjusted == nil {
		adjusted = []cstore.FactoryAdjustment{}
	}
	encoded, err := json.Marshal(map[string]any{"definition": parsed.Definition, "body": parsed.Body,
		"ignored": ignored, "adjusted": adjusted})
	if err != nil {
		return answer{Error: "not encodable: " + err.Error()}
	}
	return answer{OK: true, Value: encoded}
}

func checkStore(req request) answer {
	value, err := cstore.Empty(req.Name)
	if err != nil {
		return answer{Error: err.Error()}
	}
	if err := cstore.Decode(req.Name, req.Value, value); err != nil {
		return answer{Error: "invalid: " + err.Error()}
	}
	encoded, err := json.Marshal(value)
	if err != nil {
		return answer{Error: "not encodable: " + err.Error()}
	}
	if err := sameJSON(req.Value, encoded); err != nil {
		return answer{Error: "changed by the Go type: " + err.Error(), Value: encoded}
	}
	if err := recordOrder(value, req.Value); err != nil {
		return answer{Error: err.Error(), Value: encoded}
	}
	return answer{OK: true, Value: encoded}
}
