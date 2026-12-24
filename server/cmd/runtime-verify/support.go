package main

import (
	"bytes"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"strings"

	contract "github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/runtime/codexappserver"
	"github.com/haandol/milo/server/internal/runtime/evaluationfiles"
	"github.com/haandol/milo/server/internal/runtime/hooks"
	"github.com/haandol/milo/server/internal/runtime/process"
	"github.com/haandol/milo/server/internal/runtime/runner"
	"github.com/haandol/milo/server/internal/runtime/sandbox"
	"github.com/haandol/milo/server/internal/runtime/workflowartifacts"
	"github.com/haandol/milo/server/internal/runtime/workspace"
)

// failed is a gate assertion that did not hold. Its message names the expectation, never process output; the
// gate prints a fixed line for any failure, then this message (fixed text, never command or model output).
type failed struct{ message string }

func (f failed) Error() string { return f.message }

// ensure fails the gate unless ok holds, as an assertion does: it unwinds to the gate's recovery.
func ensure(ok bool, format string, args ...any) {
	if !ok {
		panic(failed{fmt.Sprintf(format, args...)})
	}
}

// must fails the gate on err.
func must(err error) {
	if err != nil {
		panic(err)
	}
}

// runtimeError is the runtime contract's error code err carries, outermost first, or fallback when it carries
// none: a runtime part's failure keeps its code, and anything else (an assertion, a parse, a file system
// error) is the fallback. The runtime packages keep their own lookups unexported, so the gate defines it.
func runtimeError(err error, fallback contract.RuntimeError) contract.RuntimeError {
	for err != nil {
		switch e := err.(type) {
		case *sandbox.Error:
			return e.Code
		case *process.Error:
			return e.Code
		case *runner.Error:
			return e.Code
		case *hooks.Error:
			return e.Code
		case *workspace.Error:
			return e.Code
		case *codexappserver.Error:
			return e.Code
		case *evaluationfiles.Error:
			return e.Code
		case *workflowartifacts.Error:
			return e.Code
		case *domain.Error:
			return contract.RuntimeError(e.Code)
		}
		if joined, ok := err.(interface{ Unwrap() []error }); ok {
			for _, inner := range joined.Unwrap() {
				if code := runtimeError(inner, ""); code != "" {
					return code
				}
			}
			return fallback
		}
		err = errors.Unwrap(err)
	}
	return fallback
}

// encode is value's JSON text as JSON.stringify writes it: compact and without HTML escapes.
func encode(value any) []byte {
	var buffer bytes.Buffer
	encoder := json.NewEncoder(&buffer)
	encoder.SetEscapeHTML(false)
	must(encoder.Encode(value))
	return bytes.TrimSuffix(buffer.Bytes(), []byte("\n"))
}

// quoted is text as a JavaScript string literal.
func quoted(text string) string { return string(encode(text)) }

// shellQuote is text as one POSIX shell word.
func shellQuote(text string) string { return "'" + strings.ReplaceAll(text, "'", `'\''`) + "'" }

func sha256Hex(text string) string {
	sum := sha256.Sum256([]byte(text))
	return hex.EncodeToString(sum[:])
}

// field is one member of an object.
type field struct {
	key   string
	value any
}

// object is a JSON object that keeps its members in the order they were set, as a JavaScript object literal
// does.
type object []field

// obj builds an object from alternating keys and values.
func obj(pairs ...any) object {
	o := make(object, 0, len(pairs)/2)
	for i := 0; i+1 < len(pairs); i += 2 {
		o = append(o, field{pairs[i].(string), pairs[i+1]})
	}
	return o
}

// with is a copy of o with each key set, in place when present and appended otherwise, as a spread followed by
// overrides is.
func (o object) with(pairs ...any) object {
	out := append(object{}, o...)
	for i := 0; i+1 < len(pairs); i += 2 {
		key, value := pairs[i].(string), pairs[i+1]
		replaced := false
		for j := range out {
			if out[j].key == key {
				out[j].value, replaced = value, true
				break
			}
		}
		if !replaced {
			out = append(out, field{key, value})
		}
	}
	return out
}

func (o object) get(key string) any {
	for _, f := range o {
		if f.key == key {
			return f.value
		}
	}
	return nil
}

// MarshalJSON writes the members in order.
func (o object) MarshalJSON() ([]byte, error) {
	var buffer bytes.Buffer
	buffer.WriteByte('{')
	for i, f := range o {
		if i > 0 {
			buffer.WriteByte(',')
		}
		buffer.Write(encode(f.key))
		buffer.WriteByte(':')
		buffer.Write(encode(f.value))
	}
	buffer.WriteByte('}')
	return buffer.Bytes(), nil
}

// tree is value's JSON form as generic values, for a fixture edited as JavaScript edits an object.
func tree(value any) any {
	var out any
	must(json.Unmarshal(encode(value), &out))
	return out
}

// clone is a deep copy of a fixture, as structuredClone is.
func clone(value map[string]any) map[string]any { return tree(value).(map[string]any) }

// at is the object member path of a fixture.
func at(value map[string]any, path ...string) map[string]any {
	for _, key := range path {
		value = value[key].(map[string]any)
	}
	return value
}

// decode reads a fixture's JSON form as T.
func decode[T any](value any) T {
	var out T
	must(json.Unmarshal(encode(value), &out))
	return out
}
