package js

import (
	"errors"
	"strings"

	"github.com/haandol/milo/server/internal/jsjson"
)

// ErrURIComponent is a text encodeURIComponent refuses, as JavaScript's throws a URIError: one holding a lone
// surrogate. It has no public category, so it reaches people only as an internal error.
var ErrURIComponent = errors.New("values: text cannot be URI encoded")

// EncodeURIComponent percent-encodes s as JavaScript's encodeURIComponent does: every byte of its UTF-8 form
// except letters, digits and - _ . ! ~ * ' ( ). A high and a low surrogate held apart in WTF-8 are the pair
// they form in JavaScript; a lone surrogate is ErrURIComponent.
func EncodeURIComponent(s string) (string, error) {
	if jsjson.HasLoneSurrogate(s) {
		if s = jsjson.FromUTF16(jsjson.ToUTF16(s)); jsjson.HasLoneSurrogate(s) {
			return "", ErrURIComponent
		}
	}
	const hex = "0123456789ABCDEF"
	var b strings.Builder
	for i := 0; i < len(s); i++ {
		c := s[i]
		if c >= 'A' && c <= 'Z' || c >= 'a' && c <= 'z' || c >= '0' && c <= '9' || strings.IndexByte("-_.!~*'()", c) >= 0 {
			b.WriteByte(c)
			continue
		}
		b.WriteByte('%')
		b.WriteByte(hex[c>>4])
		b.WriteByte(hex[c&15])
	}
	return b.String(), nil
}
