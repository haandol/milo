package jsjson

import (
	"strings"
	"unicode/utf16"
	"unicode/utf8"
)

// DecodeRune reads the code point at s[i:] as WTF-8: UTF-8 that also holds lone surrogates. An invalid byte
// reads as U+FFFD of size 1.
func DecodeRune(s string, i int) (rune, int) {
	c := s[i]
	if c < utf8.RuneSelf {
		return rune(c), 1
	}
	if c == 0xED && i+2 < len(s) && s[i+1] >= 0xA0 && s[i+1] <= 0xBF && s[i+2] >= 0x80 && s[i+2] <= 0xBF {
		return rune(c&0x0F)<<12 | rune(s[i+1]&0x3F)<<6 | rune(s[i+2]&0x3F), 3
	}
	r, size := utf8.DecodeRuneInString(s[i:])
	if r == utf8.RuneError && size <= 1 {
		return utf8.RuneError, 1
	}
	return r, size
}

func isSurrogate(r rune) bool { return r >= 0xD800 && r <= 0xDFFF }

// AppendRune appends a code point, a lone surrogate as its three-byte WTF-8 encoding.
func AppendRune(b []byte, r rune) []byte {
	if isSurrogate(r) {
		return append(b, 0xED, byte(0x80|(r>>6)&0x3F), byte(0x80|r&0x3F))
	}
	return utf8.AppendRune(b, r)
}

// ToUTF16 returns the string's UTF-16 code units, as JavaScript holds it.
func ToUTF16(s string) []uint16 {
	units := make([]uint16, 0, len(s))
	for i := 0; i < len(s); {
		r, size := DecodeRune(s, i)
		i += size
		if r >= 0x10000 {
			a, b := utf16.EncodeRune(r)
			units = append(units, uint16(a), uint16(b))
		} else {
			units = append(units, uint16(r))
		}
	}
	return units
}

// FromUTF16 returns the JavaScript string of the UTF-16 code units: pairs become their code point, a lone
// surrogate stays.
func FromUTF16(units []uint16) string {
	b := make([]byte, 0, len(units))
	for i := 0; i < len(units); i++ {
		u := rune(units[i])
		if u >= 0xD800 && u <= 0xDBFF && i+1 < len(units) && units[i+1] >= 0xDC00 && units[i+1] <= 0xDFFF {
			b = utf8.AppendRune(b, utf16.DecodeRune(u, rune(units[i+1])))
			i++
			continue
		}
		b = AppendRune(b, u)
	}
	return string(b)
}

// Length is the string's length as JavaScript counts it, in UTF-16 code units.
func Length(s string) int {
	n := 0
	for i := 0; i < len(s); {
		r, size := DecodeRune(s, i)
		i += size
		if r >= 0x10000 {
			n += 2
		} else {
			n++
		}
	}
	return n
}

// DecodedLength is the JavaScript length of s read as Go reads UTF-8: each byte that is not valid UTF-8 counts
// as one U+FFFD, the three bytes of a lone surrogate included, as a JavaScript runtime counts bytes it decoded.
// Length, which reads a lone surrogate as one code unit, differs only there.
func DecodedLength(s string) int {
	n := 0
	for _, r := range s {
		if r >= 0x10000 {
			n += 2
		} else {
			n++
		}
	}
	return n
}

// HasLoneSurrogate reports whether the string holds a lone surrogate, which UTF-8 cannot encode.
func HasLoneSurrogate(s string) bool {
	for i := 0; i < len(s); {
		r, size := DecodeRune(s, i)
		if isSurrogate(r) {
			return true
		}
		i += size
	}
	return false
}

// WellFormed replaces lone surrogates with U+FFFD, as a conversion to a USVString (TextEncoder, URL) does.
func WellFormed(s string) string {
	if !HasLoneSurrogate(s) {
		return s
	}
	b := make([]byte, 0, len(s))
	for i := 0; i < len(s); {
		r, size := DecodeRune(s, i)
		i += size
		if isSurrogate(r) {
			r = utf8.RuneError
		}
		b = utf8.AppendRune(b, r)
	}
	return string(b)
}

// DecodeUTF8 decodes bytes as the WHATWG UTF-8 decoder does (Buffer#toString, TextDecoder): each maximal
// invalid subsequence becomes one U+FFFD. A leading byte order mark is kept.
func DecodeUTF8(data []byte) string {
	if utf8.Valid(data) {
		return string(data)
	}
	var b strings.Builder
	b.Grow(len(data) + 8)
	for i := 0; i < len(data); {
		c := data[i]
		if c < 0x80 {
			b.WriteByte(c)
			i++
			continue
		}
		need, lower, upper := 0, byte(0x80), byte(0xBF)
		switch {
		case c >= 0xC2 && c <= 0xDF:
			need = 1
		case c >= 0xE0 && c <= 0xEF:
			need = 2
			if c == 0xE0 {
				lower = 0xA0
			} else if c == 0xED {
				upper = 0x9F
			}
		case c >= 0xF0 && c <= 0xF4:
			need = 3
			if c == 0xF0 {
				lower = 0x90
			} else if c == 0xF4 {
				upper = 0x8F
			}
		default:
			b.WriteRune(utf8.RuneError)
			i++
			continue
		}
		j := i + 1
		ok := true
		for k := 0; k < need; k++ {
			if j >= len(data) || data[j] < lower || data[j] > upper {
				ok = false
				break
			}
			lower, upper = 0x80, 0xBF
			j++
		}
		if !ok {
			b.WriteRune(utf8.RuneError)
			i = j
			continue
		}
		b.Write(data[i:j])
		i = j
	}
	return b.String()
}

// IsSpace reports whether r is white space or a line terminator to String#trim and a regular expression's \s.
func IsSpace(r rune) bool {
	switch r {
	case '\t', '\n', '\v', '\f', '\r', ' ', 0x00A0, 0x1680, 0x2028, 0x2029, 0x202F, 0x205F, 0x3000, 0xFEFF:
		return true
	}
	return r >= 0x2000 && r <= 0x200A
}

// Trim removes leading and trailing whitespace as String#trim does.
func Trim(s string) string { return TrimEnd(TrimStart(s)) }

// TrimStart removes leading whitespace as String#trimStart does.
func TrimStart(s string) string {
	start := 0
	for start < len(s) {
		r, size := DecodeRune(s, start)
		if !IsSpace(r) {
			break
		}
		start += size
	}
	return s[start:]
}

// TrimEnd removes trailing whitespace as String#trimEnd does.
func TrimEnd(s string) string {
	end := len(s)
	for end > 0 {
		r, size := utf8.DecodeLastRuneInString(s[:end])
		if !IsSpace(r) {
			break
		}
		end -= size
	}
	return s[:end]
}

// CodePoints is the number of code points of a JavaScript string, a lone surrogate counting as one: the length
// zod's string bounds and Array.from count. A high and a low surrogate held apart in WTF-8 form one pair, as
// they do once JavaScript joins them; an invalid byte counts as one U+FFFD.
func CodePoints(s string) int {
	n := 0
	for i := 0; i < len(s); n++ {
		r, size := DecodeRune(s, i)
		i += size
		if r >= 0xD800 && r <= 0xDBFF && i < len(s) {
			if low, next := DecodeRune(s, i); low >= 0xDC00 && low <= 0xDFFF {
				i += next
			}
		}
	}
	return n
}
