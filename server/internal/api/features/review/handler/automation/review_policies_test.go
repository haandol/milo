package automation

import (
	"strings"
	"testing"

	"github.com/haandol/milo/server/internal/jsjson"
)

// A policy text is bounded in code points as zod counts them: a lone surrogate is one, not the three bytes it
// is stored in.
func TestAPolicyTextCountsALoneSurrogateAsOneCodePoint(t *testing.T) {
	lone := jsjson.FromUTF16([]uint16{0xD800})
	for text, want := range map[string]bool{
		strings.Repeat("a", 199) + lone: true, strings.Repeat("😀", 200): true,
		strings.Repeat("a", 200) + lone: false, "": false,
	} {
		if _, ok := inputText(jsjson.Obj("name", text), "name", 1, 200); ok != want {
			t.Errorf("%d code points read as within 1 to 200: %v", jsjson.CodePoints(text), ok)
		}
	}
}
