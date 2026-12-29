// Package httpauth is the HTTP contract of the authentication routes: the request input each route reads and
// the body each answers with. Its source is the hand-written documents under contracts/http/auth; `bun run
// contracts` copies them under schema/, with the canonical-record documents they reference at their paths
// under contracts/, and generates the types in types.go from them.
package httpauth

import (
	"embed"
	"encoding/json"
	"fmt"
	"io/fs"
	"strings"

	"github.com/haandol/milo/server/internal/contract/schemaset"
)

//go:embed schema
var documents embed.FS

// directory is where the contract's own documents are within schema/.
const directory = "http/auth/"

var set = func() *schemaset.Set {
	sub, err := fs.Sub(documents, "schema")
	if err != nil {
		panic(err)
	}
	return schemaset.New(sub, nil)
}()

// Validate reports whether raw is a valid instance of the named document of the contract, such as
// "sessionRequest".
func Validate(name string, raw []byte) error {
	if name == "" || strings.ContainsAny(name, "/.") {
		return fmt.Errorf("%q is not a document of the authentication contract", name)
	}
	return set.Validate(directory+name, raw)
}

// Decode validates raw against the named document and then decodes it into out.
func Decode(name string, raw []byte, out any) error {
	if err := Validate(name, raw); err != nil {
		return err
	}
	return json.Unmarshal(raw, out)
}

// Names are the documents of the contract.
func Names() []string {
	all, _ := set.Names()
	var names []string
	for _, name := range all {
		if own, ok := strings.CutPrefix(name, directory); ok {
			names = append(names, own)
		}
	}
	return names
}
