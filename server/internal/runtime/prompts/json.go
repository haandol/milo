package prompts

import (
	"bytes"
	"encoding/json"
	"fmt"
	"unicode/utf16"
	"unicode/utf8"
)

// field is one property of an object whose keys a prompt states in a fixed order.
type field struct {
	key   string
	value any
}

// object is a JSON object that keeps its keys in the order given, as the prompts' data sections are read.
type object []field

// MarshalJSON writes the object's properties in order.
func (o object) MarshalJSON() ([]byte, error) {
	var b bytes.Buffer
	b.WriteByte('{')
	for i, f := range o {
		if i > 0 {
			b.WriteByte(',')
		}
		key, err := marshal(f.key)
		if err != nil {
			return nil, err
		}
		value, err := marshal(f.value)
		if err != nil {
			return nil, err
		}
		b.Write(key)
		b.WriteByte(':')
		b.Write(value)
	}
	b.WriteByte('}')
	return b.Bytes(), nil
}

// marshal encodes a value on one line without escaping HTML characters, as JSON.stringify does.
func marshal(value any) ([]byte, error) {
	var b bytes.Buffer
	encoder := json.NewEncoder(&b)
	encoder.SetEscapeHTML(false)
	if err := encoder.Encode(value); err != nil {
		return nil, err
	}
	return bytes.TrimSuffix(b.Bytes(), []byte("\n")), nil
}

// stringify is a value's JSON text as a prompt carries it: on one line, with the characters JSON.stringify
// leaves unescaped, U+2028 and U+2029 included, written as they are.
func stringify(value any) (string, error) {
	raw, err := marshal(value)
	if err != nil {
		return "", err
	}
	var b bytes.Buffer
	b.Grow(len(raw))
	for i := 0; i < len(raw); i++ {
		if raw[i] != '\\' || i+1 == len(raw) {
			b.WriteByte(raw[i])
			continue
		}
		switch string(raw[i:min(i+6, len(raw))]) {
		case "\\u2028":
			b.WriteString("\u2028")
			i += 5
			continue
		case "\\u2029":
			b.WriteString("\u2029")
			i += 5
			continue
		}
		b.Write(raw[i : i+2])
		i++
	}
	return b.String(), nil
}

// jsText is a string bounded as JavaScript's String.prototype.slice bounds it: the text, and the high
// surrogate a bound left alone when it split a pair, which JSON carries as its escape.
type jsText struct {
	text string
	lone rune
}

// MarshalJSON writes the text, ending in the escape of a split pair's high surrogate when there is one.
func (t jsText) MarshalJSON() ([]byte, error) {
	raw, err := marshal(t.text)
	if err != nil || t.lone == 0 {
		return raw, err
	}
	return fmt.Appendf(raw[:len(raw)-1], `\u%04x"`, t.lone), nil
}

// slice is the first limit UTF-16 code units of text, as JavaScript's String.prototype.slice counts them.
func slice(text string, limit int) jsText {
	units := 0
	for i, r := range text {
		width := utf16.RuneLen(r)
		if width < 0 {
			width = 1
		}
		if units+width <= limit {
			units += width
			continue
		}
		if units < limit {
			high, _ := utf16.EncodeRune(r)
			return jsText{text: text[:i], lone: high}
		}
		return jsText{text: text[:i]}
	}
	return jsText{text: text}
}

// orEmpty is a list that JSON carries as an empty array when there is none.
func orEmpty[T any](values []T) []T {
	if values == nil {
		return []T{}
	}
	return values
}

// tail is the last limit UTF-16 code units of text; a character that does not fit whole is left out, so the
// tail never starts inside one.
func tail(text string, limit int) string {
	units := 0
	for i := len(text); i > 0; {
		r, size := utf8.DecodeLastRuneInString(text[:i])
		width := utf16.RuneLen(r)
		if width < 0 {
			width = 1
		}
		if units+width > limit {
			return text[i:]
		}
		units += width
		i -= size
	}
	return text
}

// utf16Length is the length of text in UTF-16 code units, as JavaScript counts it.
func utf16Length(text string) int {
	units := 0
	for _, r := range text {
		if width := utf16.RuneLen(r); width > 0 {
			units += width
		} else {
			units++
		}
	}
	return units
}
