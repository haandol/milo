package js

import (
	"encoding/base64"
	"strings"
)

// DecodeBase64 decodes as Node.js's Buffer.from(text, 'base64'): the URL-safe alphabet is accepted, characters
// outside the alphabet are skipped, decoding stops at the first `=`, and a trailing partial group is dropped.
func DecodeBase64(text string) []byte {
	var clean strings.Builder
	for i := 0; i < len(text); i++ {
		c := text[i]
		switch {
		case c == '=':
			i = len(text)
		case c == '-':
			clean.WriteByte('+')
		case c == '_':
			clean.WriteByte('/')
		case c >= 'A' && c <= 'Z', c >= 'a' && c <= 'z', c >= '0' && c <= '9', c == '+', c == '/':
			clean.WriteByte(c)
		}
	}
	s := clean.String()
	if len(s)%4 == 1 {
		s = s[:len(s)-1]
	}
	// The standard decoder is not strict: unused bits of a trailing partial group are ignored, as in Node.js.
	decoded, _ := base64.RawStdEncoding.DecodeString(s)
	return decoded
}
