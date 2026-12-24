package profilehandler

import (
	"math"
	"math/big"
	"regexp"
	"strconv"
	"strings"
	"unicode/utf8"

	"github.com/haandol/milo/server/internal/jsjson"
)

// The `yaml` package's printer, as document.toString({ lineWidth: 0 }) runs it: no line is folded.

type printContext struct {
	indent           string
	inFlow           bool
	implicitKey      bool
	allNullValues    bool
	forceBlockIndent bool
	actualString     bool
}

const indentStep = "  "

func stringifyDocument(doc *yamlDocument) string {
	var lines []string
	ctx := printContext{}
	if doc.commentBefore != "" {
		lines = append(lines, indentComment(commentString(doc.commentBefore), ""), "")
	}
	chompKeep := false
	contentComment := ""
	contents := doc.contents
	if contents.commentBefore != "" {
		lines = append(lines, indentComment(commentString(contents.commentBefore), ""))
	}
	ctx.forceBlockIndent = doc.comment != ""
	contentComment = contents.comment
	var onChompKeep func()
	if contentComment == "" {
		onChompKeep = func() { chompKeep = true }
	}
	body := stringifyNode(contents, ctx, func() { contentComment = "" }, onChompKeep)
	if contentComment != "" {
		body += lineComment(body, "", commentString(contentComment))
	}
	lines = append(lines, body)
	dc := doc.comment
	if dc != "" && chompKeep {
		dc = strings.TrimLeft(dc, "\n")
	}
	if dc != "" {
		if (!chompKeep || contentComment != "") && lines[len(lines)-1] != "" {
			lines = append(lines, "")
		}
		lines = append(lines, indentComment(commentString(dc), ""))
	}
	return strings.Join(lines, "\n") + "\n"
}

func call(f func()) {
	if f != nil {
		f()
	}
}

func stringifyNode(node *yamlNode, ctx printContext, onComment, onChompKeep func()) string {
	switch node.kind {
	case mapNode:
		if !ctx.allNullValues && node.allNullValues() {
			ctx.allNullValues = true
		}
		items := make([]any, len(node.pairs))
		for i, pair := range node.pairs {
			items[i] = pair
		}
		return stringifyCollection(node, items, ctx, "", "{", "}", ctx.indent, onComment, onChompKeep)
	case seqNode:
		items := make([]any, len(node.items))
		for i, item := range node.items {
			items[i] = item
		}
		return stringifyCollection(node, items, ctx, "- ", "[", "]", ctx.indent+"  ", onComment, onChompKeep)
	}
	switch value := node.value.(type) {
	case nil:
		if node.hasSource && nullTest.MatchString(node.source) {
			return node.source
		}
		return "null"
	case bool:
		if node.hasSource && boolTest.MatchString(node.source) {
			if value == (node.source[0] == 't' || node.source[0] == 'T') {
				return node.source
			}
		}
		if value {
			return "true"
		}
		return "false"
	case float64:
		return stringifyNumberNode(node, value)
	}
	ctx.actualString = true
	return stringifyString(node, ctx, onComment, onChompKeep)
}

func (n *yamlNode) allNullValues() bool {
	for _, pair := range n.pairs {
		if pair.value != nil {
			return false
		}
	}
	return true
}

func stringifyNumberNode(node *yamlNode, value float64) string {
	integer := value == math.Trunc(value) && !math.IsInf(value, 0)
	switch {
	case node.format == "OCT" && integer && value >= 0:
		return "0o" + integerText(value, 8)
	case node.format == "HEX" && integer && value >= 0:
		return "0x" + integerText(value, 16)
	case node.format == "EXP":
		if math.IsInf(value, 0) || math.IsNaN(value) {
			return stringifyNumber(node, value)
		}
		return toExponential(value)
	}
	return stringifyNumber(node, value)
}

// integerText is Number.prototype.toString(radix) of an integer.
func integerText(value float64, radix int) string {
	n, _ := new(big.Float).SetFloat64(value).Int(nil)
	return n.Text(radix)
}

// toExponential is Number.prototype.toExponential() of a finite number.
func toExponential(value float64) string {
	text := strconv.FormatFloat(value, 'e', -1, 64)
	mantissa, exponent, _ := strings.Cut(text, "e")
	sign := exponent[0]
	digits := strings.TrimLeft(exponent[1:], "0")
	if digits == "" {
		digits = "0"
	}
	return mantissa + "e" + string(sign) + digits
}

func stringifyNumber(node *yamlNode, value float64) string {
	switch {
	case math.IsNaN(value):
		return ".nan"
	case math.IsInf(value, -1):
		return "-.inf"
	case math.IsInf(value, 1):
		return ".inf"
	}
	n := jsjson.FormatNumber(value)
	if value == 0 && math.Signbit(value) {
		n = "-0"
	}
	if node.format == "" && node.minFractionDigits > 0 && n != "" && n[0] >= '0' && n[0] <= '9' {
		i := strings.IndexByte(n, '.')
		if i < 0 {
			i = len(n)
			n += "."
		}
		for d := node.minFractionDigits - (len(n) - i - 1); d > 0; d-- {
			n += "0"
		}
	}
	return n
}

func stringifyCollection(node *yamlNode, items []any, ctx printContext, blockItemPrefix, start, end, itemIndent string,
	onComment, onChompKeep func()) string {
	if ctx.inFlow || node.flow {
		return stringifyFlowCollection(items, ctx, start, end, itemIndent)
	}
	itemCtx := ctx
	itemCtx.indent = itemIndent
	chompKeep := false
	var lines []string
	for _, item := range items {
		comment := ""
		switch item := item.(type) {
		case *yamlNode:
			if !chompKeep && item.spaceBefore {
				lines = append(lines, "")
			}
			lines = addCommentBefore(ctx, lines, item.commentBefore, chompKeep)
			comment = item.comment
		case *yamlPair:
			if !chompKeep && item.key.spaceBefore {
				lines = append(lines, "")
			}
			lines = addCommentBefore(ctx, lines, item.key.commentBefore, chompKeep)
		}
		chompKeep = false
		str := stringifyItem(item, itemCtx, func() { comment = "" }, func() { chompKeep = true })
		if comment != "" {
			str += lineComment(str, itemIndent, commentString(comment))
		}
		if chompKeep && comment != "" {
			chompKeep = false
		}
		lines = append(lines, blockItemPrefix+str)
	}
	var str string
	if len(lines) == 0 {
		str = start + end
	} else {
		str = lines[0]
		for _, line := range lines[1:] {
			if line != "" {
				str += "\n" + ctx.indent + line
			} else {
				str += "\n"
			}
		}
	}
	if node.comment != "" {
		str += "\n" + indentComment(commentString(node.comment), ctx.indent)
		call(onComment)
	} else if chompKeep {
		call(onChompKeep)
	}
	return str
}

func stringifyItem(item any, ctx printContext, onComment, onChompKeep func()) string {
	if pair, ok := item.(*yamlPair); ok {
		return stringifyPair(pair, ctx, onComment, onChompKeep)
	}
	return stringifyNode(item.(*yamlNode), ctx, onComment, onChompKeep)
}

func stringifyFlowCollection(items []any, ctx printContext, start, end, itemIndent string) string {
	itemIndent += indentStep
	itemCtx := ctx
	itemCtx.indent = itemIndent
	itemCtx.inFlow = true
	reqNewline := false
	linesAtValue := 0
	var lines []string
	for i, item := range items {
		comment := ""
		switch item := item.(type) {
		case *yamlNode:
			if item.spaceBefore {
				lines = append(lines, "")
			}
			lines = addCommentBefore(ctx, lines, item.commentBefore, false)
			comment = item.comment
		case *yamlPair:
			ik := item.key
			if ik.spaceBefore {
				lines = append(lines, "")
			}
			lines = addCommentBefore(ctx, lines, ik.commentBefore, false)
			if ik.comment != "" {
				reqNewline = true
			}
			if iv := item.value; iv != nil {
				if iv.comment != "" {
					comment = iv.comment
				}
				if iv.commentBefore != "" {
					reqNewline = true
				}
			} else if ik.comment != "" {
				comment = ik.comment
			}
		}
		if comment != "" {
			reqNewline = true
		}
		str := stringifyItem(item, itemCtx, func() { comment = "" }, nil)
		reqNewline = reqNewline || len(lines) > linesAtValue || strings.Contains(str, "\n")
		if i < len(items)-1 {
			str += ","
		}
		if comment != "" {
			str += lineComment(str, itemIndent, commentString(comment))
		}
		lines = append(lines, str)
		linesAtValue = len(lines)
	}
	if len(lines) == 0 {
		return start + end
	}
	if reqNewline {
		str := start
		for _, line := range lines {
			if line != "" {
				str += "\n" + indentStep + ctx.indent + line
			} else {
				str += "\n"
			}
		}
		return str + "\n" + ctx.indent + end
	}
	return start + " " + strings.Join(lines, " ") + " " + end
}

func addCommentBefore(ctx printContext, lines []string, comment string, chompKeep bool) []string {
	if comment != "" && chompKeep {
		comment = strings.TrimLeft(comment, "\n")
	}
	if comment != "" {
		lines = append(lines, trimStart(indentComment(commentString(comment), ctx.indent)))
	}
	return lines
}

// trimStart is String#trimStart.
func trimStart(s string) string {
	trimmed := jsjson.Trim(s + "x")
	return trimmed[:len(trimmed)-1]
}

func stringifyPair(pair *yamlPair, ctx printContext, onComment, onChompKeep func()) string {
	key, value := pair.key, pair.value
	allNullValues, indent := ctx.allNullValues, ctx.indent
	keyComment := key.comment
	explicitKey := (keyComment != "" && value == nil && !ctx.inFlow) || key.kind != scalarNode ||
		key.style == styleBlockFolded || key.style == styleBlockLiteral
	ctx.allNullValues = false
	ctx.implicitKey = !explicitKey && !allNullValues
	ctx.indent = indent + indentStep
	keyCommentDone := false
	chompKeep := false
	str := stringifyNode(key, ctx, func() { keyCommentDone = true }, func() { chompKeep = true })
	if !explicitKey && !ctx.inFlow && jsjson.Length(str) > 1024 {
		explicitKey = true
	}
	if ctx.inFlow {
		if allNullValues || value == nil {
			if keyCommentDone {
				call(onComment)
			}
			switch {
			case str == "":
				return "?"
			case explicitKey:
				return "? " + str
			}
			return str
		}
	} else if allNullValues || (value == nil && explicitKey) {
		str = "? " + str
		if keyComment != "" && !keyCommentDone {
			str += lineComment(str, ctx.indent, commentString(keyComment))
		} else if chompKeep {
			call(onChompKeep)
		}
		return str
	}
	if keyCommentDone {
		keyComment = ""
	}
	if explicitKey {
		if keyComment != "" {
			str += lineComment(str, ctx.indent, commentString(keyComment))
		}
		str = "? " + str + "\n" + indent + ":"
	} else {
		str += ":"
		if keyComment != "" {
			str += lineComment(str, ctx.indent, commentString(keyComment))
		}
	}
	vsb, vcb, valueComment := false, "", ""
	if value != nil {
		vsb, vcb, valueComment = value.spaceBefore, value.commentBefore, value.comment
	}
	ctx.implicitKey = false
	chompKeep = false
	valueCommentDone := false
	valueStr := "null"
	if value != nil {
		valueStr = stringifyNode(value, ctx, func() { valueCommentDone = true }, func() { chompKeep = true })
	}
	ws := " "
	switch {
	case keyComment != "" || vsb || vcb != "":
		ws = ""
		if vsb {
			ws = "\n"
		}
		if vcb != "" {
			ws += "\n" + indentComment(commentString(vcb), ctx.indent)
		}
		if valueStr == "" && !ctx.inFlow {
			if ws == "\n" && valueComment != "" {
				ws = "\n\n"
			}
		} else {
			ws += "\n" + ctx.indent
		}
	case !explicitKey && value != nil && value.kind != scalarNode:
		hasNewline := strings.Contains(valueStr, "\n")
		flow := ctx.inFlow || value.flow || value.length() == 0
		if hasNewline || !flow {
			ws = "\n" + ctx.indent
		}
	case valueStr == "" || valueStr[0] == '\n':
		ws = ""
	}
	str += ws + valueStr
	switch {
	case ctx.inFlow:
		if valueCommentDone {
			call(onComment)
		}
	case valueComment != "" && !valueCommentDone:
		str += lineComment(str, ctx.indent, commentString(valueComment))
	case chompKeep:
		call(onChompKeep)
	}
	return str
}

// lineStarts are the offsets where a JavaScript multiline expression's ^ matches: the start and after each line
// terminator.
func lineStarts(s string) []int {
	starts := []int{0}
	for i := 0; i < len(s); {
		r, size := utf8.DecodeRuneInString(s[i:])
		i += size
		if r == '\n' || r == '\r' || r == 0x2028 || r == 0x2029 {
			starts = append(starts, i)
		}
	}
	return starts
}

// lineEnd is where the line starting at start ends (a JavaScript multiline $).
func lineEnd(s string, start int) int {
	for i := start; i < len(s); {
		r, size := utf8.DecodeRuneInString(s[i:])
		if r == '\n' || r == '\r' || r == 0x2028 || r == 0x2029 {
			return i
		}
		i += size
	}
	return len(s)
}

// commentString is the `yaml` package's comment printer: str.replace(/^(?!$)(?: $)?/gm, '#').
func commentString(s string) string {
	var b strings.Builder
	last := 0
	for _, start := range lineStarts(s) {
		end := lineEnd(s, start)
		if end == start {
			continue
		}
		b.WriteString(s[last:start])
		b.WriteByte('#')
		last = start
		if s[start:end] == " " {
			last = end
		}
	}
	b.WriteString(s[last:])
	return b.String()
}

var onlyNewlines = regexp.MustCompile(`^\n+$`)

// indentComment is comment.replace(/^(?! *$)/gm, indent), or a run of line breaks less one.
func indentComment(comment, indent string) string {
	if onlyNewlines.MatchString(comment) {
		return comment[1:]
	}
	if indent == "" {
		return comment
	}
	var b strings.Builder
	last := 0
	for _, start := range lineStarts(comment) {
		end := lineEnd(comment, start)
		if strings.Trim(comment[start:end], " ") == "" {
			continue
		}
		b.WriteString(comment[last:start])
		b.WriteString(indent)
		last = start
	}
	b.WriteString(comment[last:])
	return b.String()
}

func lineComment(str, indent, comment string) string {
	switch {
	case strings.HasSuffix(str, "\n"):
		return indentComment(comment, indent)
	case strings.Contains(comment, "\n"):
		return "\n" + indentComment(comment, indent)
	case strings.HasSuffix(str, " "):
		return comment
	}
	return " " + comment
}

// containsDocumentMarker is /^(%|---|\.\.\.)/m.
func containsDocumentMarker(s string) bool {
	for _, start := range lineStarts(s) {
		rest := s[start:]
		if strings.HasPrefix(rest, "%") || strings.HasPrefix(rest, "---") || strings.HasPrefix(rest, "...") {
			return true
		}
	}
	return false
}

// needsDoubleQuotes is /[\x00-\x08\x0b-\x1f\x7f-\x9f\u{D800}-\u{DFFF}]/u: a control character or a lone
// surrogate, which only double quotes can write.
func needsDoubleQuotes(s string) bool {
	for i := 0; i < len(s); i++ {
		c := s[i]
		switch {
		case c <= 0x08 || (c >= 0x0b && c <= 0x1f) || c == 0x7f:
			return true
		case c == 0xC2 && i+1 < len(s) && s[i+1] >= 0x80 && s[i+1] <= 0x9f:
			return true
		case c == 0xED && i+1 < len(s) && s[i+1] >= 0xA0 && s[i+1] <= 0xBF:
			return true
		}
	}
	return false
}

func stringifyString(node *yamlNode, ctx printContext, onComment, onChompKeep func()) string {
	value := node.value.(string)
	style := node.style
	if style != styleQuoteDouble && needsDoubleQuotes(value) {
		style = styleQuoteDouble
	}
	switch style {
	case styleBlockFolded, styleBlockLiteral:
		if ctx.implicitKey || ctx.inFlow {
			return quotedString(value, ctx)
		}
		return blockString(node.comment, style, value, ctx, onComment, onChompKeep)
	case styleQuoteDouble:
		return doubleQuotedString(value, ctx)
	case styleQuoteSingle:
		return singleQuotedString(value, ctx)
	}
	return plainString(node, value, ctx, onComment, onChompKeep)
}

func doubleQuotedString(value string, ctx printContext) string {
	json := string(jsjson.AppendQuote(nil, value))
	indent := ctx.indent
	if indent == "" && containsDocumentMarker(value) {
		indent = "  "
	}
	at := func(i int) byte {
		if i < len(json) {
			return json[i]
		}
		return 0
	}
	var str strings.Builder
	start := 0
	for i := 0; i < len(json); i++ {
		ch := json[i]
		if ch == ' ' && at(i+1) == '\\' && at(i+2) == 'n' {
			str.WriteString(json[start:i] + "\\ ")
			i++
			start = i
			ch = '\\'
		}
		if ch != '\\' {
			continue
		}
		switch at(i + 1) {
		case 'u':
			str.WriteString(json[start:i])
			code := json[i+2 : i+6]
			switch code {
			case "0000":
				str.WriteString("\\0")
			case "0007":
				str.WriteString("\\a")
			case "000b":
				str.WriteString("\\v")
			case "001b":
				str.WriteString("\\e")
			case "0085":
				str.WriteString("\\N")
			case "00a0":
				str.WriteString("\\_")
			case "2028":
				str.WriteString("\\L")
			case "2029":
				str.WriteString("\\P")
			default:
				if strings.HasPrefix(code, "00") {
					str.WriteString("\\x" + code[2:])
				} else {
					str.WriteString(json[i : i+6])
				}
			}
			i += 5
			start = i + 1
		case 'n':
			if ctx.implicitKey || at(i+2) == '"' || jsjson.Length(json) < 40 {
				i++
			} else {
				str.WriteString(json[start:i] + "\n\n")
				for at(i+2) == '\\' && at(i+3) == 'n' && at(i+4) != '"' {
					str.WriteString("\n")
					i += 2
				}
				str.WriteString(indent)
				if at(i+2) == ' ' {
					str.WriteString("\\")
				}
				i++
				start = i + 1
			}
		default:
			i++
		}
	}
	if start == 0 {
		return json
	}
	return str.String() + json[start:]
}

var spaceAroundNewline = regexp.MustCompile(`[ \t]\n|\n[ \t]`)

func singleQuotedString(value string, ctx printContext) string {
	if (ctx.implicitKey && strings.Contains(value, "\n")) || spaceAroundNewline.MatchString(value) {
		return doubleQuotedString(value, ctx)
	}
	indent := ctx.indent
	if indent == "" && containsDocumentMarker(value) {
		indent = "  "
	}
	escaped := strings.ReplaceAll(value, "'", "''")
	return "'" + afterNewlineRuns(escaped, "\n"+indent) + "'"
}

// afterNewlineRuns is s.replace(/\n+/g, `$&${suffix}`).
func afterNewlineRuns(s, suffix string) string {
	var b strings.Builder
	for i := 0; i < len(s); i++ {
		b.WriteByte(s[i])
		if s[i] == '\n' && (i+1 == len(s) || s[i+1] != '\n') {
			b.WriteString(suffix)
		}
	}
	return b.String()
}

func quotedString(value string, ctx printContext) string {
	hasDouble := strings.Contains(value, "\"")
	hasSingle := strings.Contains(value, "'")
	if hasDouble && !hasSingle {
		return singleQuotedString(value, ctx)
	}
	return doubleQuotedString(value, ctx)
}

var trailingSpaceLine = regexp.MustCompile(`\n[\t ]+$`)

func blockString(comment, style, value string, ctx printContext, onComment, onChompKeep func()) string {
	if trailingSpaceLine.MatchString(value) {
		return quotedString(value, ctx)
	}
	indent := ctx.indent
	if indent == "" && (ctx.forceBlockIndent || containsDocumentMarker(value)) {
		indent = "  "
	}
	literal := style != styleBlockFolded
	if value == "" {
		if literal {
			return "|\n"
		}
		return ">\n"
	}
	endStart := len(value)
	for endStart > 0 {
		ch := value[endStart-1]
		if ch != '\n' && ch != '\t' && ch != ' ' {
			break
		}
		endStart--
	}
	end := value[endStart:]
	chomp := ""
	endNlPos := strings.IndexByte(end, '\n')
	switch {
	case endNlPos == -1:
		chomp = "-"
	case value == end || endNlPos != len(end)-1:
		chomp = "+"
		call(onChompKeep)
	}
	if end != "" {
		value = value[:len(value)-len(end)]
		end = strings.TrimSuffix(end, "\n")
		end = indentInnerNewlineRuns(end, indent)
	}
	startWithSpace := false
	startNlPos := -1
	startEnd := 0
	for ; startEnd < len(value); startEnd++ {
		ch := value[startEnd]
		if ch == ' ' {
			startWithSpace = true
		} else if ch == '\n' {
			startNlPos = startEnd
		} else {
			break
		}
	}
	start := value[:startNlPos+1]
	if start != "" {
		value = value[len(start):]
		start = afterNewlineRuns(start, indent)
	}
	header := chomp
	if startWithSpace {
		if indent != "" {
			header = "2" + chomp
		} else {
			header = "1" + chomp
		}
	}
	if comment != "" {
		header += " " + commentString(joinCommentLines(comment))
		call(onComment)
	}
	if !literal {
		folded := newlineRunsDoubled(value)
		folded = keepMoreIndented(folded)
		folded = afterNewlineRuns(folded, indent)
		return ">" + header + "\n" + indent + start + folded + end
	}
	return "|" + header + "\n" + indent + start + afterNewlineRuns(value, indent) + end
}

// indentInnerNewlineRuns is s.replace(/(^|(?<!\n))\n+(?!\n|$)/g, `$&${indent}`): each run of line breaks the
// string does not end with is followed by indent.
func indentInnerNewlineRuns(s, indent string) string {
	var b strings.Builder
	for i := 0; i < len(s); i++ {
		b.WriteByte(s[i])
		if s[i] == '\n' && i+1 < len(s) && s[i+1] != '\n' {
			b.WriteString(indent)
		}
	}
	return b.String()
}

// joinCommentLines is comment.replace(/ ?[\r\n]+/g, ' ').
func joinCommentLines(comment string) string {
	var b strings.Builder
	for i := 0; i < len(comment); {
		j := i
		if comment[j] == ' ' {
			j++
		}
		k := j
		for k < len(comment) && (comment[k] == '\r' || comment[k] == '\n') {
			k++
		}
		if k > j {
			b.WriteByte(' ')
			i = k
			continue
		}
		b.WriteByte(comment[i])
		i++
	}
	return b.String()
}

// newlineRunsDoubled is s.replace(/\n+/g, '\n$&').
func newlineRunsDoubled(s string) string {
	var b strings.Builder
	for i := 0; i < len(s); i++ {
		if s[i] == '\n' && (i == 0 || s[i-1] != '\n') {
			b.WriteByte('\n')
		}
		b.WriteByte(s[i])
	}
	return b.String()
}

func isLineTerminatorAt(s string, i int) (bool, int) {
	r, size := utf8.DecodeRuneInString(s[i:])
	return r == '\n' || r == '\r' || r == 0x2028 || r == 0x2029, size
}

// keepMoreIndented is s.replace(/(?:^|\n)([\t ].*)(?:([\n\t ]*)\n(?![\n\t ]))?/g, '$1$2'): a more-indented
// line loses the line break before it and the last of the breaks after it, so folding keeps it as written.
func keepMoreIndented(s string) string {
	indented := func(i int) bool { return i < len(s) && (s[i] == ' ' || s[i] == '\t') }
	var b strings.Builder
	last := 0
	for i := 0; i < len(s); {
		first := -1
		switch {
		case i == 0 && indented(0):
			first = 0
		case s[i] == '\n' && indented(i+1):
			first = i + 1
		}
		if first == -1 {
			i++
			continue
		}
		end := first
		for end < len(s) {
			if terminator, _ := isLineTerminatorAt(s, end); terminator {
				break
			}
			_, size := utf8.DecodeRuneInString(s[end:])
			end += size
		}
		run := end
		for run < len(s) && (s[run] == '\n' || s[run] == '\t' || s[run] == ' ') {
			run++
		}
		b.WriteString(s[last:i])
		b.WriteString(s[first:end])
		if run > end && s[run-1] == '\n' {
			b.WriteString(s[end : run-1])
			last, i = run, run
		} else {
			last, i = end, end
		}
	}
	b.WriteString(s[last:])
	return b.String()
}

var plainUnsafe = regexp.MustCompile(`^[\n\t ,[\]{}#&*!|>'"%@` + "`" + `]|^[?-]$|^[?-][ \t]|[\n:][ \t]|[ \t]\n|[\n\t ]#|[\n\t :]$`)
var flowIndicators = regexp.MustCompile(`[\[\]{},]`)

func plainString(node *yamlNode, value string, ctx printContext, onComment, onChompKeep func()) string {
	if (ctx.implicitKey && strings.Contains(value, "\n")) || (ctx.inFlow && flowIndicators.MatchString(value)) {
		return quotedString(value, ctx)
	}
	if plainUnsafe.MatchString(value) {
		if ctx.implicitKey || ctx.inFlow || !strings.Contains(value, "\n") {
			return quotedString(value, ctx)
		}
		return blockString(node.comment, node.style, value, ctx, onComment, onChompKeep)
	}
	if !ctx.implicitKey && !ctx.inFlow && node.style != stylePlain && strings.Contains(value, "\n") {
		return blockString(node.comment, node.style, value, ctx, onComment, onChompKeep)
	}
	if containsDocumentMarker(value) {
		if ctx.indent == "" {
			ctx.forceBlockIndent = true
			return blockString(node.comment, node.style, value, ctx, onComment, onChompKeep)
		} else if ctx.implicitKey && ctx.indent == indentStep {
			return quotedString(value, ctx)
		}
	}
	str := afterNewlineRuns(value, "\n"+ctx.indent)
	if ctx.actualString && resolvesAsNonString(str) {
		return quotedString(value, ctx)
	}
	return str
}
