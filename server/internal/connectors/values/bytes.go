package values

import (
	"bytes"
	"unicode/utf8"

	"github.com/haandol/milo/server/internal/js"
	"github.com/haandol/milo/server/internal/jsjson"
)

// ContentBytes is a change's content as bytes: base64 decoded as Node.js decodes it (see js.DecodeBase64), or
// the text as UTF-8 with any lone surrogate written as U+FFFD.
func ContentBytes(content string, base64Encoded bool) []byte {
	if base64Encoded {
		return js.DecodeBase64(content)
	}
	return []byte(jsjson.WellFormed(content))
}

// IsBinary reports whether bytes are not text: they hold a zero byte or are not valid UTF-8.
func IsBinary(content []byte) bool {
	return bytes.IndexByte(content, 0) >= 0 || !utf8.Valid(content)
}
