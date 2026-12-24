// Package requestsdomain holds the request feature's pure rules.
package requestsdomain

import (
	"crypto/sha256"
	"encoding/hex"

	"github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
)

// RequestStatement is a fixed request revision as citable business-statement evidence: a text source file at
// domain.RequestStatementPath whose content is the request's statement text (the title, a blank line, then
// the body) and whose digest is the SHA-256, in hex, of that text's UTF-8 bytes (a lone surrogate as U+FFFD), so a citation is bound to
// the exact text.
func RequestStatement(title, body string) runtime.RuntimeSnapshotFile {
	text := domain.RequestStatementText(title, body)
	sum := sha256.Sum256([]byte(jsjson.WellFormed(text)))
	return runtime.RuntimeSnapshotFile{
		Path:     domain.RequestStatementPath,
		Digest:   hex.EncodeToString(sum[:]),
		Content:  &text,
		Encoding: runtime.Utf8,
		Kind:     runtime.RuntimeSnapshotFileKindText,
	}
}
