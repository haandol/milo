package factory

import (
	"fmt"
	"slices"
	"strconv"
	"strings"
	"unicode/utf8"

	"github.com/haandol/milo/server/internal/jsjson"
)

// placeholders hides from the YAML parser what libyaml refuses or reads otherwise than the `yaml` package:
//
//   - characters the `yaml` package reads as ordinary content (controls, a carriage return that ends no line
//     once CRLF became LF, lone surrogates, NEL, the Unicode line and paragraph separators, the non-characters
//     U+FFFE and U+FFFF) become a private-use character each;
//   - the escapes `\/` and `\u` of a surrogate, which a double-quoted scalar may hold for the `yaml` package
//     but not for libyaml, become a `\U` escape of a private-use character each, an escaped backslash left as
//     it is.
//
// The private-use plane is one the text does not use, and every value read is mapped back: a placeholder to
// what it hides (the escape's meaning where the scalar read the escape, the escape's own text where it did not),
// and two surrogates that became adjacent to the pair they form.
type placeholders struct {
	base       rune
	used       bool
	escapes    []string
	texts      []string
	names      []string
	namePrefix string
}

// escapeBase is where in the plane the escape placeholders start; no hidden character lies past it.
const escapeBase = 0xE000

// escapeAt is the length of the escape at s[i:] that libyaml refuses, or 0.
func escapeAt(s string, i int) int {
	if i+1 >= len(s) || s[i] != '\\' {
		return 0
	}
	if s[i+1] == '/' {
		return 2
	}
	if s[i+1] == 'u' && i+6 <= len(s) {
		if n, err := strconv.ParseUint(s[i+2:i+6], 16, 16); err == nil && n >= 0xD800 && n <= 0xDFFF {
			return 6
		}
	}
	return 0
}

func hidden(r rune) bool {
	switch {
	case r == '\t' || r == '\n':
		return false
	case r < 0x20, r >= 0x7F && r <= 0x9F, r >= 0xD800 && r <= 0xDFFF:
		return true
	}
	return r == 0x2028 || r == 0x2029 || r == 0xFFFE || r == 0xFFFF
}

// hide replaces what libyaml would misread, choosing a private-use plane the text does not use.
func (p *placeholders) hide(s string) (string, bool) {
	need, planes := false, map[rune]bool{}
	for i := 0; i < len(s); {
		if s[i] == '\\' && i+1 < len(s) && s[i+1] == '\\' {
			i += 2
			continue
		}
		if escapeAt(s, i) > 0 {
			need = true
		}
		r, size := jsjson.DecodeRune(s, i)
		i += size
		if hidden(r) {
			need = true
		}
		if r >= 0xF0000 {
			planes[r&^0xFFFF] = true
		}
	}
	if !need {
		return s, true
	}
	upper := strings.ToUpper(s)
	switch {
	case !planes[0x100000] && !strings.Contains(upper, `\U0010E`):
		p.base = 0x100000
	case !planes[0xF0000] && !strings.Contains(upper, `\U000FE`):
		p.base = 0xF0000
	default:
		return "", false
	}
	p.used = true
	b := make([]byte, 0, len(s)+8)
	for i := 0; i < len(s); {
		if s[i] == '\\' && i+1 < len(s) && s[i+1] == '\\' {
			b = append(b, '\\', '\\')
			i += 2
			continue
		}
		if n := escapeAt(s, i); n > 0 {
			escape := s[i : i+n]
			k := slices.Index(p.escapes, escape)
			if k < 0 {
				k = len(p.escapes)
				p.escapes = append(p.escapes, escape)
				p.texts = append(p.texts, fmt.Sprintf(`\U%08X`, p.base+escapeBase+rune(k)))
			}
			b = append(b, p.texts[k]...)
			i += n
			continue
		}
		r, size := jsjson.DecodeRune(s, i)
		i += size
		if hidden(r) {
			r = p.base + r
		}
		b = jsjson.AppendRune(b, r)
	}
	return string(b), true
}

// reveal maps the placeholders in a value read back to what they hide.
func (p *placeholders) reveal(s string) string {
	if !p.used {
		return s
	}
	for k, text := range p.texts {
		s = strings.ReplaceAll(s, text, p.escapes[k])
	}
	for k := len(p.names) - 1; k >= 0; k-- {
		name := p.namePrefix + strconv.Itoa(k) + "z"
		s = strings.ReplaceAll(s, "&"+name, "&"+p.names[k])
		s = strings.ReplaceAll(s, "*"+name, "*"+p.names[k])
	}
	b := make([]byte, 0, len(s))
	var high rune = -1
	flush := func() {
		if high >= 0 {
			b = jsjson.AppendRune(b, high)
			high = -1
		}
	}
	for i := 0; i < len(s); {
		r, size := jsjson.DecodeRune(s, i)
		i += size
		if r >= p.base && r < p.base+0x10000 {
			switch offset := r - p.base; {
			case hidden(offset):
				r = offset
			case offset >= escapeBase && int(offset-escapeBase) < len(p.escapes):
				escape := p.escapes[offset-escapeBase]
				if escape == `\/` {
					r = '/'
				} else {
					n, _ := strconv.ParseUint(escape[2:], 16, 16)
					r = rune(n)
				}
			}
		}
		switch {
		case r >= 0xDC00 && r <= 0xDFFF && high >= 0:
			b = utf8.AppendRune(b, 0x10000+(high-0xD800)<<10+(r-0xDC00))
			high = -1
		case r >= 0xD800 && r <= 0xDBFF:
			flush()
			high = r
		default:
			flush()
			b = jsjson.AppendRune(b, r)
		}
	}
	flush()
	return string(b)
}
