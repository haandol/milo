package app

import (
	"bytes"
	"encoding/json"

	contract "github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/runtime/modelcalls"
)

// withModelCalls is output with the round's model calls while they are valid. Within maxBytes the calls'
// message metadata gives way first, oldest calls first, so every call stays; only an output that cannot hold
// every call even without messages goes without them. Agent-trace evidence never changes the result it describes, so any record the
// output cannot carry leaves the output as it was.
func withModelCalls(output contract.RuntimeOutput, recorded []modelcalls.Call, maxBytes int64) contract.RuntimeOutput {
	if len(recorded) == 0 || modelcalls.Validate(recorded) != nil {
		return output
	}
	bare := make([]modelcalls.Call, len(recorded))
	for i, call := range recorded {
		bare[i] = modelcalls.WithoutMessages(call)
	}
	full, err := toContract(recorded)
	if err != nil {
		return output
	}
	stripped, err := toContract(bare)
	if err != nil {
		return output
	}
	sizes := func(calls []contract.ModelCall) ([]int64, bool) {
		result := make([]int64, len(calls))
		for i, call := range calls {
			raw, err := compact(call)
			if err != nil {
				return nil, false
			}
			result[i] = int64(len(raw))
		}
		return result, true
	}
	fullSizes, ok := sizes(full)
	if !ok {
		return output
	}
	bareSizes, ok := sizes(stripped)
	if !ok {
		return output
	}
	empty := output
	empty.ModelCalls = []contract.ModelCall{}
	raw, err := compact(empty)
	if err != nil {
		return output
	}
	// The output with an empty list, a comma between each two calls, and each call.
	total := int64(len(raw)) + int64(len(recorded)) - 1
	for _, size := range fullSizes {
		total += size
	}
	shed := 0
	for total > maxBytes && shed < len(recorded) {
		total += bareSizes[shed] - fullSizes[shed]
		shed++
	}
	if total > maxBytes {
		return output
	}
	extended := output
	extended.ModelCalls = append(append([]contract.ModelCall{}, stripped[:shed]...), full[shed:]...)
	raw, err = compact(extended)
	if err != nil || int64(len(raw)) > maxBytes || contract.Validate("runtimeOutput", raw) != nil {
		return output
	}
	return extended
}

// toContract is the recorded calls in the runtime contract's modelCall shape.
func toContract(calls []modelcalls.Call) ([]contract.ModelCall, error) {
	raw, err := json.Marshal(calls)
	if err != nil {
		return nil, err
	}
	var converted []contract.ModelCall
	if err := json.Unmarshal(raw, &converted); err != nil {
		return nil, err
	}
	return converted, nil
}

// compact is value's JSON as the output upload writes it: compact and without HTML escaping.
func compact(value any) ([]byte, error) {
	var buffer bytes.Buffer
	encoder := json.NewEncoder(&buffer)
	encoder.SetEscapeHTML(false)
	if err := encoder.Encode(value); err != nil {
		return nil, err
	}
	return bytes.TrimSuffix(buffer.Bytes(), []byte("\n")), nil
}
