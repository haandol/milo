package workspace

import (
	"sort"
	"strings"

	"github.com/haandol/milo/server/internal/js"
)

// Paths are ordered and measured as JavaScript strings are, so a workspace reads the same whichever language
// runs it: by UTF-16 code units.

// sortWalkOrder sorts paths in the order of a sorted depth-first walk: segment by segment, a directory's
// entries directly after the directory's position among its siblings.
func sortWalkOrder(paths []string) {
	sort.Slice(paths, func(i, j int) bool {
		left, right := strings.Split(paths[i], "/"), strings.Split(paths[j], "/")
		for index := 0; index < len(left) && index < len(right); index++ {
			if left[index] != right[index] {
				return js.DecodedLess(left[index], right[index])
			}
		}
		return len(left) < len(right)
	})
}

// writeQuoted writes s as JavaScript's JSON.stringify quotes a string.
func writeQuoted(b *strings.Builder, s string) {
	const hex = "0123456789abcdef"
	b.WriteByte('"')
	for _, r := range s {
		switch r {
		case '"':
			b.WriteString(`\"`)
		case '\\':
			b.WriteString(`\\`)
		case '\b':
			b.WriteString(`\b`)
		case '\f':
			b.WriteString(`\f`)
		case '\n':
			b.WriteString(`\n`)
		case '\r':
			b.WriteString(`\r`)
		case '\t':
			b.WriteString(`\t`)
		default:
			if r < 0x20 {
				b.WriteString(`\u00`)
				b.WriteByte(hex[r>>4])
				b.WriteByte(hex[r&0xf])
			} else {
				b.WriteRune(r)
			}
		}
	}
	b.WriteByte('"')
}
