// Package platform holds the API platform's shared helpers: content digests, fresh entropy, the project secret
// checks of text people send, and the snapshot a dispatcher tick reads the canonical work list from.
//
// The conductor step's check of each transaction (the TypeScript platform's fence) is the canonical store's own
// (store.WithinStep, store.WithinNarrowerStep, store.OutsideStep, store.CheckStep), and so is reading a kind page by
// page (store.Store.List over store.Store.Page).
package platform

import (
	"crypto/sha256"
	"encoding/hex"

	"github.com/haandol/milo/server/internal/jsjson"
)

// Hash is the lowercase hex SHA-256 of a string's UTF-8 text (a lone surrogate as U+FFFD), or of any other JSON
// value's JSON.stringify text. value is a jsjson value; one without JSON (a top-level jsjson.Undefined) panics.
func Hash(value any) string {
	var digest [32]byte
	if text, ok := value.(string); ok {
		digest = sha256.Sum256([]byte(jsjson.WellFormed(text)))
	} else {
		digest = sha256.Sum256(jsjson.MustStringify(value))
	}
	return hex.EncodeToString(digest[:])
}
