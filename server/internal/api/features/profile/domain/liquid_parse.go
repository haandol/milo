package profiledomain

import "github.com/haandol/milo/server/internal/jsjson"

// The parsed form of a body: one node per text, output and tag, built as the TypeScript engine builds it.

type node interface{}

type htmlNode struct{ text string }

type outputNode struct{ value *valueExpr }

// valueExpr is a filtered value whose filters are all ones the engine has (a parsed Value).
type valueExpr struct {
	initial *expression
	filters []*filterToken
}

type assignNode struct {
	key   string
	value *valueExpr
}

// hashArgs are a loop tag's options in their first order; a later option of the same name replaces the value.
type hashArgs struct {
	names  []string
	values map[string]*tok // nil: an option without a value (a flag)
}

func newHashArgs(t *tokenizer) (*hashArgs, error) {
	hashes, err := t.readHashes()
	if err != nil {
		return nil, err
	}
	h := &hashArgs{values: map[string]*tok{}}
	for _, hash := range hashes {
		name := hash.name.text
		if _, ok := h.values[name]; !ok {
			h.names = append(h.names, name)
		}
		h.values[name] = hash.value
	}
	return h, nil
}

type forNode struct {
	variable      string
	collection    *tok
	hash          *hashArgs
	templates     []node
	elseTemplates []node
}

type captureNode struct {
	variable  string
	templates []node
}

type caseBranch struct {
	values    []*tok
	templates *[]node
}

type caseNode struct {
	value         *valueExpr
	branches      []caseBranch
	elseTemplates *[]node
}

type commentNode struct{}

type counterNode struct {
	variable  string
	increment bool
}

type cycleNode struct {
	group      *tok
	candidates []*tok
}

type ifBranch struct {
	value     *valueExpr
	templates *[]node
}

type ifNode struct {
	branches      []ifBranch
	elseTemplates *[]node // nil without an else
}

type rawNode struct{ text string }

type tablerowNode struct {
	variable   string
	collection *tok
	args       *hashArgs
	templates  []node
}

type unlessBranch struct {
	value     *valueExpr
	unless    bool // the first branch renders when its value is falsy, an elsif when truthy
	templates *[]node
}

type unlessNode struct {
	branches      []unlessBranch
	elseTemplates *[]node
}

type breakNode struct{}

type continueNode struct{}

type echoNode struct{ value *valueExpr }

type liquidNode struct{ templates []node }

type inlineCommentNode struct{}

// Every tag the engine registers; include, render, layout and block are refused when parsing.
var tagNames = map[string]bool{
	"assign": true, "for": true, "capture": true, "case": true, "comment": true, "include": true, "render": true,
	"decrement": true, "increment": true, "cycle": true, "if": true, "layout": true, "block": true, "raw": true,
	"tablerow": true, "unless": true, "break": true, "continue": true, "echo": true, "liquid": true, "#": true,
}

type tokenStream struct {
	tokens []*topToken
	pos    int
}

func (s *tokenStream) shift() *topToken {
	if s.pos >= len(s.tokens) {
		return nil
	}
	t := s.tokens[s.pos]
	s.pos++
	return t
}

// parseBody parses a body as liquid.parse does, refusing a body over the parse limit.
func parseBody(body string) ([]node, error) {
	units := u16(body)
	if len(units) > parseLimit {
		return nil, errSyntax
	}
	tokens, err := newTokenizer(units, 0, len(units)).readTopLevelTokens()
	if err != nil {
		return nil, err
	}
	return parseTokens(&tokenStream{tokens: tokens})
}

func parseTokens(stream *tokenStream) ([]node, error) {
	var templates []node
	for token := stream.shift(); token != nil; token = stream.shift() {
		n, err := parseToken(token, stream)
		if err != nil {
			return nil, err
		}
		templates = append(templates, n)
	}
	return templates, nil
}

func newValue(t *tok) (*valueExpr, error) {
	for _, f := range t.filters {
		if !filterNames[f.name] {
			return nil, errSyntax
		}
	}
	return &valueExpr{initial: t.initial, filters: t.filters}, nil
}

func readValueExpr(t *tokenizer) (*valueExpr, error) {
	filtered, err := t.readFilteredValue()
	if err != nil {
		return nil, err
	}
	return newValue(filtered)
}

// blockHandler receives each token of a block's stream: it reports whether it took the token and whether the
// block ends there.
type blockHandler func(token *topToken) (handled bool, stop bool, err error)

// parseBlock runs the stream of a block tag: each token its handler does not take becomes a template, and the
// tokens running out before the block ends is a parse error.
func parseBlock(stream *tokenStream, handle blockHandler, template func(node)) error {
	for {
		token := stream.shift()
		if token == nil {
			return errSyntax
		}
		if token.kind == kindTag {
			handled, stop, err := handle(token)
			if err != nil {
				return err
			}
			if stop {
				return nil
			}
			if handled {
				continue
			}
		}
		n, err := parseToken(token, stream)
		if err != nil {
			return err
		}
		template(n)
	}
}

func parseToken(token *topToken, stream *tokenStream) (node, error) {
	switch token.kind {
	case kindOutput:
		t := newTokenizer(token.input, token.contentBegin, token.contentEnd)
		value, err := readValueExpr(t)
		if err != nil {
			return nil, err
		}
		return &outputNode{value: value}, nil
	case kindHTML:
		return &htmlNode{text: token.htmlContent()}, nil
	}
	if !tagNames[token.name] {
		return nil, errSyntax
	}
	t := token.tokenizer
	switch token.name {
	case "assign":
		identifier := t.readIdentifier()
		if identifier.text == "" {
			return nil, errSyntax
		}
		t.skipBlank()
		if t.peek(0) != '=' {
			return nil, errSyntax
		}
		t.advance(1)
		value, err := readValueExpr(t)
		if err != nil {
			return nil, err
		}
		return &assignNode{key: identifier.text, value: value}, nil
	case "for":
		variable := t.readIdentifier()
		in := t.readIdentifier()
		collection, err := t.readValue()
		if err != nil {
			return nil, err
		}
		if variable.size() == 0 || in.text != "in" || collection == nil {
			return nil, errSyntax
		}
		hash, err := newHashArgs(t)
		if err != nil {
			return nil, err
		}
		n := &forNode{variable: variable.text, collection: collection, hash: hash}
		p := &n.templates
		err = parseBlock(stream, func(tag *topToken) (bool, bool, error) {
			switch tag.name {
			case "else":
				if tag.argsText() != "" {
					return false, false, errSyntax
				}
				p = &n.elseTemplates
				return true, false, nil
			case "endfor":
				if tag.argsText() != "" {
					return false, false, errSyntax
				}
				return true, true, nil
			}
			return false, false, nil
		}, func(tpl node) { *p = append(*p, tpl) })
		return n, err
	case "capture":
		n := &captureNode{}
		identifier := t.readIdentifier()
		if identifier.text != "" {
			n.variable = identifier.text
		} else {
			quoted, err := t.readQuoted()
			if err != nil {
				return nil, err
			}
			if quoted == nil {
				return nil, errSyntax
			}
			n.variable = quoted.text
		}
		for {
			next := stream.shift()
			if next == nil {
				return nil, errSyntax
			}
			if next.kind == kindTag && next.name == "endcapture" {
				return n, nil
			}
			tpl, err := parseToken(next, stream)
			if err != nil {
				return nil, err
			}
			n.templates = append(n.templates, tpl)
		}
	case "case":
		value, err := readValueExpr(t)
		if err != nil {
			return nil, err
		}
		n := &caseNode{value: value, elseTemplates: &[]node{}}
		p := &[]node{}
		elseCount := 0
		err = parseBlock(stream, func(tag *topToken) (bool, bool, error) {
			switch tag.name {
			case "when":
				if elseCount > 0 {
					return true, false, nil
				}
				p = &[]node{}
				var values []*tok
				wt := tag.tokenizer
				for !wt.end() {
					value, err := wt.readValueOrThrow()
					if err != nil {
						return false, false, err
					}
					values = append(values, value)
					wt.skipBlank()
					if wt.peek(0) == ',' {
						wt.readTo(",")
					} else {
						wt.readTo("or")
					}
				}
				n.branches = append(n.branches, caseBranch{values: values, templates: p})
				return true, false, nil
			case "else":
				elseCount++
				p = n.elseTemplates
				return true, false, nil
			case "endcase":
				return true, true, nil
			}
			return false, false, nil
		}, func(tpl node) {
			if p != n.elseTemplates || elseCount == 1 {
				*p = append(*p, tpl)
			}
		})
		return n, err
	case "comment":
		for {
			next := stream.shift()
			if next == nil {
				return nil, errSyntax
			}
			if next.kind == kindTag && next.name == "endcomment" {
				return &commentNode{}, nil
			}
		}
	case "include", "render", "layout", "block":
		return nil, errSyntax
	case "decrement", "increment":
		return &counterNode{variable: t.readIdentifier().text, increment: token.name == "increment"}, nil
	case "cycle":
		n := &cycleNode{}
		begin := t.p
		group, err := t.readValue()
		if err != nil {
			return nil, err
		}
		t.skipBlank()
		if group != nil {
			if t.peek(0) == ':' {
				n.group = group
				t.advance(1)
			} else {
				t.p = begin
			}
		}
		for !t.end() {
			value, err := t.readFilteredValue()
			if err != nil {
				return nil, err
			}
			n.candidates = append(n.candidates, value)
			t.readTo(",")
		}
		if len(n.candidates) == 0 {
			return nil, errSyntax
		}
		return n, nil
	case "if":
		n := &ifNode{}
		value, err := readValueExpr(t)
		if err != nil {
			return nil, err
		}
		p := &[]node{}
		n.branches = append(n.branches, ifBranch{value: value, templates: p})
		err = parseBlock(stream, func(tag *topToken) (bool, bool, error) {
			switch tag.name {
			case "elsif":
				if n.elseTemplates != nil {
					return false, false, errSyntax
				}
				value, err := readValueExpr(tag.tokenizer)
				if err != nil {
					return false, false, err
				}
				p = &[]node{}
				n.branches = append(n.branches, ifBranch{value: value, templates: p})
				return true, false, nil
			case "else":
				if tag.argsText() != "" || n.elseTemplates != nil {
					return false, false, errSyntax
				}
				n.elseTemplates = &[]node{}
				p = n.elseTemplates
				return true, false, nil
			case "endif":
				if tag.argsText() != "" {
					return false, false, errSyntax
				}
				return true, true, nil
			}
			return false, false, nil
		}, func(tpl node) { *p = append(*p, tpl) })
		return n, err
	case "raw":
		var text []byte
		for {
			next := stream.shift()
			if next == nil {
				return nil, errSyntax
			}
			if next.kind == kindTag && next.name == "endraw" {
				return &rawNode{text: string(text)}, nil
			}
			text = append(text, next.getText()...)
		}
	case "tablerow":
		variable := t.readIdentifier()
		t.skipBlank()
		predicate := t.readIdentifier()
		collection, err := t.readValue()
		if err != nil {
			return nil, err
		}
		if predicate.text != "in" || collection == nil {
			return nil, errSyntax
		}
		args, err := newHashArgs(t)
		if err != nil {
			return nil, err
		}
		n := &tablerowNode{variable: variable.text, collection: collection, args: args}
		err = parseBlock(stream, func(tag *topToken) (bool, bool, error) {
			return tag.name == "endtablerow", tag.name == "endtablerow", nil
		}, func(tpl node) { n.templates = append(n.templates, tpl) })
		return n, err
	case "unless":
		n := &unlessNode{elseTemplates: &[]node{}}
		value, err := readValueExpr(t)
		if err != nil {
			return nil, err
		}
		p := &[]node{}
		n.branches = append(n.branches, unlessBranch{value: value, unless: true, templates: p})
		elseCount := 0
		err = parseBlock(stream, func(tag *topToken) (bool, bool, error) {
			switch tag.name {
			case "elsif":
				if elseCount > 0 {
					p = &[]node{}
					return true, false, nil
				}
				value, err := readValueExpr(tag.tokenizer)
				if err != nil {
					return false, false, err
				}
				p = &[]node{}
				n.branches = append(n.branches, unlessBranch{value: value, templates: p})
				return true, false, nil
			case "else":
				elseCount++
				p = n.elseTemplates
				return true, false, nil
			case "endunless":
				return true, true, nil
			}
			return false, false, nil
		}, func(tpl node) {
			if p != n.elseTemplates || elseCount == 1 {
				*p = append(*p, tpl)
			}
		})
		return n, err
	case "break":
		return &breakNode{}, nil
	case "continue":
		return &continueNode{}, nil
	case "echo":
		t.skipBlank()
		n := &echoNode{}
		if !t.end() {
			value, err := readValueExpr(t)
			if err != nil {
				return nil, err
			}
			n.value = value
		}
		return n, nil
	case "liquid":
		lines, err := t.readLiquidTagTokens()
		if err != nil {
			return nil, err
		}
		templates, err := parseTokens(&tokenStream{tokens: lines})
		if err != nil {
			return nil, err
		}
		return &liquidNode{templates: templates}, nil
	case "#":
		if inlineCommentBreaks(u16(token.argsText())) {
			return nil, errSyntax
		}
		return &inlineCommentNode{}, nil
	}
	return nil, errSyntax
}

// inlineCommentBreaks is /\n\s*[^#\s]/: a line of an inline comment that does not start with '#'.
func inlineCommentBreaks(args []uint16) bool {
	for i, c := range args {
		if c != '\n' {
			continue
		}
		j := i + 1
		for j < len(args) && jsjson.IsSpace(rune(args[j])) {
			j++
		}
		// \s* backtracks, so any non-space, non-# character after the newline and its blanks matches; a
		// blank followed only by blanks and '#' never does.
		if j < len(args) && args[j] != '#' {
			return true
		}
	}
	return false
}
