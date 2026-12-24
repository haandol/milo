package jsjson

import (
	"errors"
	"math"
	"strconv"
)

// ErrSyntax is a text JSON.parse refuses.
var ErrSyntax = errors.New("jsjson: invalid JSON")

// ParseBytes reads bytes as JavaScript reads a UTF-8 body into a string (invalid sequences become U+FFFD) and
// then parses it with JSON.parse.
func ParseBytes(data []byte) (any, error) { return Parse(DecodeUTF8(data)) }

type parser struct {
	s string
	i int
}

type frame struct {
	object *Object
	array  []any
	key    string
}

// Parse parses a JavaScript string as JSON.parse does: a repeated key keeps its first place and its last
// value, numbers are float64 (overflowing to an infinity), and lone surrogate escapes are kept. It keeps no
// recursion, so deep nesting cannot exhaust the stack.
func Parse(s string) (any, error) {
	p := &parser{s: s}
	var stack []*frame
	p.space()
	for {
		var value any
		if p.i >= len(p.s) {
			return nil, ErrSyntax
		}
		switch c := p.s[p.i]; {
		case c == '{':
			p.i++
			p.space()
			if p.peek() == '}' {
				p.i++
				value = NewObject()
				break
			}
			key, err := p.key()
			if err != nil {
				return nil, err
			}
			stack = append(stack, &frame{object: NewObject(), key: key})
			continue
		case c == '[':
			p.i++
			p.space()
			if p.peek() == ']' {
				p.i++
				value = []any{}
				break
			}
			stack = append(stack, &frame{array: []any{}})
			continue
		case c == '"':
			text, err := p.str()
			if err != nil {
				return nil, err
			}
			value = text
		case c == 't':
			if !p.literal("true") {
				return nil, ErrSyntax
			}
			value = true
		case c == 'f':
			if !p.literal("false") {
				return nil, ErrSyntax
			}
			value = false
		case c == 'n':
			if !p.literal("null") {
				return nil, ErrSyntax
			}
			value = nil
		default:
			number, err := p.number()
			if err != nil {
				return nil, err
			}
			value = number
		}
		// Place the value and close every container it completes.
		for {
			if len(stack) == 0 {
				p.space()
				if p.i != len(p.s) {
					return nil, ErrSyntax
				}
				return value, nil
			}
			top := stack[len(stack)-1]
			if top.object != nil {
				top.object.Set(top.key, value)
			} else {
				top.array = append(top.array, value)
			}
			p.space()
			c := p.peek()
			p.i++
			if c == ',' {
				p.space()
				if top.object != nil {
					key, err := p.key()
					if err != nil {
						return nil, err
					}
					top.key = key
				}
				break
			}
			if top.object != nil && c == '}' {
				value = top.object
			} else if top.object == nil && c == ']' {
				value = top.array
			} else {
				return nil, ErrSyntax
			}
			stack = stack[:len(stack)-1]
		}
	}
}

func (p *parser) peek() byte {
	if p.i < len(p.s) {
		return p.s[p.i]
	}
	return 0
}

func (p *parser) space() {
	for p.i < len(p.s) {
		switch p.s[p.i] {
		case ' ', '\t', '\n', '\r':
			p.i++
		default:
			return
		}
	}
}

func (p *parser) literal(word string) bool {
	if len(p.s)-p.i >= len(word) && p.s[p.i:p.i+len(word)] == word {
		p.i += len(word)
		return true
	}
	return false
}

// key reads an object key and the colon after it.
func (p *parser) key() (string, error) {
	if p.peek() != '"' {
		return "", ErrSyntax
	}
	key, err := p.str()
	if err != nil {
		return "", err
	}
	p.space()
	if p.peek() != ':' {
		return "", ErrSyntax
	}
	p.i++
	p.space()
	return key, nil
}

func hexValue(c byte) (uint16, bool) {
	switch {
	case c >= '0' && c <= '9':
		return uint16(c - '0'), true
	case c >= 'a' && c <= 'f':
		return uint16(c-'a') + 10, true
	case c >= 'A' && c <= 'F':
		return uint16(c-'A') + 10, true
	}
	return 0, false
}

func (p *parser) str() (string, error) {
	p.i++
	start := p.i
	// The common string has no escape and no surrogate, and is the text itself.
	for p.i < len(p.s) {
		c := p.s[p.i]
		if c == '"' {
			text := p.s[start:p.i]
			p.i++
			return text, nil
		}
		if c == '\\' || c < 0x20 || c == 0xED {
			break
		}
		p.i++
	}
	units := ToUTF16(p.s[start:p.i])
	for {
		if p.i >= len(p.s) {
			return "", ErrSyntax
		}
		c := p.s[p.i]
		switch {
		case c == '"':
			p.i++
			return FromUTF16(units), nil
		case c < 0x20:
			return "", ErrSyntax
		case c == '\\':
			if p.i+1 >= len(p.s) {
				return "", ErrSyntax
			}
			escape := p.s[p.i+1]
			p.i += 2
			switch escape {
			case '"', '\\', '/':
				units = append(units, uint16(escape))
			case 'b':
				units = append(units, '\b')
			case 'f':
				units = append(units, '\f')
			case 'n':
				units = append(units, '\n')
			case 'r':
				units = append(units, '\r')
			case 't':
				units = append(units, '\t')
			case 'u':
				if p.i+4 > len(p.s) {
					return "", ErrSyntax
				}
				var unit uint16
				for k := 0; k < 4; k++ {
					v, ok := hexValue(p.s[p.i+k])
					if !ok {
						return "", ErrSyntax
					}
					unit = unit<<4 | v
				}
				p.i += 4
				units = append(units, unit)
			default:
				return "", ErrSyntax
			}
		default:
			r, size := DecodeRune(p.s, p.i)
			p.i += size
			if r >= 0x10000 {
				units = append(units, uint16(0xD800+((r-0x10000)>>10)), uint16(0xDC00+((r-0x10000)&0x3FF)))
			} else {
				units = append(units, uint16(r))
			}
		}
	}
}

func (p *parser) digits() int {
	start := p.i
	for p.i < len(p.s) && p.s[p.i] >= '0' && p.s[p.i] <= '9' {
		p.i++
	}
	return p.i - start
}

func (p *parser) number() (float64, error) {
	start := p.i
	if p.peek() == '-' {
		p.i++
	}
	switch c := p.peek(); {
	case c == '0':
		p.i++
	case c >= '1' && c <= '9':
		p.digits()
	default:
		return 0, ErrSyntax
	}
	if p.peek() == '.' {
		p.i++
		if p.digits() == 0 {
			return 0, ErrSyntax
		}
	}
	if c := p.peek(); c == 'e' || c == 'E' {
		p.i++
		if c := p.peek(); c == '+' || c == '-' {
			p.i++
		}
		if p.digits() == 0 {
			return 0, ErrSyntax
		}
	}
	f, err := strconv.ParseFloat(p.s[start:p.i], 64)
	if err != nil {
		var numeric *strconv.NumError
		if !errors.As(err, &numeric) || numeric.Err != strconv.ErrRange {
			return 0, ErrSyntax
		}
		if math.IsInf(f, 0) || f == 0 {
			return f, nil
		}
	}
	return f, nil
}
