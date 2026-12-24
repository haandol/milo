package reviewdomain

import (
	"github.com/haandol/milo/server/internal/js"
	"github.com/haandol/milo/server/internal/jsjson"
)

// group is the text of submatch n of a match, and whether the group took part.
func group(s string, m []int, n int) (string, bool) {
	if m == nil || 2*n+1 >= len(m) || m[2*n] < 0 {
		return "", false
	}
	return s[m[2*n]:m[2*n+1]], true
}

// utf16Index is the UTF-16 offset JavaScript gives the byte offset at of s.
func utf16Index(s string, at int) int { return jsjson.Length(s[:at]) }

// lines splits text as `split(/\r?\n/)` does.
func lines(text string) []string { return crlf.Split(text) }

var crlf = js.MustRegexp(`\r?\n`, "")

// isLineTerminator reports whether r ends a line to JavaScript's `^`, `$` and `.`.
func isLineTerminator(r rune) bool { return r == '\n' || r == '\r' || r == 0x2028 || r == 0x2029 }
