package js

import (
	"slices"
	"strings"
	"sync"
	"unicode"
	"unicode/utf8"

	"golang.org/x/text/collate"
	"golang.org/x/text/language"

	"github.com/haandol/milo/server/internal/jsjson"
)

// CompareUTF16 orders strings as JavaScript's default sort and `<` do: by UTF-16 code units.
func CompareUTF16(a, b string) int {
	if a == b {
		return 0
	}
	return slices.Compare(jsjson.ToUTF16(a), jsjson.ToUTF16(b))
}

// SortUTF16 sorts strings as JavaScript's default sort does: stably, by UTF-16 code units.
func SortUTF16(values []string) { slices.SortStableFunc(values, CompareUTF16) }

// SliceUTF16 is s.slice(start, end) in UTF-16 code units for a start and end clamped to the string; a pair the
// cut splits leaves its half as a lone surrogate.
func SliceUTF16(s string, start, end int) string {
	units := jsjson.ToUTF16(s)
	if end > len(units) {
		end = len(units)
	}
	if start < 0 {
		start = 0
	}
	if start >= end {
		return ""
	}
	if start == 0 && end == len(units) {
		return s
	}
	return jsjson.FromUTF16(units[start:end])
}

// PrefixUTF16 is s.slice(0, n): the first n UTF-16 code units, which may end in half a surrogate pair.
func PrefixUTF16(s string, n int) string { return SliceUTF16(s, 0, n) }

// DecodedLess orders strings by their UTF-16 code units as JavaScript's `<` does, reading them as
// jsjson.DecodedLength does: each byte that is not valid UTF-8 is one U+FFFD.
func DecodedLess(a, b string) bool {
	for a != "" && b != "" {
		ra, sa := utf8.DecodeRuneInString(a)
		rb, sb := utf8.DecodeRuneInString(b)
		if ra != rb {
			ua, ub := firstUnit(ra), firstUnit(rb)
			if ua != ub {
				return ua < ub
			}
			// Both are supplementary characters with the same high surrogate; the low surrogate follows the
			// code point.
			return ra < rb
		}
		a, b = a[sa:], b[sb:]
	}
	return a == "" && b != ""
}

// firstUnit is the first UTF-16 code unit of r.
func firstUnit(r rune) rune {
	if r < 0x10000 {
		return r
	}
	return 0xd800 + (r-0x10000)>>10
}

// rootCollators compare strings by the Unicode root collation, which is what JavaScript's localeCompare uses
// with no locale: punctuation and symbols are not ignored, and the two cases of a letter differ only at the
// tertiary level, lowercase first. A collator keeps working buffers, so each comparison borrows one.
var rootCollators = sync.Pool{New: func() any { return collate.New(language.Und) }}

// LocaleCompare compares two strings as JavaScript's localeCompare does without a locale: the Unicode root
// collation.
func LocaleCompare(a, b string) int {
	collator := rootCollators.Get().(*collate.Collator)
	defer rootCollators.Put(collator)
	return collator.CompareString(a, b)
}

// LowerASCII lowers the ASCII letters of s and keeps every other byte, so offsets into it are offsets into s.
// It is how a JavaScript regular expression without the unicode flag folds case for an ASCII pattern.
func LowerASCII(s string) string {
	for i := 0; i < len(s); i++ {
		if c := s[i]; c >= 'A' && c <= 'Z' {
			b := []byte(s)
			for j := i; j < len(b); j++ {
				if b[j] >= 'A' && b[j] <= 'Z' {
					b[j] += 'a' - 'A'
				}
			}
			return string(b)
		}
	}
	return s
}

// ToLowerCase is String#toLowerCase: the Unicode default lowercase mapping, full where SpecialCasing gives an
// unconditional one (U+0130) and with the final sigma rule, independent of any locale.
func ToLowerCase(s string) string {
	var b strings.Builder
	b.Grow(len(s))
	for i := 0; i < len(s); {
		r, size := jsjson.DecodeRune(s, i)
		switch {
		case r == utf8.RuneError && size == 1, r >= 0xD800 && r <= 0xDFFF:
			b.WriteString(s[i : i+size])
		case r == 0x0130:
			b.WriteString("i\u0307")
		case r == 0x03A3:
			if finalSigma(s, i, i+size) {
				b.WriteRune(0x03C2)
			} else {
				b.WriteRune(0x03C3)
			}
		default:
			b.WriteRune(unicode.ToLower(r))
		}
		i += size
	}
	return b.String()
}

// finalSigma reports whether the capital sigma at s[start:end] ends a word: a cased letter comes before it
// and none after it, case-ignorable characters skipped on both sides.
func finalSigma(s string, start, end int) bool {
	before := false
	for i := start; i > 0; {
		r, size := previous(s, i)
		i -= size
		if caseIgnorable(r) {
			continue
		}
		before = cased(r)
		break
	}
	if !before {
		return false
	}
	for i := end; i < len(s); {
		r, size := jsjson.DecodeRune(s, i)
		i += size
		if caseIgnorable(r) {
			continue
		}
		return !cased(r)
	}
	return true
}

// previous decodes the code point that ends at s[:end], a lone surrogate's WTF-8 encoding as the surrogate.
func previous(s string, end int) (rune, int) {
	if end >= 3 {
		if r, size := jsjson.DecodeRune(s, end-3); size == 3 && r >= 0xD800 && r <= 0xDFFF {
			return r, 3
		}
	}
	return utf8.DecodeLastRuneInString(s[:end])
}

// cased is Unicode's Cased property: Lowercase, Uppercase or titlecase letters.
func cased(r rune) bool {
	return unicode.IsLower(r) || unicode.IsUpper(r) || unicode.IsTitle(r) ||
		unicode.Is(unicode.Other_Lowercase, r) || unicode.Is(unicode.Other_Uppercase, r)
}

// caseIgnorable is Unicode's Case_Ignorable property: nonspacing and enclosing marks, format characters,
// modifier letters and symbols, and the word-internal punctuation of Word_Break MidLetter, MidNumLet and
// Single_Quote.
func caseIgnorable(r rune) bool {
	switch r {
	case 0x0027, 0x002E, 0x003A, 0x00B7, 0x0387, 0x055F, 0x05F4, 0x2018, 0x2019, 0x2024, 0x2027,
		0xFE13, 0xFE52, 0xFE55, 0xFF07, 0xFF0E, 0xFF1A:
		return true
	}
	return unicode.In(r, unicode.Mn, unicode.Me, unicode.Cf, unicode.Lm, unicode.Sk)
}
