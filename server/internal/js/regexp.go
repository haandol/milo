package js

import (
	"regexp"
	"strings"
)

// space is the content of a character class of what JavaScript's `\s` matches: white space and line
// terminators, which Go's `\s` (ASCII only, no vertical tab) does not cover.
const space = `\t\n\v\f\r \x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}\x{feff}`

// Dot is what JavaScript's `.` matches without the dotAll flag: anything but a line terminator.
const Dot = `[^\n\r\x{2028}\x{2029}]`

// Regexp is a JavaScript regular expression of the u-less dialect run by Go's engine. A case-insensitive
// expression matches its input with ASCII letters lowered, as JavaScript folds an ASCII pattern without the
// unicode flag (no Kelvin sign or long s); offsets stay those of the input.
type Regexp struct {
	re   *regexp.Regexp
	fold bool
}

// MustRegexp translates a JavaScript expression with the flags i and s into Go syntax: `\s` and `\S` become
// JavaScript's white space, `.` stops at JavaScript's line terminators unless dotAll, and literal letters of
// a case-insensitive expression are lowered. Constructs Go lacks (backreferences, lookaround, the m flag) are
// refused, so each pattern that needs one is written out by hand.
func MustRegexp(source, flags string) *Regexp {
	fold := strings.Contains(flags, "i")
	dotAll := strings.Contains(flags, "s")
	if strings.Contains(flags, "m") {
		panic("js: multiline expressions are matched by hand")
	}
	var b strings.Builder
	class := false
	for i := 0; i < len(source); i++ {
		c := source[i]
		switch {
		case c == '\\' && i+1 < len(source):
			next := source[i+1]
			i++
			switch {
			case next == 's':
				if class {
					b.WriteString(space)
				} else {
					b.WriteString("[" + space + "]")
				}
			case next == 'S':
				if class {
					panic("js: \\S inside a class")
				}
				b.WriteString("[^" + space + "]")
			case next == '/':
				b.WriteByte('/')
			case next >= '1' && next <= '9':
				panic("js: backreferences are written out by hand")
			default:
				b.WriteByte('\\')
				b.WriteByte(next)
			}
		case class:
			if c == ']' {
				class = false
			}
			b.WriteByte(foldByte(c, fold))
		case !class && strings.HasPrefix(source[i:], `[\s\S]`):
			// Any character.
			b.WriteString(`(?s:.)`)
			i += len(`[\s\S]`) - 1
		case c == '[':
			class = true
			b.WriteByte(c)
			if i+1 < len(source) && source[i+1] == '^' {
				b.WriteByte('^')
				i++
			}
		case c == '(' && strings.HasPrefix(source[i:], "(?") && !strings.HasPrefix(source[i:], "(?:"):
			panic("js: lookaround is written out by hand")
		case c == '.':
			if dotAll {
				b.WriteString(`(?s:.)`)
			} else {
				b.WriteString(Dot)
			}
		default:
			b.WriteByte(foldByte(c, fold))
		}
	}
	return &Regexp{re: regexp.MustCompile(b.String()), fold: fold}
}

func foldByte(c byte, fold bool) byte {
	if fold && c >= 'A' && c <= 'Z' {
		return c + 'a' - 'A'
	}
	return c
}

func (r *Regexp) input(s string) string {
	if r.fold {
		return LowerASCII(s)
	}
	return s
}

// Test reports whether the expression matches somewhere in s.
func (r *Regexp) Test(s string) bool { return r.re.MatchString(r.input(s)) }

// Exec is the first match's submatch offsets in s, -1 for a group that took no part; nil without a match.
func (r *Regexp) Exec(s string) []int { return r.re.FindStringSubmatchIndex(r.input(s)) }

// All is every match's submatch offsets in s, as String#matchAll finds them.
func (r *Regexp) All(s string) [][]int { return r.re.FindAllStringSubmatchIndex(r.input(s), -1) }

// ReplaceFirst replaces the first match with repl, as String#replace with a non-global expression does.
func (r *Regexp) ReplaceFirst(s, repl string) string {
	m := r.Exec(s)
	if m == nil {
		return s
	}
	return s[:m[0]] + repl + s[m[1]:]
}

// ReplaceAll replaces every match with repl, as String#replace with a global expression does.
func (r *Regexp) ReplaceAll(s, repl string) string {
	matches := r.All(s)
	if matches == nil {
		return s
	}
	var b strings.Builder
	last := 0
	for _, m := range matches {
		b.WriteString(s[last:m[0]])
		b.WriteString(repl)
		last = m[1]
	}
	b.WriteString(s[last:])
	return b.String()
}

// Split splits s around the matches, as String#split does with an expression that has no groups and never
// matches empty.
func (r *Regexp) Split(s string) []string {
	matches := r.All(s)
	parts := make([]string, 0, len(matches)+1)
	last := 0
	for _, m := range matches {
		parts = append(parts, s[last:m[0]])
		last = m[1]
	}
	return append(parts, s[last:])
}
