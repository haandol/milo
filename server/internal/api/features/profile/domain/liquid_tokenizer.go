package profiledomain

import "errors"

// The tokenizer reads a body as the TypeScript engine (liquidjs 10.30.1) reads it, over UTF-16 code units, so
// that every position, boundary and character class is the same.

var errSyntax = errors.New("template syntax")

const (
	typeWord        = 1
	typeBlank       = 4
	typeQuote       = 8
	typeInlineBlank = 16
	typeNumber      = 32
	typeSign        = 64
	typePunctuation = 128
)

var asciiTypes = [128]uint8{0, 0, 0, 0, 0, 0, 0, 0, 0, 20, 4, 4, 4, 20, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
	0, 0, 0, 20, 2, 8, 0, 0, 0, 0, 8, 0, 0, 0, 64, 0, 65, 0, 0, 33, 33, 33, 33, 33, 33, 33, 33, 33, 33, 0, 0, 2, 2, 2,
	1, 0, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 1, 0, 1, 1, 1, 1,
	1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0}

// charType is the character class of a code unit; -1 (no character) has none.
func charType(c int) uint8 {
	if c < 0 {
		return 0
	}
	if c < 128 {
		return asciiTypes[c]
	}
	switch c {
	case 160, 5760, 6158, 8192, 8193, 8194, 8195, 8196, 8197, 8198, 8199, 8200, 8201, 8202, 8232, 8233, 8239,
		8287, 12288:
		return typeBlank
	case 8220, 8221:
		return typePunctuation
	}
	return 0
}

// isWordChar is the engine's isWord: any other character from 128 up is a word character.
func isWordChar(c int) bool {
	if c < 0 {
		return false
	}
	if c >= 128 {
		return charType(c) == 0
	}
	return asciiTypes[c]&typeWord != 0
}

type trieNode struct {
	children     map[uint16]*trieNode
	end          bool
	needBoundary bool
	data         any
}

func buildTrie(entries map[string]any) *trieNode {
	root := &trieNode{children: map[uint16]*trieNode{}}
	for name, data := range entries {
		node := root
		units := u16(name)
		for i, c := range units {
			next := node.children[c]
			if next == nil {
				next = &trieNode{children: map[uint16]*trieNode{}}
				node.children[c] = next
			}
			if i == len(units)-1 && isWordChar(int(c)) {
				next.needBoundary = true
			}
			node = next
		}
		node.data = data
		node.end = true
	}
	return root
}

var operatorNames = []string{"==", "!=", ">", "<", ">=", "<=", "contains", "not", "and", "or"}

var (
	operatorTrie = func() *trieNode {
		entries := map[string]any{}
		for _, name := range operatorNames {
			entries[name] = name
		}
		return buildTrie(entries)
	}()
	literalTrie = buildTrie(map[string]any{
		"true": true, "false": false, "nil": nilDrop, "null": nilDrop, "empty": emptyDrop, "blank": blankDrop,
	})
)

type tokenKind int

const (
	kindNumber tokenKind = iota
	kindLiteral
	kindTag
	kindOutput
	kindHTML
	kindPropertyAccess
	kindWord
	kindRange
	kindQuoted
	kindOperator
	kindFilteredValue
)

// tok is a value token: a number, a literal, an identifier (word), a quoted text, an operator, a property
// access, a range or a filtered value.
type tok struct {
	kind       tokenKind
	input      []uint16
	begin, end int

	number   float64
	text     string // a word's or quoted text's content
	literal  any
	operator string
	variable *tok
	props    []*tok
	lhs, rhs *tok
	initial  *expression
	filters  []*filterToken
}

func (t *tok) getText() string { return sliceText(t.input, t.begin, t.end) }

func (t *tok) size() int { return t.end - t.begin }

func sliceText(input []uint16, begin, end int) string {
	if begin < 0 {
		begin = 0
	}
	if end > len(input) {
		end = len(input)
	}
	if end <= begin {
		return ""
	}
	return fromU16(input[begin:end])
}

// content is the value an operand token stands for (`'content' in token`), and whether it has one.
func (t *tok) content() (any, bool) {
	switch t.kind {
	case kindNumber:
		return t.number, true
	case kindLiteral:
		return t.literal, true
	case kindWord, kindQuoted:
		return t.text, true
	}
	return nil, false
}

type filterArg struct {
	keyed bool
	key   string
	value *tok // nil when a keyword argument has no value
}

type filterToken struct {
	name string
	args []filterArg
}

type hashToken struct {
	name  *tok
	value *tok
}

type expression struct{ postfix []*tok }

func (e *expression) valid() bool { return len(e.postfix) > 0 }

func operatorPrecedence(op string) int {
	switch op {
	case "==", "!=", ">", "<", ">=", "<=", "contains":
		return 2
	case "not":
		return 1
	case "and", "or":
		return 0
	}
	return 1
}

func newExpression(tokens []*tok) *expression {
	var postfix, ops []*tok
	for _, t := range tokens {
		if t.kind == kindOperator {
			for len(ops) > 0 && operatorPrecedence(ops[len(ops)-1].operator) > operatorPrecedence(t.operator) {
				postfix = append(postfix, ops[len(ops)-1])
				ops = ops[:len(ops)-1]
			}
			ops = append(ops, t)
		} else {
			postfix = append(postfix, t)
		}
	}
	for len(ops) > 0 {
		postfix = append(postfix, ops[len(ops)-1])
		ops = ops[:len(ops)-1]
	}
	return &expression{postfix: postfix}
}

type tokenizer struct {
	input []uint16
	p, n  int
	// rawBeginAt is where a raw block's tag began while the tokenizer is inside it, -1 otherwise.
	rawBeginAt int
}

func newTokenizer(input []uint16, begin, end int) *tokenizer {
	return &tokenizer{input: input, p: begin, n: end, rawBeginAt: -1}
}

// reader is a tokenizer over a whole text.
func reader(text string) *tokenizer {
	u := u16(text)
	return newTokenizer(u, 0, len(u))
}

func (t *tokenizer) at(i int) int {
	if i < 0 || i >= len(t.input) {
		return -1
	}
	return int(t.input[i])
}

func (t *tokenizer) peek(n int) int {
	if t.p+n >= t.n {
		return -1
	}
	return t.at(t.p + n)
}

func (t *tokenizer) peekType(n int) uint8 {
	if t.p+n >= t.n {
		return 0
	}
	return charType(t.at(t.p + n))
}

func (t *tokenizer) end() bool { return t.p >= t.n }

func (t *tokenizer) advance(step int) { t.p += step }

func (t *tokenizer) read() int {
	c := t.at(t.p)
	t.p++
	return c
}

func (t *tokenizer) skipBlank() {
	for t.peekType(0)&typeBlank != 0 {
		t.p++
	}
}

// match reports whether the input at the position starts with word, an ASCII delimiter.
func (t *tokenizer) match(word string) bool {
	for i := 0; i < len(word); i++ {
		if t.at(t.p+i) != int(word[i]) {
			return false
		}
	}
	return true
}

// rmatch reports whether the input before the position ends with pattern, an ASCII delimiter.
func (t *tokenizer) rmatch(pattern string) bool {
	for i := 0; i < len(pattern); i++ {
		if int(pattern[len(pattern)-1-i]) != t.at(t.p-1-i) {
			return false
		}
	}
	return true
}

func (t *tokenizer) readTo(end string) int {
	for t.p < t.n {
		t.p++
		if t.rmatch(end) {
			return t.p
		}
	}
	return -1
}

func (t *tokenizer) matchTrie(trie *trieNode) int {
	node := trie
	i := t.p
	var info *trieNode
	for i < t.n {
		next := node.children[uint16(t.input[i])]
		if next == nil {
			break
		}
		node = next
		i++
		if node.end {
			info = node
		}
	}
	if info == nil {
		return -1
	}
	if info.needBoundary && isWordChar(t.peek(i-t.p)) {
		return -1
	}
	return i
}

func (t *tokenizer) readOperator() *tok {
	t.skipBlank()
	end := t.matchTrie(operatorTrie)
	if end == -1 {
		return nil
	}
	op := &tok{kind: kindOperator, input: t.input, begin: t.p, end: end}
	op.operator = op.getText()
	t.p = end
	return op
}

func (t *tokenizer) readExpressionTokens() ([]*tok, error) {
	var tokens []*tok
	for t.p < t.n {
		if op := t.readOperator(); op != nil {
			tokens = append(tokens, op)
			continue
		}
		operand, err := t.readValue()
		if err != nil {
			return nil, err
		}
		if operand != nil {
			tokens = append(tokens, operand)
			continue
		}
		break
	}
	return tokens, nil
}

func (t *tokenizer) readExpression() (*expression, error) {
	tokens, err := t.readExpressionTokens()
	if err != nil {
		return nil, err
	}
	return newExpression(tokens), nil
}

func (t *tokenizer) readFilteredValue() (*tok, error) {
	begin := t.p
	initial, err := t.readExpression()
	if err != nil {
		return nil, err
	}
	if !initial.valid() {
		return nil, errSyntax
	}
	filters, err := t.readFilters()
	if err != nil {
		return nil, err
	}
	return &tok{kind: kindFilteredValue, input: t.input, begin: begin, end: t.p, initial: initial, filters: filters}, nil
}

func (t *tokenizer) readFilters() ([]*filterToken, error) {
	var filters []*filterToken
	for {
		filter, err := t.readFilter()
		if err != nil {
			return nil, err
		}
		if filter == nil {
			return filters, nil
		}
		filters = append(filters, filter)
	}
}

func (t *tokenizer) readFilter() (*filterToken, error) {
	t.skipBlank()
	if t.end() {
		return nil, nil
	}
	if t.peek(0) == ')' || t.peek(0) == ',' {
		return nil, nil
	}
	if t.read() != '|' {
		return nil, errSyntax
	}
	name := t.readIdentifier()
	if name.size() == 0 {
		if !t.end() {
			return nil, errSyntax
		}
		return nil, nil
	}
	var args []filterArg
	t.skipBlank()
	if t.peek(0) == ':' {
		for {
			t.p++
			arg, ok, err := t.readFilterArg()
			if err != nil {
				return nil, err
			}
			if ok {
				args = append(args, arg)
			}
			t.skipBlank()
			if !(t.end() || t.peek(0) == ',' || t.peek(0) == '|' || t.peek(0) == ')') {
				return nil, errSyntax
			}
			if t.peek(0) != ',' {
				break
			}
		}
	} else if t.peek(0) == '|' || t.peek(0) == ')' || t.peek(0) == ',' || t.end() {
		// no arguments
	} else {
		return nil, errSyntax
	}
	return &filterToken{name: name.getText(), args: args}, nil
}

func (t *tokenizer) readFilterArg() (filterArg, bool, error) {
	key, err := t.readValue()
	if err != nil || key == nil {
		return filterArg{}, false, err
	}
	t.skipBlank()
	if t.peek(0) != ':' {
		return filterArg{value: key}, true, nil
	}
	t.p++
	value, err := t.readValue()
	if err != nil {
		return filterArg{}, false, err
	}
	return filterArg{keyed: true, key: key.getText(), value: value}, true, nil
}

func (t *tokenizer) readIdentifier() *tok {
	t.skipBlank()
	begin := t.p
	for !t.end() && isWordChar(t.peek(0)) {
		t.p++
	}
	id := &tok{kind: kindWord, input: t.input, begin: begin, end: t.p}
	id.text = id.getText()
	return id
}

func (t *tokenizer) readNonEmptyIdentifier() *tok {
	id := t.readIdentifier()
	if id.size() == 0 {
		return nil
	}
	return id
}

func (t *tokenizer) readTagName() string {
	t.skipBlank()
	if t.at(t.p) == '#' {
		t.p++
		return "#"
	}
	return t.readIdentifier().getText()
}

func (t *tokenizer) readHashes() ([]hashToken, error) {
	var hashes []hashToken
	for {
		t.skipBlank()
		if t.peek(0) == ',' {
			t.p++
		}
		name := t.readNonEmptyIdentifier()
		if name == nil {
			return hashes, nil
		}
		var value *tok
		t.skipBlank()
		if t.peek(0) == ':' {
			t.p++
			v, err := t.readValue()
			if err != nil {
				return nil, err
			}
			value = v
		}
		hashes = append(hashes, hashToken{name: name, value: value})
	}
}

func (t *tokenizer) readValue() (*tok, error) {
	t.skipBlank()
	begin := t.p
	variable := t.readLiteral()
	if variable == nil {
		q, err := t.readQuoted()
		if err != nil {
			return nil, err
		}
		variable = q
	}
	if variable == nil {
		variable = t.readNumber()
	}
	if variable == nil && t.peek(0) == '(' {
		v, err := t.readGroupOrRange()
		if err != nil {
			return nil, err
		}
		variable = v
	}
	props, err := t.readProperties(variable == nil)
	if err != nil {
		return nil, err
	}
	if len(props) == 0 {
		return variable, nil
	}
	return &tok{kind: kindPropertyAccess, input: t.input, begin: begin, end: t.p, variable: variable, props: props}, nil
}

func (t *tokenizer) readScopeValue() (*tok, error) {
	t.skipBlank()
	begin := t.p
	props, err := t.readProperties(true)
	if err != nil {
		return nil, err
	}
	if len(props) == 0 {
		return nil, nil
	}
	return &tok{kind: kindPropertyAccess, input: t.input, begin: begin, end: t.p, props: props}, nil
}

func (t *tokenizer) readProperties(isBegin bool) ([]*tok, error) {
	var props []*tok
	for {
		if t.peek(0) == '[' {
			t.p++
			prop, err := t.readValue()
			if err != nil {
				return nil, err
			}
			if prop == nil {
				prop = &tok{kind: kindWord, input: t.input, begin: t.p, end: t.p}
			}
			if t.readTo("]") == -1 {
				return nil, errSyntax
			}
			props = append(props, prop)
			continue
		}
		if isBegin && len(props) == 0 {
			if prop := t.readNonEmptyIdentifier(); prop != nil {
				props = append(props, prop)
				continue
			}
		}
		if t.peek(0) == '.' && t.peek(1) != '.' {
			t.p++
			prop := t.readNonEmptyIdentifier()
			if prop == nil {
				break
			}
			props = append(props, prop)
			continue
		}
		break
	}
	return props, nil
}

func (t *tokenizer) readNumber() *tok {
	t.skipBlank()
	decimal, digit := false, false
	n := 0
	if t.peekType(0)&typeSign != 0 {
		n++
	}
	for t.p+n <= t.n {
		if t.peekType(n)&typeNumber != 0 {
			digit = true
			n++
		} else if t.peek(n) == '.' && t.peek(n+1) != '.' {
			if decimal || !digit {
				return nil
			}
			decimal = true
			n++
		} else {
			break
		}
	}
	if digit && !isWordChar(t.peek(n)) {
		num := &tok{kind: kindNumber, input: t.input, begin: t.p, end: t.p + n}
		num.number = stringToNumber(num.getText())
		t.advance(n)
		return num
	}
	return nil
}

func (t *tokenizer) readLiteral() *tok {
	t.skipBlank()
	end := t.matchTrie(literalTrie)
	if end == -1 {
		return nil
	}
	lit := &tok{kind: kindLiteral, input: t.input, begin: t.p, end: end}
	switch lit.getText() {
	case "true":
		lit.literal = true
	case "false":
		lit.literal = false
	case "nil", "null":
		lit.literal = nilDrop
	case "empty":
		lit.literal = emptyDrop
	case "blank":
		lit.literal = blankDrop
	}
	t.p = end
	return lit
}

func (t *tokenizer) readGroupOrRange() (*tok, error) {
	t.skipBlank()
	begin := t.p
	if t.peek(0) != '(' {
		return nil, nil
	}
	t.p++
	lhs, err := t.readValueOrThrow()
	if err != nil {
		return nil, err
	}
	t.skipBlank()
	if t.peek(0) == '.' && t.peek(1) == '.' {
		t.p += 2
		rhs, err := t.readValueOrThrow()
		if err != nil {
			return nil, err
		}
		t.skipBlank()
		if t.read() != ')' {
			return nil, errSyntax
		}
		return &tok{kind: kindRange, input: t.input, begin: begin, end: t.p, lhs: lhs, rhs: rhs}, nil
	}
	return nil, errSyntax
}

func (t *tokenizer) readValueOrThrow() (*tok, error) {
	value, err := t.readValue()
	if err != nil {
		return nil, err
	}
	if value == nil {
		return nil, errSyntax
	}
	return value, nil
}

// readQuoted reads a quoted text; it fails where the engine's reading of its escapes fails.
func (t *tokenizer) readQuoted() (*tok, error) {
	t.skipBlank()
	begin := t.p
	if t.peekType(0)&typeQuote == 0 {
		return nil, nil
	}
	t.p++
	escaped := false
	for t.p < t.n {
		t.p++
		if t.at(t.p-1) == t.at(begin) && !escaped {
			break
		}
		if escaped {
			escaped = false
		} else if t.at(t.p-1) == '\\' {
			escaped = true
		}
	}
	q := &tok{kind: kindQuoted, input: t.input, begin: begin, end: t.p}
	text, ok := parseStringLiteral(u16(q.getText()))
	if !ok {
		return nil, errSyntax
	}
	q.text = text
	return q, nil
}

func isHex(c int) bool {
	return (c >= '0' && c <= '9') || (c >= 'a' && c <= 'f') || (c >= 'A' && c <= 'F')
}

func hexVal(c int) int {
	switch {
	case c >= 97:
		return c - 87
	case c >= 65:
		return c - 55
	}
	return c - 48
}

// parseStringLiteral is the engine's reading of a quoted text's escapes. It fails where the engine does: a \u
// escape whose hex digits run to the end of the text (the engine then reads past it).
func parseStringLiteral(str []uint16) (string, bool) {
	at := func(i int) int {
		if i < 0 || i >= len(str) {
			return -1
		}
		return int(str[i])
	}
	var ret []uint16
	for i := 1; i < len(str)-1; i++ {
		if str[i] != '\\' {
			ret = append(ret, str[i])
			continue
		}
		next := at(i + 1)
		switch next {
		case 'b':
			ret = append(ret, '\b')
			i++
			continue
		case 'f':
			ret = append(ret, '\f')
			i++
			continue
		case 'n':
			ret = append(ret, '\n')
			i++
			continue
		case 'r':
			ret = append(ret, '\r')
			i++
			continue
		case 't':
			ret = append(ret, '\t')
			i++
			continue
		case 'v':
			ret = append(ret, 0x0B)
			i++
			continue
		}
		if next == 'u' {
			val := 0
			j := i + 2
			for j <= i+5 {
				c := at(j)
				if c == -1 {
					// /[\da-fA-F]/.test(undefined) reads "undefined", whose 'd' matches; hexVal then fails.
					return "", false
				}
				if !isHex(c) {
					break
				}
				val = val*16 + hexVal(c)
				j++
			}
			i = j - 1
			ret = append(ret, uint16(val))
		} else if !(next >= '0' && next <= '7') {
			i++
			if c := at(i); c >= 0 {
				ret = append(ret, uint16(c))
			}
		} else {
			j := i + 1
			val := 0
			for j <= i+3 {
				c := at(j)
				if !(c >= '0' && c <= '7') {
					break
				}
				val = val*8 + hexVal(c)
				j++
			}
			i = j - 1
			ret = append(ret, uint16(val))
		}
	}
	return fromU16(ret), true
}

// Top-level tokens: text, outputs and tags.

type topToken struct {
	kind         tokenKind // kindHTML, kindOutput or kindTag
	input        []uint16
	begin, end   int
	contentBegin int
	contentEnd   int
	trimLeft     bool
	trimRight    bool
	// HTML: how many code units whitespace control trims from each side.
	htmlTrimLeft  int
	htmlTrimRight int
	// Tag: its name, its arguments and the tokenizer that read the name.
	name      string
	args      string
	tokenizer *tokenizer
	liquid    bool // a line of a liquid tag, whose arguments follow its tokenizer
}

func (t *topToken) getText() string { return sliceText(t.input, t.begin, t.end) }

func (t *topToken) content() string { return sliceText(t.input, t.contentBegin, t.contentEnd) }

func (t *topToken) argsText() string {
	if t.liquid {
		return sliceText(t.input, t.tokenizer.p, t.contentEnd)
	}
	return t.args
}

func (t *topToken) htmlContent() string {
	return sliceText(t.input, t.begin+t.htmlTrimLeft, t.end-t.htmlTrimRight)
}

func delimited(kind tokenKind, input []uint16, contentBegin, contentEnd, begin, end int) *topToken {
	at := func(i int) int {
		if i < 0 || i >= len(input) {
			return -1
		}
		return int(input[i])
	}
	tl := at(contentBegin) == '-'
	tr := at(contentEnd-1) == '-'
	l, r := contentBegin, contentEnd
	if tl {
		l++
	}
	if tr {
		r--
	}
	for l < r && charType(at(l))&typeBlank != 0 {
		l++
	}
	for r > l && charType(at(r-1))&typeBlank != 0 {
		r--
	}
	return &topToken{kind: kind, input: input, begin: begin, end: end, contentBegin: l, contentEnd: r,
		trimLeft: tl, trimRight: tr}
}

func newTagToken(input []uint16, begin, end int) (*topToken, error) {
	token := delimited(kindTag, input, begin+2, end-2, begin, end)
	token.tokenizer = newTokenizer(input, token.contentBegin, token.contentEnd)
	token.name = token.tokenizer.readTagName()
	if token.name == "" {
		return nil, errSyntax
	}
	token.tokenizer.skipBlank()
	token.args = sliceText(input, token.tokenizer.p, token.contentEnd)
	return token, nil
}

func newLiquidTagToken(input []uint16, begin, end int) (*topToken, error) {
	token := delimited(kindTag, input, begin, end, begin, end)
	token.liquid = true
	token.tokenizer = newTokenizer(input, token.contentBegin, token.contentEnd)
	token.name = token.tokenizer.readTagName()
	if token.name == "" {
		return nil, errSyntax
	}
	token.tokenizer.skipBlank()
	return token, nil
}

func (t *tokenizer) readTopLevelTokens() ([]*topToken, error) {
	var tokens []*topToken
	for t.p < t.n {
		token, err := t.readTopLevelToken()
		if err != nil {
			return nil, err
		}
		tokens = append(tokens, token)
	}
	whiteSpaceControl(tokens)
	return tokens, nil
}

func (t *tokenizer) readTopLevelToken() (*topToken, error) {
	if t.rawBeginAt > -1 {
		return t.readEndrawOrRawContent()
	}
	if t.match("{%") {
		return t.readTagToken()
	}
	if t.match("{{") {
		return t.readOutputToken()
	}
	return t.readHTMLToken(), nil
}

func (t *tokenizer) readHTMLToken() *topToken {
	begin := t.p
	for t.p < t.n {
		if t.match("{%") || t.match("{{") {
			break
		}
		t.p++
	}
	return &topToken{kind: kindHTML, input: t.input, begin: begin, end: t.p}
}

func (t *tokenizer) readTagToken() (*topToken, error) {
	begin := t.p
	if end, _ := t.readToDelimiter("%}", false); end == -1 {
		return nil, errSyntax
	}
	token, err := newTagToken(t.input, begin, t.p)
	if err != nil {
		return nil, err
	}
	if token.name == "raw" {
		t.rawBeginAt = begin
	}
	return token, nil
}

func (t *tokenizer) readToDelimiter(delimiter string, respectQuoted bool) (int, error) {
	t.skipBlank()
	for t.p < t.n {
		if respectQuoted && t.peekType(0)&typeQuote != 0 {
			if _, err := t.readQuoted(); err != nil {
				return 0, err
			}
			continue
		}
		t.p++
		if t.rmatch(delimiter) {
			return t.p, nil
		}
	}
	return -1, nil
}

func (t *tokenizer) readOutputToken() (*topToken, error) {
	begin := t.p
	if end, err := t.readToDelimiter("}}", true); err != nil || end == -1 {
		return nil, errSyntax
	}
	return delimited(kindOutput, t.input, begin+2, t.p-2, begin, t.p), nil
}

func (t *tokenizer) readEndrawOrRawContent() (*topToken, error) {
	begin := t.p
	leftPos := t.readTo("{%") - 2
	for t.p < t.n {
		if t.readIdentifier().getText() != "endraw" {
			leftPos = t.readTo("{%") - 2
			continue
		}
		for t.p <= t.n {
			if t.rmatch("%}") {
				end := t.p
				if begin == leftPos {
					t.rawBeginAt = -1
					return newTagToken(t.input, begin, end)
				}
				t.p = leftPos
				return &topToken{kind: kindHTML, input: t.input, begin: begin, end: leftPos}, nil
			}
			if t.rmatch("{%") {
				break
			}
			t.p++
		}
	}
	return nil, errSyntax
}

func (t *tokenizer) readLiquidTagTokens() ([]*topToken, error) {
	var tokens []*topToken
	for t.p < t.n {
		t.skipBlank()
		if t.end() {
			break
		}
		begin := t.p
		_, _ = t.readToDelimiter("\n", false)
		token, err := newLiquidTagToken(t.input, begin, t.p)
		if err != nil {
			return nil, err
		}
		tokens = append(tokens, token)
	}
	return tokens, nil
}

func whiteSpaceControl(tokens []*topToken) {
	inRaw := false
	for i, token := range tokens {
		if token.kind != kindTag && token.kind != kindOutput {
			continue
		}
		if !inRaw && token.trimLeft && i > 0 {
			trimHTMLLeft(tokens[i-1])
		}
		if token.kind == kindTag {
			if token.name == "raw" {
				inRaw = true
			} else if token.name == "endraw" {
				inRaw = false
			}
		}
		if !inRaw && token.trimRight && i+1 < len(tokens) {
			trimHTMLRight(tokens[i+1])
		}
	}
}

func unitAt(input []uint16, i int) int {
	if i < 0 || i >= len(input) {
		return -1
	}
	return int(input[i])
}

// trimHTMLLeft trims the text before a tag that trims its left (greedy: every blank).
func trimHTMLLeft(token *topToken) {
	if token.kind != kindHTML {
		return
	}
	for charType(unitAt(token.input, token.end-1-token.htmlTrimRight))&typeBlank != 0 {
		token.htmlTrimRight++
	}
}

func trimHTMLRight(token *topToken) {
	if token.kind != kindHTML {
		return
	}
	for charType(unitAt(token.input, token.begin+token.htmlTrimLeft))&typeBlank != 0 {
		token.htmlTrimLeft++
	}
	if unitAt(token.input, token.begin+token.htmlTrimLeft) == '\n' {
		token.htmlTrimLeft++
	}
}
