package ticket

import (
	"strings"

	"github.com/haandol/milo/server/internal/jsjson"
)

// The text rules here read strings as JavaScript holds them: lengths and offsets count UTF-16 code units,
// white space is what `\s` and String#trim match, and a lone surrogate (kept as its three-byte WTF-8 encoding)
// passes through unchanged.

// collapse replaces every run of white space with one space, as `text.replace(/\s+/g, ' ')` does.
func collapse(s string) string {
	var b strings.Builder
	b.Grow(len(s))
	inSpace := false
	for i := 0; i < len(s); {
		r, size := jsjson.DecodeRune(s, i)
		if jsjson.IsSpace(r) {
			if !inSpace {
				b.WriteByte(' ')
			}
			inSpace = true
		} else {
			b.WriteString(s[i : i+size])
			inSpace = false
		}
		i += size
	}
	return b.String()
}

// blank reports whether the text says nothing: only white space.
func blank(s string) bool { return jsjson.Trim(s) == "" }
