package profilehandler

import "strings"

// The YAML document model VerifiedDefinition edits and prints is the `yaml` package's (version 2.8): its
// lexer, its parser into source tokens, its composer into nodes with their comments and blank lines, and its
// printer. They are ported here as the `yaml` package runs them, for the front matter of a valid definition
// (text without carriage returns other than inside line ends). Positions count bytes, which only matter
// relative to each other.

// The lexer's control lexemes.
const (
	lexDocument = "\x02" // a document starts with the next lexeme
	lexFlowEnd  = "\x18" // a flow collection ended unexpectedly
	lexScalar   = "\x1f" // the next lexeme is a scalar
	lexBOM      = "\uFEFF"
)

type lexState int

const (
	lexNone lexState = iota
	lexStream
	lexLineStart
	lexBlockStart
	lexDoc
	lexFlow
	lexQuoted
	lexBlock
	lexPlain
)

// yamlLexer splits a source into the lexemes the parser reads; the whole source is at hand.
type yamlLexer struct {
	buffer            string
	pos               int
	blockScalarIndent int
	blockScalarKeep   bool
	flowKey           bool
	flowLevel         int
	indentNext        int
	indentValue       int
	out               []string
}

func lexYAML(source string) []string {
	l := &yamlLexer{buffer: source, blockScalarIndent: -1}
	next := lexStream
	for next != lexNone && l.pos < len(l.buffer) {
		next = l.parseNext(next)
	}
	return l.out
}

// at is the byte at i, or -1 past the end (JavaScript's undefined).
func (l *yamlLexer) at(i int) int {
	if i < 0 || i >= len(l.buffer) {
		return -1
	}
	return int(l.buffer[i])
}

func (l *yamlLexer) charAt(n int) int { return l.at(l.pos + n) }

func isEmptyChar(ch int) bool {
	return ch == -1 || ch == ' ' || ch == '\n' || ch == '\r' || ch == '\t'
}

func isNotAnchorChar(ch int) bool {
	return ch == -1 || strings.ContainsRune(" ,[]{}\n\r\t", rune(ch))
}

func isFlowIndicator(ch int) bool { return ch != -1 && strings.ContainsRune(",[]{}", rune(ch)) }

func (l *yamlLexer) substr(start, n int) string {
	if start >= len(l.buffer) {
		return ""
	}
	end := min(start+n, len(l.buffer))
	return l.buffer[start:end]
}

func (l *yamlLexer) atLineEnd() bool {
	i := l.pos
	ch := l.at(i)
	for ch == ' ' || ch == '\t' {
		i++
		ch = l.at(i)
	}
	if ch == -1 || ch == '#' || ch == '\n' {
		return true
	}
	if ch == '\r' {
		return l.at(i+1) == '\n'
	}
	return false
}

func (l *yamlLexer) continueScalar(offset int) int {
	ch := l.at(offset)
	if l.indentNext > 0 {
		indent := 0
		for ch == ' ' {
			indent++
			ch = l.at(indent + offset)
		}
		if ch == '\r' {
			if l.at(indent+offset+1) == '\n' {
				return offset + indent + 1
			}
		}
		if ch == '\n' || indent >= l.indentNext {
			return offset + indent
		}
		return -1
	}
	if ch == '-' || ch == '.' {
		dt := l.substr(offset, 3)
		if (dt == "---" || dt == "...") && isEmptyChar(l.at(offset+3)) {
			return -1
		}
	}
	return offset
}

func (l *yamlLexer) getLine() string {
	end := strings.IndexByte(l.buffer[l.pos:], '\n')
	if end == -1 {
		return l.buffer[l.pos:]
	}
	end += l.pos
	if end > 0 && l.buffer[end-1] == '\r' {
		end--
	}
	if end < l.pos {
		// JavaScript's substring swaps its bounds.
		return l.buffer[end:l.pos]
	}
	return l.buffer[l.pos:end]
}

func (l *yamlLexer) parseNext(next lexState) lexState {
	switch next {
	case lexStream:
		return l.parseStream()
	case lexLineStart:
		return l.parseLineStart()
	case lexBlockStart:
		return l.parseBlockStart()
	case lexDoc:
		return l.parseDocument()
	case lexFlow:
		return l.parseFlowCollection()
	case lexQuoted:
		return l.parseQuotedScalar()
	case lexBlock:
		return l.parseBlockScalar()
	case lexPlain:
		return l.parsePlainScalar()
	}
	return lexNone
}

func (l *yamlLexer) parseStream() lexState {
	line := l.getLine()
	if strings.HasPrefix(line, lexBOM) {
		l.pushCount(len(lexBOM))
		line = line[len(lexBOM):]
	}
	if strings.HasPrefix(line, "%") {
		dirEnd := len(line)
		cs := strings.IndexByte(line, '#')
		for cs != -1 {
			ch := byte(0)
			if cs > 0 {
				ch = line[cs-1]
			}
			if ch == ' ' || ch == '\t' {
				dirEnd = cs - 1
				break
			}
			next := strings.IndexByte(line[cs+1:], '#')
			if next == -1 {
				cs = -1
			} else {
				cs += 1 + next
			}
		}
		for dirEnd > 0 && (line[dirEnd-1] == ' ' || line[dirEnd-1] == '\t') {
			dirEnd--
		}
		n := l.pushCount(dirEnd) + l.pushSpaces(true)
		l.pushCount(len(line) - n)
		l.pushNewline()
		return lexStream
	}
	if l.atLineEnd() {
		sp := l.pushSpaces(true)
		l.pushCount(len(line) - sp)
		l.pushNewline()
		return lexStream
	}
	l.out = append(l.out, lexDocument)
	return l.parseLineStart()
}

func (l *yamlLexer) parseLineStart() lexState {
	ch := l.charAt(0)
	if ch == '-' || ch == '.' {
		s := l.substr(l.pos, 3)
		if (s == "---" || s == "...") && isEmptyChar(l.charAt(3)) {
			l.pushCount(3)
			l.indentValue = 0
			l.indentNext = 0
			if s == "---" {
				return lexDoc
			}
			return lexStream
		}
	}
	l.indentValue = l.pushSpaces(false)
	if l.indentNext > l.indentValue && !isEmptyChar(l.charAt(1)) {
		l.indentNext = l.indentValue
	}
	return l.parseBlockStart()
}

func (l *yamlLexer) parseBlockStart() lexState {
	ch0, ch1 := l.charAt(0), l.charAt(1)
	if (ch0 == '-' || ch0 == '?' || ch0 == ':') && isEmptyChar(ch1) {
		n := l.pushCount(1) + l.pushSpaces(true)
		l.indentNext = l.indentValue + 1
		l.indentValue += n
		return l.parseBlockStart()
	}
	return lexDoc
}

func lineAt(line string, n int) int {
	if n < 0 || n >= len(line) {
		return -1
	}
	return int(line[n])
}

func (l *yamlLexer) parseDocument() lexState {
	l.pushSpaces(true)
	line := l.getLine()
	n := l.pushIndicators()
	switch lineAt(line, n) {
	case '#':
		l.pushCount(len(line) - n)
		fallthrough
	case -1:
		l.pushNewline()
		return l.parseLineStart()
	case '{', '[':
		l.pushCount(1)
		l.flowKey = false
		l.flowLevel = 1
		return lexFlow
	case '}', ']':
		l.pushCount(1)
		return lexDoc
	case '*':
		l.pushUntil(isNotAnchorChar)
		return lexDoc
	case '"', '\'':
		return l.parseQuotedScalar()
	case '|', '>':
		n += l.parseBlockScalarHeader()
		n += l.pushSpaces(true)
		l.pushCount(len(line) - n)
		l.pushNewline()
		return l.parseBlockScalar()
	}
	return l.parsePlainScalar()
}

func (l *yamlLexer) parseFlowCollection() lexState {
	indent := -1
	for {
		nl := l.pushNewline()
		sp := 0
		if nl > 0 {
			sp = l.pushSpaces(false)
			l.indentValue = sp
			indent = sp
		}
		sp += l.pushSpaces(true)
		if nl+sp == 0 {
			break
		}
	}
	line := l.getLine()
	if (indent != -1 && indent < l.indentNext && lineAt(line, 0) != '#') ||
		(indent == 0 && (strings.HasPrefix(line, "---") || strings.HasPrefix(line, "...")) && isEmptyChar(lineAt(line, 3))) {
		atFlowEndMarker := indent == l.indentNext-1 && l.flowLevel == 1 && (lineAt(line, 0) == ']' || lineAt(line, 0) == '}')
		if !atFlowEndMarker {
			l.flowLevel = 0
			l.out = append(l.out, lexFlowEnd)
			return l.parseLineStart()
		}
	}
	n := 0
	for lineAt(line, n) == ',' {
		n += l.pushCount(1)
		n += l.pushSpaces(true)
		l.flowKey = false
	}
	n += l.pushIndicators()
	switch lineAt(line, n) {
	case -1:
		return lexFlow
	case '#':
		l.pushCount(len(line) - n)
		return lexFlow
	case '{', '[':
		l.pushCount(1)
		l.flowKey = false
		l.flowLevel++
		return lexFlow
	case '}', ']':
		l.pushCount(1)
		l.flowKey = true
		l.flowLevel--
		if l.flowLevel != 0 {
			return lexFlow
		}
		return lexDoc
	case '*':
		l.pushUntil(isNotAnchorChar)
		return lexFlow
	case '"', '\'':
		l.flowKey = true
		return l.parseQuotedScalar()
	case ':':
		next := l.charAt(1)
		if l.flowKey || isEmptyChar(next) || next == ',' {
			l.flowKey = false
			l.pushCount(1)
			l.pushSpaces(true)
			return lexFlow
		}
	}
	l.flowKey = false
	return l.parsePlainScalar()
}

func (l *yamlLexer) indexFrom(b byte, from int) int {
	if from >= len(l.buffer) {
		return -1
	}
	if from < 0 {
		from = 0
	}
	i := strings.IndexByte(l.buffer[from:], b)
	if i == -1 {
		return -1
	}
	return from + i
}

func (l *yamlLexer) parseQuotedScalar() lexState {
	quote := l.buffer[l.pos]
	end := l.indexFrom(quote, l.pos+1)
	if quote == '\'' {
		for end != -1 && l.at(end+1) == '\'' {
			end = l.indexFrom('\'', end+2)
		}
	} else {
		for end != -1 {
			n := 0
			for l.at(end-1-n) == '\\' {
				n++
			}
			if n%2 == 0 {
				break
			}
			end = l.indexFrom('"', end+1)
		}
	}
	// substring(0, -1) is empty.
	qb := ""
	if end != -1 {
		qb = l.buffer[:end]
	}
	index := func(from int) int {
		if from >= len(qb) {
			return -1
		}
		i := strings.IndexByte(qb[from:], '\n')
		if i == -1 {
			return -1
		}
		return from + i
	}
	nl := index(l.pos)
	if nl != -1 {
		for nl != -1 {
			cs := l.continueScalar(nl + 1)
			if cs == -1 {
				break
			}
			nl = index(cs)
		}
		if nl != -1 {
			if nl > 0 && qb[nl-1] == '\r' {
				end = nl - 2
			} else {
				end = nl - 1
			}
		}
	}
	if end == -1 {
		end = len(l.buffer)
	}
	l.pushToIndex(end+1, false)
	if l.flowLevel != 0 {
		return lexFlow
	}
	return lexDoc
}

func (l *yamlLexer) parseBlockScalarHeader() int {
	l.blockScalarIndent = -1
	l.blockScalarKeep = false
	i := l.pos
	for {
		i++
		ch := l.at(i)
		if ch == '+' {
			l.blockScalarKeep = true
		} else if ch > '0' && ch <= '9' {
			l.blockScalarIndent = ch - '0' - 1
		} else if ch != '-' {
			break
		}
	}
	return l.pushUntil(func(ch int) bool { return isEmptyChar(ch) || ch == '#' })
}

func (l *yamlLexer) parseBlockScalar() lexState {
	nl := l.pos - 1
	indent := 0
	var ch int
loop:
	for i := l.pos; ; i++ {
		ch = l.at(i)
		if ch == -1 {
			break
		}
		switch ch {
		case ' ':
			indent++
		case '\n':
			nl = i
			indent = 0
		case '\r':
			if l.at(i+1) == '\n' {
				break
			}
			break loop
		default:
			break loop
		}
	}
	if indent >= l.indentNext {
		if l.blockScalarIndent == -1 {
			l.indentNext = indent
		} else {
			base := l.indentNext
			if base == 0 {
				base = 1
			}
			l.indentNext = l.blockScalarIndent + base
		}
		for {
			cs := l.continueScalar(nl + 1)
			if cs == -1 {
				break
			}
			nl = l.indexFrom('\n', cs)
			if nl == -1 {
				break
			}
		}
		if nl == -1 {
			nl = len(l.buffer)
		}
	}
	i := nl + 1
	ch = l.at(i)
	for ch == ' ' {
		i++
		ch = l.at(i)
	}
	if ch == '\t' {
		for ch == '\t' || ch == ' ' || ch == '\r' || ch == '\n' {
			i++
			ch = l.at(i)
		}
		nl = i - 1
	} else if !l.blockScalarKeep {
		for {
			i := nl - 1
			ch := l.at(i)
			if ch == '\r' {
				i--
				ch = l.at(i)
			}
			lastChar := i
			for ch == ' ' {
				i--
				ch = l.at(i)
			}
			if ch == '\n' && i >= l.pos && i+1+indent > lastChar {
				nl = i
			} else {
				break
			}
		}
	}
	l.out = append(l.out, lexScalar)
	l.pushToIndex(nl+1, true)
	return l.parseLineStart()
}

func (l *yamlLexer) parsePlainScalar() lexState {
	inFlow := l.flowLevel > 0
	end := l.pos - 1
	i := l.pos - 1
	var ch int
	for {
		i++
		ch = l.at(i)
		if ch == -1 {
			break
		}
		if ch == ':' {
			next := l.at(i + 1)
			if isEmptyChar(next) || (inFlow && isFlowIndicator(next)) {
				break
			}
			end = i
		} else if isEmptyChar(ch) {
			next := l.at(i + 1)
			if ch == '\r' {
				if next == '\n' {
					i++
					ch = '\n'
					next = l.at(i + 1)
				} else {
					end = i
				}
			}
			if next == '#' || (inFlow && isFlowIndicator(next)) {
				break
			}
			if ch == '\n' {
				cs := l.continueScalar(i + 1)
				if cs == -1 {
					break
				}
				i = max(i, cs-2)
			}
		} else {
			if inFlow && isFlowIndicator(ch) {
				break
			}
			end = i
		}
	}
	l.out = append(l.out, lexScalar)
	l.pushToIndex(end+1, true)
	if inFlow {
		return lexFlow
	}
	return lexDoc
}

func (l *yamlLexer) pushCount(n int) int {
	if n > 0 {
		l.out = append(l.out, l.substr(l.pos, n))
		l.pos += n
		return n
	}
	return 0
}

func (l *yamlLexer) pushToIndex(i int, allowEmpty bool) int {
	i = min(i, len(l.buffer))
	if i > l.pos {
		s := l.buffer[l.pos:i]
		l.out = append(l.out, s)
		l.pos += len(s)
		return len(s)
	}
	if allowEmpty {
		l.out = append(l.out, "")
	}
	return 0
}

func (l *yamlLexer) pushIndicators() int {
	switch l.charAt(0) {
	case '!':
		return l.pushTag() + l.pushSpaces(true) + l.pushIndicators()
	case '&':
		return l.pushUntil(isNotAnchorChar) + l.pushSpaces(true) + l.pushIndicators()
	case '-', '?', ':':
		inFlow := l.flowLevel > 0
		ch1 := l.charAt(1)
		if isEmptyChar(ch1) || (inFlow && isFlowIndicator(ch1)) {
			if !inFlow {
				l.indentNext = l.indentValue + 1
			} else if l.flowKey {
				l.flowKey = false
			}
			return l.pushCount(1) + l.pushSpaces(true) + l.pushIndicators()
		}
	}
	return 0
}

const tagChars = "0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz-#;/?:@&=+$_.!~*'()"

func isHex(ch int) bool {
	return (ch >= '0' && ch <= '9') || (ch >= 'a' && ch <= 'f') || (ch >= 'A' && ch <= 'F')
}

func (l *yamlLexer) pushTag() int {
	if l.charAt(1) == '<' {
		i := l.pos + 2
		ch := l.at(i)
		for !isEmptyChar(ch) && ch != '>' {
			i++
			ch = l.at(i)
		}
		if ch == '>' {
			i++
		}
		return l.pushToIndex(i, false)
	}
	i := l.pos + 1
	ch := l.at(i)
	for ch != -1 {
		if strings.ContainsRune(tagChars, rune(ch)) {
			i++
			ch = l.at(i)
		} else if ch == '%' && isHex(l.at(i+1)) && isHex(l.at(i+2)) {
			i += 3
			ch = l.at(i)
		} else {
			break
		}
	}
	return l.pushToIndex(i, false)
}

func (l *yamlLexer) pushNewline() int {
	ch := l.at(l.pos)
	if ch == '\n' {
		return l.pushCount(1)
	}
	if ch == '\r' && l.charAt(1) == '\n' {
		return l.pushCount(2)
	}
	return 0
}

func (l *yamlLexer) pushSpaces(allowTabs bool) int {
	i := l.pos
	for {
		ch := l.at(i)
		if ch == ' ' || (allowTabs && ch == '\t') {
			i++
			continue
		}
		break
	}
	n := i - l.pos
	if n > 0 {
		l.out = append(l.out, l.buffer[l.pos:i])
		l.pos = i
	}
	return n
}

func (l *yamlLexer) pushUntil(test func(ch int) bool) int {
	i := l.pos
	for !test(l.at(i)) {
		i++
	}
	return l.pushToIndex(i, false)
}
