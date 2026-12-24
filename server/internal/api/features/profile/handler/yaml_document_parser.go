package profilehandler

// The `yaml` package's parser: lexemes into source tokens, comments and line breaks kept where its composer
// reads them.

type cstToken struct {
	typ    string
	offset int
	indent int
	source string
	// end is the comments and line breaks after a scalar, flow collection, document or document end; hasEnd
	// tells an empty end from none.
	end    []*cstToken
	hasEnd bool
	// start is a document's opening tokens; open a flow collection's opening bracket.
	start []*cstToken
	open  *cstToken
	value *cstToken
	items []*cstItem
	// props is a block scalar's header and what follows it on its line.
	props []*cstToken
}

type cstItem struct {
	start       []*cstToken
	key         *cstToken
	sep         []*cstToken
	hasSep      bool
	value       *cstToken
	explicitKey bool
}

func tokenType(source string) string {
	switch source {
	case lexBOM:
		return "byte-order-mark"
	case lexDocument:
		return "doc-mode"
	case lexFlowEnd:
		return "flow-error-end"
	case lexScalar:
		return "scalar"
	case "---":
		return "doc-start"
	case "...":
		return "doc-end"
	case "", "\n", "\r\n":
		return "newline"
	case "-":
		return "seq-item-ind"
	case "?":
		return "explicit-key-ind"
	case ":":
		return "map-value-ind"
	case "{":
		return "flow-map-start"
	case "}":
		return "flow-map-end"
	case "[":
		return "flow-seq-start"
	case "]":
		return "flow-seq-end"
	case ",":
		return "comma"
	}
	switch source[0] {
	case ' ', '\t':
		return "space"
	case '#':
		return "comment"
	case '%':
		return "directive-line"
	case '*':
		return "alias"
	case '&':
		return "anchor"
	case '!':
		return "tag"
	case '\'':
		return "single-quoted-scalar"
	case '"':
		return "double-quoted-scalar"
	case '|', '>':
		return "block-scalar-header"
	}
	return ""
}

func includesToken(list []*cstToken, typ string) bool {
	for _, token := range list {
		if token.typ == typ {
			return true
		}
	}
	return false
}

func findNonEmptyIndex(list []*cstToken) int {
	for i, token := range list {
		switch token.typ {
		case "space", "comment", "newline":
		default:
			return i
		}
	}
	return -1
}

func isFlowToken(token *cstToken) bool {
	if token == nil {
		return false
	}
	switch token.typ {
	case "alias", "scalar", "single-quoted-scalar", "double-quoted-scalar", "flow-collection":
		return true
	}
	return false
}

// prevProps is where a parent's last tokens are: the slice is read and cut through the pointer.
func prevProps(parent *cstToken) *[]*cstToken {
	switch parent.typ {
	case "document":
		return &parent.start
	case "block-map":
		it := parent.items[len(parent.items)-1]
		if it.hasSep {
			return &it.sep
		}
		return &it.start
	case "block-seq":
		return &parent.items[len(parent.items)-1].start
	}
	empty := []*cstToken{}
	return &empty
}

// firstKeyStartProps cuts from prev the tokens that start the first key of a new map.
func firstKeyStartProps(prev *[]*cstToken) []*cstToken {
	list := *prev
	if len(list) == 0 {
		return []*cstToken{}
	}
	i := len(list)
loop:
	for i--; i >= 0; i-- {
		switch list[i].typ {
		case "doc-start", "explicit-key-ind", "map-value-ind", "seq-item-ind", "newline":
			break loop
		}
	}
	for {
		i++
		if i < len(list) && list[i].typ == "space" {
			continue
		}
		break
	}
	if i > len(list) {
		i = len(list)
	}
	cut := append([]*cstToken{}, list[i:]...)
	*prev = list[:i]
	return cut
}

func fixFlowSeqItems(fc *cstToken) {
	if fc.open.typ != "flow-seq-start" {
		return
	}
	for _, it := range fc.items {
		if it.hasSep && it.value == nil && !includesToken(it.start, "explicit-key-ind") && !includesToken(it.sep, "map-value-ind") {
			if it.key != nil {
				it.value = it.key
			}
			it.key = nil
			if isFlowToken(it.value) {
				if it.value.hasEnd {
					it.value.end = append(it.value.end, it.sep...)
				} else {
					it.value.end = it.sep
					it.value.hasEnd = true
				}
			} else {
				it.start = append(it.start, it.sep...)
			}
			it.sep = nil
			it.hasSep = false
		}
	}
}

type cstParser struct {
	atNewLine bool
	atScalar  bool
	indent    int
	offset    int
	onKeyLine bool
	stack     []*cstToken
	source    string
	typ       string
	out       []*cstToken
}

func parseCST(source string) []*cstToken {
	p := &cstParser{atNewLine: true}
	for _, lexeme := range lexYAML(source) {
		p.next(lexeme)
	}
	for len(p.stack) > 0 {
		p.pop(nil)
	}
	return p.out
}

func (p *cstParser) next(source string) {
	p.source = source
	if p.atScalar {
		p.atScalar = false
		p.step()
		p.offset += len(source)
		return
	}
	typ := tokenType(source)
	switch {
	case typ == "":
		p.pop(&cstToken{typ: "error", offset: p.offset, source: source})
		p.offset += len(source)
	case typ == "scalar":
		p.atNewLine = false
		p.atScalar = true
		p.typ = "scalar"
	default:
		p.typ = typ
		p.step()
		switch typ {
		case "newline":
			p.atNewLine = true
			p.indent = 0
		case "space":
			if p.atNewLine && source[0] == ' ' {
				p.indent += len(source)
			}
		case "explicit-key-ind", "map-value-ind", "seq-item-ind":
			if p.atNewLine {
				p.indent += len(source)
			}
		case "doc-mode", "flow-error-end":
			return
		default:
			p.atNewLine = false
		}
		p.offset += len(source)
	}
}

func (p *cstParser) sourceToken() *cstToken {
	return &cstToken{typ: p.typ, offset: p.offset, indent: p.indent, source: p.source}
}

func (p *cstParser) peek(n int) *cstToken {
	if len(p.stack) < n {
		return nil
	}
	return p.stack[len(p.stack)-n]
}

func (p *cstParser) step() {
	top := p.peek(1)
	if p.typ == "doc-end" && (top == nil || top.typ != "doc-end") {
		for len(p.stack) > 0 {
			p.pop(nil)
		}
		p.stack = append(p.stack, &cstToken{typ: "doc-end", offset: p.offset, source: p.source})
		return
	}
	if top == nil {
		p.stream()
		return
	}
	switch top.typ {
	case "document":
		p.document(top)
	case "alias", "scalar", "single-quoted-scalar", "double-quoted-scalar":
		p.scalar(top)
	case "block-scalar":
		p.blockScalar(top)
	case "block-map":
		p.blockMap(top)
	case "block-seq":
		p.blockSequence(top)
	case "flow-collection":
		p.flowCollection(top)
	case "doc-end":
		p.documentEnd(top)
	default:
		p.pop(nil)
	}
}

func (p *cstParser) pop(token *cstToken) {
	if token == nil {
		if len(p.stack) == 0 {
			p.out = append(p.out, &cstToken{typ: "error", offset: p.offset})
			return
		}
		token = p.stack[len(p.stack)-1]
		p.stack = p.stack[:len(p.stack)-1]
	}
	if len(p.stack) == 0 {
		p.out = append(p.out, token)
		return
	}
	top := p.peek(1)
	if token.typ == "block-scalar" {
		token.indent = 0
		if top.typ != "document" && top.typ != "doc-end" {
			token.indent = top.indent
		}
	} else if token.typ == "flow-collection" && top.typ == "document" {
		token.indent = 0
	}
	if token.typ == "flow-collection" {
		fixFlowSeqItems(token)
	}
	switch top.typ {
	case "document":
		top.value = token
	case "block-scalar":
		top.props = append(top.props, token)
	case "block-map":
		it := top.items[len(top.items)-1]
		if it.value != nil {
			top.items = append(top.items, &cstItem{start: []*cstToken{}, key: token, sep: []*cstToken{}, hasSep: true})
			p.onKeyLine = true
			return
		} else if it.hasSep {
			it.value = token
		} else {
			it.key, it.sep, it.hasSep = token, []*cstToken{}, true
			p.onKeyLine = !it.explicitKey
			return
		}
	case "block-seq":
		it := top.items[len(top.items)-1]
		if it.value != nil {
			top.items = append(top.items, &cstItem{start: []*cstToken{}, value: token})
		} else {
			it.value = token
		}
	case "flow-collection":
		var it *cstItem
		if len(top.items) > 0 {
			it = top.items[len(top.items)-1]
		}
		switch {
		case it == nil || it.value != nil:
			top.items = append(top.items, &cstItem{start: []*cstToken{}, key: token, sep: []*cstToken{}, hasSep: true})
		case it.hasSep:
			it.value = token
		default:
			it.key, it.sep, it.hasSep = token, []*cstToken{}, true
		}
		return
	default:
		p.pop(nil)
		p.pop(token)
	}
	if (top.typ == "document" || top.typ == "block-map" || top.typ == "block-seq") &&
		(token.typ == "block-map" || token.typ == "block-seq") && len(token.items) > 0 {
		last := token.items[len(token.items)-1]
		if !last.hasSep && last.value == nil && len(last.start) > 0 && findNonEmptyIndex(last.start) == -1 &&
			(token.indent == 0 || everyCommentLessIndented(last.start, token.indent)) {
			if top.typ == "document" {
				top.end = last.start
				top.hasEnd = true
			} else {
				top.items = append(top.items, &cstItem{start: last.start})
			}
			token.items = token.items[:len(token.items)-1]
		}
	}
}

func everyCommentLessIndented(list []*cstToken, indent int) bool {
	for _, token := range list {
		if token.typ == "comment" && token.indent >= indent {
			return false
		}
	}
	return true
}

func (p *cstParser) stream() {
	switch p.typ {
	case "directive-line":
		p.out = append(p.out, &cstToken{typ: "directive", offset: p.offset, source: p.source})
		return
	case "byte-order-mark", "space", "comment", "newline":
		p.out = append(p.out, p.sourceToken())
		return
	case "doc-mode", "doc-start":
		doc := &cstToken{typ: "document", offset: p.offset, start: []*cstToken{}}
		if p.typ == "doc-start" {
			doc.start = append(doc.start, p.sourceToken())
		}
		p.stack = append(p.stack, doc)
		return
	}
	p.out = append(p.out, &cstToken{typ: "error", offset: p.offset, source: p.source})
}

func (p *cstParser) document(doc *cstToken) {
	if doc.value != nil {
		p.lineEnd(doc)
		return
	}
	switch p.typ {
	case "doc-start":
		if findNonEmptyIndex(doc.start) != -1 {
			p.pop(nil)
			p.step()
		} else {
			doc.start = append(doc.start, p.sourceToken())
		}
		return
	case "anchor", "tag", "space", "comment", "newline":
		doc.start = append(doc.start, p.sourceToken())
		return
	}
	if bv := p.startBlockValue(doc); bv != nil {
		p.stack = append(p.stack, bv)
	} else {
		p.out = append(p.out, &cstToken{typ: "error", offset: p.offset, source: p.source})
	}
}

func (p *cstParser) scalar(scalar *cstToken) {
	if p.typ == "map-value-ind" {
		prev := prevProps(p.peek(2))
		start := firstKeyStartProps(prev)
		var sep []*cstToken
		if scalar.hasEnd {
			sep = append(scalar.end, p.sourceToken())
			scalar.end, scalar.hasEnd = nil, false
		} else {
			sep = []*cstToken{p.sourceToken()}
		}
		m := &cstToken{typ: "block-map", offset: scalar.offset, indent: scalar.indent,
			items: []*cstItem{{start: start, key: scalar, sep: sep, hasSep: true}}}
		p.onKeyLine = true
		p.stack[len(p.stack)-1] = m
		return
	}
	p.lineEnd(scalar)
}

func (p *cstParser) blockScalar(scalar *cstToken) {
	switch p.typ {
	case "space", "comment", "newline":
		scalar.props = append(scalar.props, p.sourceToken())
		return
	case "scalar":
		scalar.source = p.source
		p.atNewLine = true
		p.indent = 0
		p.pop(nil)
	default:
		p.pop(nil)
		p.step()
	}
}

func (p *cstParser) blockMap(m *cstToken) {
	it := m.items[len(m.items)-1]
	switch p.typ {
	case "newline":
		p.onKeyLine = false
		if it.value != nil {
			end, isArray := tokenEnd(it.value)
			if isArray && len(end) > 0 && end[len(end)-1].typ == "comment" {
				it.value.end = append(it.value.end, p.sourceToken())
			} else {
				m.items = append(m.items, &cstItem{start: []*cstToken{p.sourceToken()}})
			}
		} else if it.hasSep {
			it.sep = append(it.sep, p.sourceToken())
		} else {
			it.start = append(it.start, p.sourceToken())
		}
		return
	case "space", "comment":
		if it.value != nil {
			m.items = append(m.items, &cstItem{start: []*cstToken{p.sourceToken()}})
		} else if it.hasSep {
			it.sep = append(it.sep, p.sourceToken())
		} else {
			if p.atIndentedComment(it.start, m.indent) && len(m.items) >= 2 {
				prev := m.items[len(m.items)-2]
				if prev.value != nil {
					if _, isArray := tokenEnd(prev.value); isArray {
						prev.value.end = append(prev.value.end, it.start...)
						prev.value.end = append(prev.value.end, p.sourceToken())
						m.items = m.items[:len(m.items)-1]
						return
					}
				}
			}
			it.start = append(it.start, p.sourceToken())
		}
		return
	}
	if p.indent >= m.indent {
		atMapIndent := !p.onKeyLine && p.indent == m.indent
		atNextItem := atMapIndent && (it.hasSep || it.explicitKey) && p.typ != "seq-item-ind"
		start := []*cstToken{}
		if atNextItem && it.hasSep && it.value == nil {
			var nl []int
			for i, st := range it.sep {
				switch st.typ {
				case "newline":
					nl = append(nl, i)
				case "space":
				case "comment":
					if st.indent > m.indent {
						nl = nl[:0]
					}
				default:
					nl = nl[:0]
				}
			}
			if len(nl) >= 2 {
				start = append([]*cstToken{}, it.sep[nl[1]:]...)
				it.sep = it.sep[:nl[1]]
			}
		}
		switch p.typ {
		case "anchor", "tag":
			if atNextItem || it.value != nil {
				start = append(start, p.sourceToken())
				m.items = append(m.items, &cstItem{start: start})
				p.onKeyLine = true
			} else if it.hasSep {
				it.sep = append(it.sep, p.sourceToken())
			} else {
				it.start = append(it.start, p.sourceToken())
			}
			return
		case "explicit-key-ind":
			if !it.hasSep && !it.explicitKey {
				it.start = append(it.start, p.sourceToken())
				it.explicitKey = true
			} else if atNextItem || it.value != nil {
				start = append(start, p.sourceToken())
				m.items = append(m.items, &cstItem{start: start, explicitKey: true})
			} else {
				p.stack = append(p.stack, &cstToken{typ: "block-map", offset: p.offset, indent: p.indent,
					items: []*cstItem{{start: []*cstToken{p.sourceToken()}, explicitKey: true}}})
			}
			p.onKeyLine = true
			return
		case "map-value-ind":
			if it.explicitKey {
				switch {
				case !it.hasSep:
					if includesToken(it.start, "newline") {
						it.key, it.sep, it.hasSep = nil, []*cstToken{p.sourceToken()}, true
					} else {
						start := firstKeyStartProps(&it.start)
						p.stack = append(p.stack, &cstToken{typ: "block-map", offset: p.offset, indent: p.indent,
							items: []*cstItem{{start: start, sep: []*cstToken{p.sourceToken()}, hasSep: true}}})
					}
				case it.value != nil:
					m.items = append(m.items, &cstItem{start: []*cstToken{}, sep: []*cstToken{p.sourceToken()}, hasSep: true})
				case includesToken(it.sep, "map-value-ind"):
					p.stack = append(p.stack, &cstToken{typ: "block-map", offset: p.offset, indent: p.indent,
						items: []*cstItem{{start: start, sep: []*cstToken{p.sourceToken()}, hasSep: true}}})
				case isFlowToken(it.key) && !includesToken(it.sep, "newline"):
					start := firstKeyStartProps(&it.start)
					key := it.key
					sep := append(it.sep, p.sourceToken())
					it.key, it.sep, it.hasSep = nil, nil, false
					p.stack = append(p.stack, &cstToken{typ: "block-map", offset: p.offset, indent: p.indent,
						items: []*cstItem{{start: start, key: key, sep: sep, hasSep: true}}})
				case len(start) > 0:
					it.sep = append(append(it.sep, start...), p.sourceToken())
				default:
					it.sep = append(it.sep, p.sourceToken())
				}
			} else {
				switch {
				case !it.hasSep:
					it.key, it.sep, it.hasSep = nil, []*cstToken{p.sourceToken()}, true
				case it.value != nil || atNextItem:
					m.items = append(m.items, &cstItem{start: start, sep: []*cstToken{p.sourceToken()}, hasSep: true})
				case includesToken(it.sep, "map-value-ind"):
					p.stack = append(p.stack, &cstToken{typ: "block-map", offset: p.offset, indent: p.indent,
						items: []*cstItem{{start: []*cstToken{}, sep: []*cstToken{p.sourceToken()}, hasSep: true}}})
				default:
					it.sep = append(it.sep, p.sourceToken())
				}
			}
			p.onKeyLine = true
			return
		case "alias", "scalar", "single-quoted-scalar", "double-quoted-scalar":
			fs := p.flowScalar(p.typ)
			if atNextItem || it.value != nil {
				m.items = append(m.items, &cstItem{start: start, key: fs, sep: []*cstToken{}, hasSep: true})
				p.onKeyLine = true
			} else if it.hasSep {
				p.stack = append(p.stack, fs)
			} else {
				it.key, it.sep, it.hasSep = fs, []*cstToken{}, true
				p.onKeyLine = true
			}
			return
		default:
			if bv := p.startBlockValue(m); bv != nil {
				if bv.typ == "block-seq" {
					if !it.explicitKey && it.hasSep && !includesToken(it.sep, "newline") {
						p.pop(&cstToken{typ: "error", offset: p.offset, source: p.source})
						return
					}
				} else if atMapIndent {
					m.items = append(m.items, &cstItem{start: start})
				}
				p.stack = append(p.stack, bv)
				return
			}
		}
	}
	p.pop(nil)
	p.step()
}

// tokenEnd is a token's end and whether it has one as an array ('end' in it and an array).
func tokenEnd(token *cstToken) ([]*cstToken, bool) {
	if token.typ == "flow-collection" {
		return token.end, true
	}
	return token.end, token.hasEnd
}

func (p *cstParser) blockSequence(seq *cstToken) {
	it := seq.items[len(seq.items)-1]
	switch p.typ {
	case "newline":
		if it.value != nil {
			end, isArray := tokenEnd(it.value)
			if isArray && len(end) > 0 && end[len(end)-1].typ == "comment" {
				it.value.end = append(it.value.end, p.sourceToken())
			} else {
				seq.items = append(seq.items, &cstItem{start: []*cstToken{p.sourceToken()}})
			}
		} else {
			it.start = append(it.start, p.sourceToken())
		}
		return
	case "space", "comment":
		if it.value != nil {
			seq.items = append(seq.items, &cstItem{start: []*cstToken{p.sourceToken()}})
		} else {
			if p.atIndentedComment(it.start, seq.indent) && len(seq.items) >= 2 {
				prev := seq.items[len(seq.items)-2]
				if prev.value != nil {
					if _, isArray := tokenEnd(prev.value); isArray {
						prev.value.end = append(prev.value.end, it.start...)
						prev.value.end = append(prev.value.end, p.sourceToken())
						seq.items = seq.items[:len(seq.items)-1]
						return
					}
				}
			}
			it.start = append(it.start, p.sourceToken())
		}
		return
	case "anchor", "tag":
		if it.value != nil || p.indent <= seq.indent {
			break
		}
		it.start = append(it.start, p.sourceToken())
		return
	case "seq-item-ind":
		if p.indent != seq.indent {
			break
		}
		if it.value != nil || includesToken(it.start, "seq-item-ind") {
			seq.items = append(seq.items, &cstItem{start: []*cstToken{p.sourceToken()}})
		} else {
			it.start = append(it.start, p.sourceToken())
		}
		return
	}
	if p.indent > seq.indent {
		if bv := p.startBlockValue(seq); bv != nil {
			p.stack = append(p.stack, bv)
			return
		}
	}
	p.pop(nil)
	p.step()
}

func (p *cstParser) flowCollection(fc *cstToken) {
	var it *cstItem
	if len(fc.items) > 0 {
		it = fc.items[len(fc.items)-1]
	}
	if p.typ == "flow-error-end" {
		for {
			p.pop(nil)
			top := p.peek(1)
			if top == nil || top.typ != "flow-collection" {
				break
			}
		}
		return
	}
	if len(fc.end) == 0 {
		switch p.typ {
		case "comma", "explicit-key-ind":
			if it == nil || it.hasSep {
				fc.items = append(fc.items, &cstItem{start: []*cstToken{p.sourceToken()}})
			} else {
				it.start = append(it.start, p.sourceToken())
			}
			return
		case "map-value-ind":
			switch {
			case it == nil || it.value != nil:
				fc.items = append(fc.items, &cstItem{start: []*cstToken{}, sep: []*cstToken{p.sourceToken()}, hasSep: true})
			case it.hasSep:
				it.sep = append(it.sep, p.sourceToken())
			default:
				it.key, it.sep, it.hasSep = nil, []*cstToken{p.sourceToken()}, true
			}
			return
		case "space", "comment", "newline", "anchor", "tag":
			switch {
			case it == nil || it.value != nil:
				fc.items = append(fc.items, &cstItem{start: []*cstToken{p.sourceToken()}})
			case it.hasSep:
				it.sep = append(it.sep, p.sourceToken())
			default:
				it.start = append(it.start, p.sourceToken())
			}
			return
		case "alias", "scalar", "single-quoted-scalar", "double-quoted-scalar":
			fs := p.flowScalar(p.typ)
			switch {
			case it == nil || it.value != nil:
				fc.items = append(fc.items, &cstItem{start: []*cstToken{}, key: fs, sep: []*cstToken{}, hasSep: true})
			case it.hasSep:
				p.stack = append(p.stack, fs)
			default:
				it.key, it.sep, it.hasSep = fs, []*cstToken{}, true
			}
			return
		case "flow-map-end", "flow-seq-end":
			fc.end = append(fc.end, p.sourceToken())
			return
		}
		if bv := p.startBlockValue(fc); bv != nil {
			p.stack = append(p.stack, bv)
		} else {
			p.pop(nil)
			p.step()
		}
		return
	}
	parent := p.peek(2)
	if parent.typ == "block-map" &&
		((p.typ == "map-value-ind" && parent.indent == fc.indent) ||
			(p.typ == "newline" && !parent.items[len(parent.items)-1].hasSep)) {
		p.pop(nil)
		p.step()
	} else if p.typ == "map-value-ind" && parent.typ != "flow-collection" {
		prev := prevProps(parent)
		start := firstKeyStartProps(prev)
		fixFlowSeqItems(fc)
		sep := append([]*cstToken{}, fc.end[1:]...)
		fc.end = fc.end[:1]
		sep = append(sep, p.sourceToken())
		m := &cstToken{typ: "block-map", offset: fc.offset, indent: fc.indent,
			items: []*cstItem{{start: start, key: fc, sep: sep, hasSep: true}}}
		p.onKeyLine = true
		p.stack[len(p.stack)-1] = m
	} else {
		p.lineEnd(fc)
	}
}

func (p *cstParser) flowScalar(typ string) *cstToken {
	return &cstToken{typ: typ, offset: p.offset, indent: p.indent, source: p.source}
}

func (p *cstParser) startBlockValue(parent *cstToken) *cstToken {
	switch p.typ {
	case "alias", "scalar", "single-quoted-scalar", "double-quoted-scalar":
		return p.flowScalar(p.typ)
	case "block-scalar-header":
		return &cstToken{typ: "block-scalar", offset: p.offset, indent: p.indent, props: []*cstToken{p.sourceToken()}}
	case "flow-map-start", "flow-seq-start":
		return &cstToken{typ: "flow-collection", offset: p.offset, indent: p.indent, open: p.sourceToken(),
			items: []*cstItem{}, end: []*cstToken{}, hasEnd: true}
	case "seq-item-ind":
		return &cstToken{typ: "block-seq", offset: p.offset, indent: p.indent,
			items: []*cstItem{{start: []*cstToken{p.sourceToken()}}}}
	case "explicit-key-ind":
		p.onKeyLine = true
		start := firstKeyStartProps(prevProps(parent))
		start = append(start, p.sourceToken())
		return &cstToken{typ: "block-map", offset: p.offset, indent: p.indent,
			items: []*cstItem{{start: start, explicitKey: true}}}
	case "map-value-ind":
		p.onKeyLine = true
		start := firstKeyStartProps(prevProps(parent))
		return &cstToken{typ: "block-map", offset: p.offset, indent: p.indent,
			items: []*cstItem{{start: start, sep: []*cstToken{p.sourceToken()}, hasSep: true}}}
	}
	return nil
}

func (p *cstParser) atIndentedComment(start []*cstToken, indent int) bool {
	if p.typ != "comment" || p.indent <= indent {
		return false
	}
	for _, st := range start {
		if st.typ != "newline" && st.typ != "space" {
			return false
		}
	}
	return true
}

func (p *cstParser) documentEnd(docEnd *cstToken) {
	if p.typ != "doc-mode" {
		docEnd.end = append(docEnd.end, p.sourceToken())
		docEnd.hasEnd = true
		if p.typ == "newline" {
			p.pop(nil)
		}
	}
}

func (p *cstParser) lineEnd(token *cstToken) {
	switch p.typ {
	case "comma", "doc-start", "doc-end", "flow-seq-end", "flow-map-end", "map-value-ind":
		p.pop(nil)
		p.step()
	default:
		if p.typ == "newline" {
			p.onKeyLine = false
		}
		token.end = append(token.end, p.sourceToken())
		token.hasEnd = true
		if p.typ == "newline" {
			p.pop(nil)
		}
	}
}
