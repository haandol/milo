//go:build wasip1

// Command definition-check is the installation plugin's definition checker: definitioncheck.CheckDefinition built
// as a WebAssembly module that the plugin calls like a function, so a push is judged by the parser and the rules
// the server observes a merged definition with. It imports nothing that reads a file or a network; its caller
// hands it the bytes of one definition file (scripts/definition-check.mjs builds it).
package main

import (
	"encoding/json"
	"unsafe"

	"github.com/haandol/milo/server/internal/api/features/profile/domain/definitioncheck"
)

// input and output are the buffers the caller writes and reads in the module's memory. They stay referenced here
// between calls, so the garbage collector keeps them.
var input, output []byte

// reserve makes room for the next check's input and answers where it starts.
//
//go:wasmexport reserve
func reserve(size uint32) uint32 {
	input = make([]byte, size+1)
	return address(input)
}

// check judges the input: the first pathSize bytes name the definition file, and the rest, up to size, are its
// content. A file the commit does not have has no content and absent is 1. It answers where the judgement's JSON
// starts; length gives its size.
//
//go:wasmexport check
func check(pathSize, size, absent uint32) uint32 {
	var content []byte
	if absent == 0 {
		content = input[pathSize:size:size]
	}
	// A check is strings and numbers only, which always encode.
	output, _ = json.Marshal(definitioncheck.CheckDefinition(string(input[:pathSize]), content))
	return address(output)
}

// length is the size of the last judgement's JSON.
//
//go:wasmexport length
func length() uint32 { return uint32(len(output)) }

func address(buffer []byte) uint32 { return uint32(uintptr(unsafe.Pointer(unsafe.SliceData(buffer)))) }

func main() {}
