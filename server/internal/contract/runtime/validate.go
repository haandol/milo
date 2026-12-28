package runtime

import (
	"embed"
	"io/fs"

	"github.com/haandol/milo/server/internal/contract/schemaset"
)

// The contract's documents as `bun run contracts` generates them from the schemas that define the runtime
// contract. Validation reads these, so the Go runtime accepts exactly what the contract allows.
//
//go:embed schema/*.json
var documents embed.FS

var set = schemaset.New(mustSub(documents, "schema"), rules)

func mustSub(fsys fs.FS, dir string) fs.FS {
	sub, err := fs.Sub(fsys, dir)
	if err != nil {
		panic(err)
	}
	return sub
}

// Validate reports whether raw is a valid instance of the named contract document (its schema name without
// the `.json` suffix, such as "runtimeControl"). It checks the structure, values and limits the contract
// states, including the rules it names for code in `x-milo-rules`.
func Validate(name string, raw []byte) error { return set.Validate(name, raw) }

// Decode validates raw against the named contract document and then decodes it into out.
func Decode(name string, raw []byte, out any) error { return set.Decode(name, raw, out) }
