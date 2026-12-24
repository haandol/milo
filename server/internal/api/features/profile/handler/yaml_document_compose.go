package profilehandler

import (
	"errors"
	"math"
	"math/big"
	"regexp"
	"strconv"
	"strings"
	"unicode/utf8"

	"github.com/haandol/milo/server/internal/js"
	"github.com/haandol/milo/server/internal/jsjson"
)

// errUnsupported is a document with a construct the port does not print as the `yaml` package does: anchors,
// aliases, tags, explicit keys, directives, document markers and any error the `yaml` package reports.
var errUnsupported = errors.New("the document holds YAML the editor does not print")

// Scalar styles, as the `yaml` package names them; "" for a node made in code.
const (
	stylePlain        = "PLAIN"
	styleQuoteSingle  = "QUOTE_SINGLE"
	styleQuoteDouble  = "QUOTE_DOUBLE"
	styleBlockLiteral = "BLOCK_LITERAL"
	styleBlockFolded  = "BLOCK_FOLDED"
)

type nodeKind int

const (
	scalarNode nodeKind = iota
	mapNode
	seqNode
)

// yamlNode is a node of the `yaml` package's document: a scalar with its value (nil, bool, float64 or string),
// source, style and number format, or a map or sequence, with the comments and blank line before it and the
// comment after it.
type yamlNode struct {
	kind nodeKind
	// value is nil, a bool, a float64 or a string.
	value             any
	source            string
	hasSource         bool
	style             string
	format            string
	minFractionDigits int
	flow              bool
	pairs             []*yamlPair
	items             []*yamlNode
	commentBefore     string
	comment           string
	spaceBefore       bool
}

// yamlPair is a map entry; value is nil for a key without one.
type yamlPair struct {
	key, value *yamlNode
}

type yamlDocument struct {
	contents      *yamlNode
	commentBefore string
	comment       string
}

// composer reads one document of source tokens into nodes.
type composer struct {
	prelude []string
	doc     *yamlDocument
	atRoot  bool
	atKey   bool
	err     error
}

func (c *composer) fail() { c.err = errUnsupported }

// parseYAMLDocument reads front matter as the `yaml` package's parseDocument(front, { uniqueKeys: true })
// does, or errUnsupported.
func parseYAMLDocument(front string) (*yamlDocument, error) {
	c := &composer{}
	for _, token := range parseCST(front) {
		switch token.typ {
		case "document":
			if c.doc != nil {
				c.fail()
				break
			}
			c.doc = c.composeDoc(token)
			c.decorate(c.doc, false)
		case "byte-order-mark", "space":
		case "comment", "newline":
			c.prelude = append(c.prelude, token.source)
		default:
			// directives, document ends and errors
			c.fail()
		}
	}
	if c.doc != nil {
		c.decorate(c.doc, true)
	} else {
		c.doc = &yamlDocument{}
		c.decorate(c.doc, false)
	}
	if c.err != nil {
		return nil, c.err
	}
	return c.doc, nil
}

func parsePrelude(prelude []string) (comment string, afterEmptyLine bool) {
	atComment := false
	for _, source := range prelude {
		if strings.HasPrefix(source, "#") {
			sep := "\n"
			if comment == "" {
				sep = ""
			} else if afterEmptyLine {
				sep = "\n\n"
			}
			text := source[1:]
			if text == "" {
				text = " "
			}
			comment += sep + text
			atComment = true
			afterEmptyLine = false
			continue
		}
		if !atComment {
			afterEmptyLine = true
		}
		atComment = false
	}
	return comment, afterEmptyLine
}

func (c *composer) decorate(doc *yamlDocument, afterDoc bool) {
	comment, afterEmptyLine := parsePrelude(c.prelude)
	if comment != "" {
		dc := doc.contents
		switch {
		case afterDoc:
			doc.comment = joinComment(doc.comment, comment)
		case afterEmptyLine || dc == nil:
			doc.commentBefore = comment
		case dc.kind != scalarNode && !dc.flow && dc.length() > 0:
			it := dc.first()
			if it.commentBefore != "" {
				it.commentBefore = comment + "\n" + it.commentBefore
			} else {
				it.commentBefore = comment
			}
		default:
			if dc.commentBefore != "" {
				dc.commentBefore = comment + "\n" + dc.commentBefore
			} else {
				dc.commentBefore = comment
			}
		}
	}
	c.prelude = nil
}

func joinComment(a, b string) string {
	if a == "" {
		return b
	}
	return a + "\n" + b
}

func (n *yamlNode) length() int {
	if n.kind == mapNode {
		return len(n.pairs)
	}
	return len(n.items)
}

// first is a collection's first item, a map's first key.
func (n *yamlNode) first() *yamlNode {
	if n.kind == mapNode {
		return n.pairs[0].key
	}
	return n.items[0]
}

// props are what resolveProps reads of the tokens before a node.
type props struct {
	spaceBefore bool
	comment     string
	hasNewline  bool
	found       *cstToken
	comma       bool
}

func (c *composer) resolveProps(tokens []*cstToken, indicator string, flow bool, startOnNewline bool) props {
	var p props
	atNewline := startOnNewline
	commentSep := ""
	for _, token := range tokens {
		switch token.typ {
		case "space":
		case "comment":
			text := token.source[1:]
			if text == "" {
				text = " "
			}
			if p.comment == "" {
				p.comment = text
			} else {
				p.comment += commentSep + text
			}
			commentSep = ""
			atNewline = false
		case "newline":
			if atNewline {
				if p.comment != "" {
					p.comment += token.source
				} else if p.found == nil || indicator != "seq-item-ind" {
					p.spaceBefore = true
				}
			} else {
				commentSep += token.source
			}
			atNewline = true
			p.hasNewline = true
		case "anchor", "tag":
			c.fail()
		case indicator:
			if p.found != nil {
				c.fail()
			}
			p.found = token
			atNewline = indicator == "seq-item-ind" || indicator == "explicit-key-ind"
		case "comma":
			if flow {
				if p.comma {
					c.fail()
				}
				p.comma = true
				atNewline = false
				break
			}
			c.fail()
		default:
			c.fail()
			atNewline = false
		}
	}
	return p
}

func resolveEnd(end []*cstToken) string {
	comment, sep := "", ""
	for _, token := range end {
		switch token.typ {
		case "space":
		case "comment":
			text := token.source[1:]
			if text == "" {
				text = " "
			}
			if comment == "" {
				comment = text
			} else {
				comment += sep + text
			}
			sep = ""
		case "newline":
			if comment != "" {
				sep += token.source
			}
		}
	}
	return comment
}

func (c *composer) composeDoc(token *cstToken) *yamlDocument {
	doc := &yamlDocument{}
	c.atRoot = true
	p := c.resolveProps(token.start, "doc-start", false, true)
	if p.found != nil {
		c.fail()
	}
	if token.value != nil {
		doc.contents = c.composeNode(token.value, p)
	} else {
		doc.contents = c.composeEmptyNode(p)
	}
	if comment := resolveEnd(token.end); comment != "" {
		doc.comment = comment
	}
	return doc
}

func (c *composer) composeNode(token *cstToken, p props) *yamlNode {
	var node *yamlNode
	switch token.typ {
	case "scalar", "single-quoted-scalar", "double-quoted-scalar", "block-scalar":
		node = c.composeScalar(token)
	case "block-map":
		node = c.resolveBlockMap(token)
	case "block-seq":
		node = c.resolveBlockSeq(token)
	case "flow-collection":
		node = c.resolveFlowCollection(token)
	default:
		c.fail()
		node = c.composeEmptyNode(props{})
	}
	if p.spaceBefore {
		node.spaceBefore = true
	}
	if p.comment != "" {
		if token.typ == "scalar" && token.source == "" {
			node.comment = p.comment
		} else {
			node.commentBefore = p.comment
		}
	}
	return node
}

func (c *composer) composeEmptyNode(p props) *yamlNode {
	node := c.composeScalar(&cstToken{typ: "scalar", indent: -1})
	if p.spaceBefore {
		node.spaceBefore = true
	}
	if p.comment != "" {
		node.comment = p.comment
	}
	return node
}

func (c *composer) resolveBlockMap(bm *cstToken) *yamlNode {
	m := &yamlNode{kind: mapNode, pairs: []*yamlPair{}}
	if c.atRoot {
		c.atRoot = false
	}
	for _, item := range bm.items {
		next := item.key
		if next == nil && len(item.sep) > 0 {
			next = item.sep[0]
		}
		_ = next
		keyProps := c.resolveProps(item.start, "explicit-key-ind", false, true)
		if keyProps.found != nil || item.explicitKey {
			c.fail()
			continue
		}
		if !item.hasSep {
			if keyProps.comment != "" {
				m.comment = joinComment(m.comment, keyProps.comment)
			}
			continue
		}
		if item.key != nil && (item.key.typ == "block-seq" || item.key.typ == "block-map" || item.key.indent != bm.indent) {
			c.fail()
		}
		c.atKey = true
		var key *yamlNode
		if item.key != nil {
			key = c.composeNode(item.key, keyProps)
		} else {
			key = c.composeEmptyNode(keyProps)
		}
		c.atKey = false
		if mapIncludes(m.pairs, key) {
			c.fail()
		}
		startOnNewline := item.key == nil || item.key.typ == "block-scalar"
		valueProps := c.resolveProps(item.sep, "map-value-ind", false, startOnNewline)
		if valueProps.found == nil {
			c.fail()
			continue
		}
		var value *yamlNode
		if item.value != nil {
			value = c.composeNode(item.value, valueProps)
		} else {
			value = c.composeEmptyNode(valueProps)
		}
		m.pairs = append(m.pairs, &yamlPair{key: key, value: value})
	}
	return m
}

func (c *composer) resolveBlockSeq(bs *cstToken) *yamlNode {
	seq := &yamlNode{kind: seqNode, items: []*yamlNode{}}
	if c.atRoot {
		c.atRoot = false
	}
	if c.atKey {
		c.atKey = false
	}
	for _, item := range bs.items {
		p := c.resolveProps(item.start, "seq-item-ind", false, true)
		if p.found == nil {
			if item.value != nil {
				c.fail()
				continue
			}
			if p.comment != "" {
				seq.comment = p.comment
			}
			continue
		}
		if item.value != nil {
			seq.items = append(seq.items, c.composeNode(item.value, p))
		} else {
			seq.items = append(seq.items, c.composeEmptyNode(p))
		}
	}
	return seq
}

func (c *composer) resolveFlowCollection(fc *cstToken) *yamlNode {
	isMap := fc.open.source == "{"
	coll := &yamlNode{kind: seqNode, flow: true, items: []*yamlNode{}}
	if isMap {
		coll = &yamlNode{kind: mapNode, flow: true, pairs: []*yamlPair{}}
	}
	if c.atRoot {
		c.atRoot = false
	}
	if c.atKey {
		c.atKey = false
	}
	for i, item := range fc.items {
		p := c.resolveProps(item.start, "explicit-key-ind", true, false)
		if p.found != nil {
			c.fail()
			continue
		}
		if !item.hasSep && item.value == nil {
			if i == 0 && p.comma || i < len(fc.items)-1 {
				c.fail()
			}
			if p.comment != "" {
				coll.comment = joinComment(coll.comment, p.comment)
			}
			continue
		}
		if i == 0 && p.comma || i > 0 && !p.comma {
			c.fail()
		}
		if i > 0 && p.comment != "" {
			prevItemComment := ""
		loop:
			for _, st := range item.start {
				switch st.typ {
				case "comma", "space":
				case "comment":
					prevItemComment = st.source[1:]
					break loop
				default:
					break loop
				}
			}
			if prevItemComment != "" {
				var prev *yamlNode
				if isMap {
					last := coll.pairs[len(coll.pairs)-1]
					prev = last.value
					if prev == nil {
						prev = last.key
					}
				} else {
					// A flow sequence's pair is a map of its own, which takes the comment.
					prev = coll.items[len(coll.items)-1]
				}
				prev.comment = joinComment(prev.comment, prevItemComment)
				p.comment = js.SliceUTF16(p.comment, jsjson.Length(prevItemComment)+1, jsjson.Length(p.comment))
			}
		}
		if !isMap && !item.hasSep {
			var value *yamlNode
			if item.value != nil {
				value = c.composeNode(item.value, p)
			} else {
				value = c.composeEmptyNode(p)
			}
			if item.value != nil && (item.value.typ == "block-map" || item.value.typ == "block-seq") {
				c.fail()
			}
			coll.items = append(coll.items, value)
			continue
		}
		c.atKey = true
		var key *yamlNode
		if item.key != nil {
			key = c.composeNode(item.key, p)
			if item.key.typ == "block-map" || item.key.typ == "block-seq" {
				c.fail()
			}
		} else {
			key = c.composeEmptyNode(p)
		}
		c.atKey = false
		valueProps := c.resolveProps(item.sep, "map-value-ind", true, false)
		if valueProps.found == nil && item.value != nil {
			c.fail()
		}
		var value *yamlNode
		switch {
		case item.value != nil:
			value = c.composeNode(item.value, valueProps)
			if item.value.typ == "block-map" || item.value.typ == "block-seq" {
				c.fail()
			}
		case valueProps.found != nil:
			value = c.composeEmptyNode(valueProps)
		case valueProps.comment != "":
			key.comment = joinComment(key.comment, valueProps.comment)
		}
		pair := &yamlPair{key: key, value: value}
		if isMap {
			if mapIncludes(coll.pairs, key) {
				c.fail()
			}
			coll.pairs = append(coll.pairs, pair)
		} else {
			coll.items = append(coll.items, &yamlNode{kind: mapNode, flow: true, pairs: []*yamlPair{pair}})
		}
	}
	end := fc.end
	expected := "]"
	if isMap {
		expected = "}"
	}
	if len(end) == 0 || end[0].source != expected {
		c.fail()
		return coll
	}
	if comment := resolveEnd(end[1:]); comment != "" {
		coll.comment = joinComment(coll.comment, comment)
	}
	return coll
}

// mapIncludes reports whether a key equal to key (the same scalar value) is already among pairs.
func mapIncludes(pairs []*yamlPair, key *yamlNode) bool {
	for _, pair := range pairs {
		if pair.key == key || (pair.key.kind == scalarNode && key.kind == scalarNode && sameValue(pair.key.value, key.value)) {
			return true
		}
	}
	return false
}

// sameValue is JavaScript's === of two scalar values.
func sameValue(a, b any) bool {
	switch a := a.(type) {
	case float64:
		b, ok := b.(float64)
		return ok && a == b
	case nil:
		return b == nil
	default:
		return a == b
	}
}

// The core schema's scalar tests, in the order the `yaml` package tries them.
var (
	nullTest     = regexp.MustCompile(`^(?:~|[Nn]ull|NULL)?$`)
	boolTest     = regexp.MustCompile(`^(?:[Tt]rue|TRUE|[Ff]alse|FALSE)$`)
	intOctTest   = regexp.MustCompile(`^0o[0-7]+$`)
	intTest      = regexp.MustCompile(`^[-+]?[0-9]+$`)
	intHexTest   = regexp.MustCompile(`^0x[0-9a-fA-F]+$`)
	floatNaNTest = regexp.MustCompile(`^(?:[-+]?\.(?:inf|Inf|INF)|\.nan|\.NaN|\.NAN)$`)
	floatExpTest = regexp.MustCompile(`^[-+]?(?:\.[0-9]+|[0-9]+(?:\.[0-9]*)?)[eE][-+]?[0-9]+$`)
	floatTest    = regexp.MustCompile(`^[-+]?(?:\.[0-9]+|[0-9]+\.[0-9]*)$`)
	coreTests    = []*regexp.Regexp{nullTest, boolTest, intOctTest, intTest, intHexTest, floatNaNTest, floatExpTest, floatTest}
)

// resolvesAsNonString reports whether a plain scalar of text would be read as anything but a string.
func resolvesAsNonString(text string) bool {
	for _, test := range coreTests {
		if test.MatchString(text) {
			return true
		}
	}
	return false
}

func (c *composer) composeScalar(token *cstToken) *yamlNode {
	var value, style, comment string
	switch token.typ {
	case "block-scalar":
		value, style, comment = c.resolveBlockScalar(token)
	case "scalar":
		style = stylePlain
		value = plainValue(token.source)
		comment = resolveEnd(token.end)
		if token.source != "" && strings.ContainsRune("\t,%|>@`", rune(token.source[0])) {
			c.fail()
		}
	case "single-quoted-scalar":
		style = styleQuoteSingle
		source := token.source
		if len(source) < 2 || source[len(source)-1] != '\'' {
			c.fail()
			source += "'"
		}
		value = strings.ReplaceAll(foldLines(source[1:len(source)-1]), "''", "'")
		comment = resolveEnd(token.end)
	case "double-quoted-scalar":
		style = styleQuoteDouble
		value = c.doubleQuotedValue(token.source)
		comment = resolveEnd(token.end)
	}
	node := &yamlNode{kind: scalarNode, source: value, hasSource: true, style: style, comment: comment}
	if token.typ != "scalar" {
		node.value = value
		return node
	}
	switch {
	case nullTest.MatchString(value):
		node.value = nil
	case boolTest.MatchString(value):
		node.value = value[0] == 't' || value[0] == 'T'
	case intOctTest.MatchString(value):
		node.value, node.format = parseInteger(value[2:], 8), "OCT"
	case intTest.MatchString(value):
		node.value = parseInteger(value, 10)
	case intHexTest.MatchString(value):
		node.value, node.format = parseInteger(value[2:], 16), "HEX"
	case floatNaNTest.MatchString(value):
		switch {
		case strings.ToLower(value[len(value)-3:]) == "nan":
			node.value = math.NaN()
		case value[0] == '-':
			node.value = math.Inf(-1)
		default:
			node.value = math.Inf(1)
		}
	case floatExpTest.MatchString(value):
		node.value, node.format = parseFloat(value), "EXP"
	case floatTest.MatchString(value):
		node.value = parseFloat(value)
		if dot := strings.IndexByte(value, '.'); dot != -1 && value[len(value)-1] == '0' {
			node.minFractionDigits = len(value) - dot - 1
		}
	default:
		node.value = value
	}
	return node
}

// parseInteger is JavaScript's parseInt of digits (with an optional sign for radix 10).
func parseInteger(digits string, radix int) float64 {
	negative := false
	switch {
	case strings.HasPrefix(digits, "-"):
		negative, digits = true, digits[1:]
	case strings.HasPrefix(digits, "+"):
		digits = digits[1:]
	}
	n, _ := new(big.Int).SetString(digits, radix)
	f, _ := new(big.Float).SetInt(n).Float64()
	if negative {
		return -f
	}
	return f
}

func parseFloat(text string) float64 {
	f, err := strconv.ParseFloat(text, 64)
	if err != nil {
		// ParseFloat answers ±Inf with a range error, as parseFloat does.
		return f
	}
	return f
}

func plainValue(source string) string { return foldLines(source) }

// foldLines folds a flow scalar's line breaks as the `yaml` package does: a single break between lines is a
// space, more are one break fewer, white space around breaks goes.
func foldLines(source string) string {
	lines := strings.Split(source, "\n")
	if len(lines) == 1 {
		return source
	}
	trimEnd := func(s string) string {
		s = strings.TrimSuffix(s, "\r")
		return strings.TrimRight(s, " \t")
	}
	res := trimEnd(lines[0])
	sep := " "
	for _, line := range lines[1 : len(lines)-1] {
		content := trimEnd(strings.TrimLeft(line, " \t"))
		if content == "" {
			if sep == "\n" {
				res += sep
			} else {
				sep = "\n"
			}
		} else {
			res += sep + content
			sep = " "
		}
	}
	return res + sep + strings.TrimLeft(lines[len(lines)-1], " \t")
}

var escapeCodes = map[byte]string{
	'0': "\x00", 'a': "\x07", 'b': "\b", 'e': "\x1b", 'f': "\f", 'n': "\n", 'r': "\r", 't': "\t", 'v': "\v",
	'N': "\u0085", '_': "\u00a0", 'L': "\u2028", 'P': "\u2029", ' ': " ", '"': "\"", '/': "/", '\\': "\\", '\t': "\t",
}

func (c *composer) doubleQuotedValue(source string) string {
	var res strings.Builder
	for i := 1; i < len(source)-1; i++ {
		ch := source[i]
		switch {
		case ch == '\r' && source[i+1] == '\n':
		case ch == '\n':
			fold, offset := foldNewline(source, i)
			res.WriteString(fold)
			i = offset
		case ch == '\\':
			i++
			next := source[i]
			if code, ok := escapeCodes[next]; ok {
				res.WriteString(code)
			} else if next == '\n' {
				for i+1 < len(source) && (source[i+1] == ' ' || source[i+1] == '\t') {
					i++
				}
			} else if next == '\r' && i+1 < len(source) && source[i+1] == '\n' {
				i++
				for i+1 < len(source) && (source[i+1] == ' ' || source[i+1] == '\t') {
					i++
				}
			} else if next == 'x' || next == 'u' || next == 'U' {
				length := map[byte]int{'x': 2, 'u': 4, 'U': 8}[next]
				code := source[i+1 : min(i+1+length, len(source))]
				value, err := strconv.ParseUint(code, 16, 32)
				if len(code) != length || err != nil || value > 0x10FFFF {
					c.fail()
					return ""
				}
				res.WriteString(codePoint(rune(value)))
				i += length
			} else {
				c.fail()
				return ""
			}
		case ch == ' ' || ch == '\t':
			wsStart := i
			for i+1 < len(source) && (source[i+1] == ' ' || source[i+1] == '\t') {
				i++
			}
			next := byte(0)
			if i+1 < len(source) {
				next = source[i+1]
			}
			if next != '\n' && !(next == '\r' && i+2 < len(source) && source[i+2] == '\n') {
				res.WriteString(source[wsStart : i+1])
			}
		default:
			res.WriteByte(ch)
		}
	}
	if len(source) < 2 || source[len(source)-1] != '"' {
		c.fail()
	}
	return res.String()
}

// codePoint is String.fromCodePoint of r as WTF-8: a lone surrogate keeps its three bytes.
func codePoint(r rune) string {
	if r >= 0xD800 && r <= 0xDFFF {
		return string([]byte{0xED, byte(0xA0 | (r>>6)&0x1F), byte(0x80 | r&0x3F)})
	}
	buf := make([]byte, 4)
	return string(buf[:utf8.EncodeRune(buf, r)])
}

func foldNewline(source string, offset int) (string, int) {
	fold := ""
	for offset+1 < len(source) {
		ch := source[offset+1]
		if ch != ' ' && ch != '\t' && ch != '\n' && ch != '\r' {
			break
		}
		if ch == '\r' && (offset+2 >= len(source) || source[offset+2] != '\n') {
			break
		}
		if ch == '\n' {
			fold += "\n"
		}
		offset++
	}
	if fold == "" {
		fold = " "
	}
	return fold, offset
}

func (c *composer) resolveBlockScalar(scalar *cstToken) (value, style, comment string) {
	header := scalar.props[0].source
	mode := header[0]
	indent := 0
	chomp := byte(0)
	for i := 1; i < len(header); i++ {
		ch := header[i]
		if chomp == 0 && (ch == '-' || ch == '+') {
			chomp = ch
		} else if n := int(ch - '0'); indent == 0 && ch >= '1' && ch <= '9' {
			indent = n
		} else {
			c.fail()
		}
	}
	for _, token := range scalar.props[1:] {
		switch token.typ {
		case "space", "newline":
		case "comment":
			comment = token.source[1:]
		default:
			c.fail()
		}
	}
	style = styleBlockLiteral
	if mode == '>' {
		style = styleBlockFolded
	}
	type line struct{ indent, content string }
	var lines []line
	if scalar.source != "" {
		parts := strings.Split(scalar.source, "\n")
		first := parts[0]
		lead := len(first) - len(strings.TrimLeft(first, " "))
		lines = append(lines, line{first[:lead], first[lead:]})
		for _, part := range parts[1:] {
			lead := len(part) - len(strings.TrimLeft(part, " "))
			lines = append(lines, line{part[:lead], part[lead:]})
		}
	}
	chompStart := len(lines)
	for i := len(lines) - 1; i >= 0; i-- {
		if lines[i].content == "" || lines[i].content == "\r" {
			chompStart = i
		} else {
			break
		}
	}
	if chompStart == 0 {
		if chomp == '+' && len(lines) > 0 {
			return strings.Repeat("\n", max(1, len(lines)-1)), style, comment
		}
		return "", style, comment
	}
	trimIndent := scalar.indent + indent
	contentStart := 0
	for i := 0; i < chompStart; i++ {
		if lines[i].content == "" || lines[i].content == "\r" {
			if indent == 0 && len(lines[i].indent) > trimIndent {
				trimIndent = len(lines[i].indent)
			}
			continue
		}
		if len(lines[i].indent) < trimIndent {
			c.fail()
		}
		if indent == 0 {
			trimIndent = len(lines[i].indent)
		}
		contentStart = i
		if trimIndent == 0 && !c.atRoot {
			c.fail()
		}
		break
	}
	for i := len(lines) - 1; i >= chompStart; i-- {
		if len(lines[i].indent) > trimIndent {
			chompStart = i + 1
		}
	}
	slice := func(s string, from int) string {
		if from >= len(s) {
			return ""
		}
		return s[from:]
	}
	var b strings.Builder
	sep := ""
	prevMoreIndented := false
	for i := 0; i < contentStart; i++ {
		b.WriteString(slice(lines[i].indent, trimIndent) + "\n")
	}
	for i := contentStart; i < chompStart; i++ {
		lineIndent, content := lines[i].indent, lines[i].content
		content = strings.TrimSuffix(content, "\r")
		if content != "" && len(lineIndent) < trimIndent {
			c.fail()
			lineIndent = ""
		}
		switch {
		case style == styleBlockLiteral:
			b.WriteString(sep + slice(lineIndent, trimIndent) + content)
			sep = "\n"
		case len(lineIndent) > trimIndent || strings.HasPrefix(content, "\t"):
			if sep == " " {
				sep = "\n"
			} else if !prevMoreIndented && sep == "\n" {
				sep = "\n\n"
			}
			b.WriteString(sep + slice(lineIndent, trimIndent) + content)
			sep = "\n"
			prevMoreIndented = true
		case content == "":
			if sep == "\n" {
				b.WriteString("\n")
			} else {
				sep = "\n"
			}
		default:
			b.WriteString(sep + content)
			sep = " "
			prevMoreIndented = false
		}
	}
	value = b.String()
	switch chomp {
	case '-':
	case '+':
		for i := chompStart; i < len(lines); i++ {
			value += "\n" + slice(lines[i].indent, trimIndent)
		}
		if !strings.HasSuffix(value, "\n") {
			value += "\n"
		}
	default:
		value += "\n"
	}
	return value, style, comment
}
