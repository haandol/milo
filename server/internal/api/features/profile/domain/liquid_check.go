package profiledomain

import (
	"errors"
	"github.com/haandol/milo/server/internal/jsjson"
	"math"
)

// The strict check of a body, before it renders: every argument is read whole (checkSyntax) and every variable
// path is one the template variables or the body's own names define (walk).

var errUndefinedReference = errors.New("undefined template variable")

// readEnd fails unless the tokenizer has nothing left but blanks.
func readEnd(t *tokenizer) error {
	t.skipBlank()
	if !t.end() {
		return errSyntax
	}
	return nil
}

func readPlainValue(t *tokenizer) error {
	value, err := t.readValue()
	if err != nil {
		return err
	}
	if value == nil {
		return errSyntax
	}
	return nil
}

func readName(t *tokenizer) error {
	if t.readNonEmptyIdentifier() == nil {
		return errSyntax
	}
	return nil
}

func asciiWordOrHyphen(c int) bool {
	return c == '-' || c == '_' || (c >= '0' && c <= '9') || (c >= 'a' && c <= 'z') || (c >= 'A' && c <= 'Z')
}

// atWord reports whether the tokenizer stands at word as a whole word.
func atWord(t *tokenizer, word string) bool {
	for i, c := range u16(word) {
		if t.peek(i) != int(c) {
			return false
		}
	}
	return !asciiWordOrHyphen(t.peek(len(word)))
}

// loopOptions are the options each loop tag reads, each with whether it takes a value.
var loopOptions = map[string]map[string]bool{
	"for":      {"limit": true, "offset": true, "reversed": false},
	"tablerow": {"cols": true, "limit": true, "offset": true},
}

// blockEnds are the tags that close each block a body may open.
var blockEnds = map[string]string{
	"if": "endif", "unless": "endunless", "case": "endcase", "for": "endfor", "tablerow": "endtablerow",
	"capture": "endcapture",
}

var bareTags = map[string]bool{
	"endif": true, "endunless": true, "endcase": true, "endfor": true, "endtablerow": true, "endcapture": true,
	"else": true, "break": true, "continue": true, "comment": true, "endcomment": true, "raw": true, "endraw": true,
}

// readArguments reads the whole argument text of a tag as the engine reads it, failing on anything the engine
// would skip.
func readArguments(name, args string) error {
	t := reader(args)
	switch name {
	case "if", "elsif", "unless", "case":
		if _, err := t.readFilteredValue(); err != nil {
			return err
		}
	case "echo":
		t.skipBlank()
		if !t.end() {
			if _, err := t.readFilteredValue(); err != nil {
				return err
			}
		}
	case "assign":
		if err := readName(t); err != nil {
			return err
		}
		t.skipBlank()
		if t.peek(0) != '=' {
			return errSyntax
		}
		t.advance(1)
		if _, err := t.readFilteredValue(); err != nil {
			return err
		}
	case "when":
		for {
			if err := readPlainValue(t); err != nil {
				return err
			}
			t.skipBlank()
			if t.end() {
				break
			}
			if t.peek(0) == ',' {
				t.advance(1)
			} else if atWord(t, "or") {
				t.advance(2)
			} else {
				return errSyntax
			}
		}
	case "cycle":
		begin := t.p
		group, err := t.readValue()
		if err != nil {
			return err
		}
		t.skipBlank()
		if group != nil && t.peek(0) == ':' {
			t.advance(1)
		} else {
			t.p = begin
		}
		for {
			if _, err := t.readFilteredValue(); err != nil {
				return err
			}
			t.skipBlank()
			if t.end() {
				break
			}
			if t.peek(0) != ',' {
				return errSyntax
			}
			t.advance(1)
		}
	case "for", "tablerow":
		if err := readName(t); err != nil {
			return err
		}
		if t.readIdentifier().text != "in" {
			return errSyntax
		}
		if err := readPlainValue(t); err != nil {
			return err
		}
		options := loopOptions[name]
		for {
			t.skipBlank()
			if t.end() {
				break
			}
			if t.peek(0) == ',' {
				t.advance(1)
			}
			option := t.readNonEmptyIdentifier()
			if option == nil {
				return errSyntax
			}
			takesValue, known := options[option.text]
			if !known {
				return errSyntax
			}
			t.skipBlank()
			valued := t.peek(0) == ':'
			if valued != takesValue {
				return errSyntax
			}
			if valued {
				t.advance(1)
				if err := readPlainValue(t); err != nil {
					return err
				}
			}
		}
	case "increment", "decrement":
		if err := readName(t); err != nil {
			return err
		}
	case "capture":
		if t.readNonEmptyIdentifier() == nil {
			quoted, err := t.readQuoted()
			if err != nil {
				return err
			}
			if quoted == nil {
				return errSyntax
			}
		}
	default:
		if !bareTags[name] {
			return errSyntax
		}
	}
	return readEnd(t)
}

type openBlock struct {
	name     string
	when     bool
	elseSeen bool
}

// checkSyntax checks that the engine reads every argument of tokens whole (see the TypeScript checkSyntax).
func checkSyntax(tokens []*topToken) error {
	var open []*openBlock
	skipTo := ""
	for _, token := range tokens {
		if skipTo != "" {
			if token.kind == kindTag && token.name == skipTo {
				if err := readArguments(token.name, token.argsText()); err != nil {
					return err
				}
				skipTo = ""
			}
			continue
		}
		var block *openBlock
		if len(open) > 0 {
			block = open[len(open)-1]
		}
		opening := block != nil && block.name == "case" && !block.when && !block.elseSeen
		if token.kind == kindHTML {
			if opening && jsjson.Trim(token.getText()) != "" {
				return errSyntax
			}
			continue
		}
		if token.kind != kindTag {
			if opening || token.kind != kindOutput {
				return errSyntax
			}
			t := reader(token.content())
			if _, err := t.readFilteredValue(); err != nil {
				return err
			}
			if err := readEnd(t); err != nil {
				return err
			}
			continue
		}
		name := token.name
		if name == "#" {
			continue
		}
		if opening && name != "when" && name != "else" && name != "endcase" && name != "comment" {
			return errSyntax
		}
		if name == "liquid" {
			lines, err := reader(token.argsText()).readLiquidTagTokens()
			if err != nil {
				return err
			}
			if err := checkSyntax(lines); err != nil {
				return err
			}
			continue
		}
		if err := readArguments(name, token.argsText()); err != nil {
			return err
		}
		switch {
		case name == "comment":
			skipTo = "endcomment"
		case name == "raw":
			skipTo = "endraw"
		case blockEnds[name] != "":
			open = append(open, &openBlock{name: name})
		case block != nil && name == blockEnds[block.name]:
			open = open[:len(open)-1]
		case block != nil && name == "when":
			if block.name != "case" || block.elseSeen {
				return errSyntax
			}
			block.when = true
		case block != nil && (name == "else" || name == "elsif"):
			if block.elseSeen {
				return errSyntax
			}
			block.elseSeen = name == "else"
		}
	}
	return nil
}

// Shapes: what a template value is, by reference.

type shapeKind int

const (
	shapeText shapeKind = iota
	shapeNumber
	shapeBoolean
	shapeList
	shapeObject
	shapeComputed
)

type shape struct {
	kind     shapeKind
	nullable bool
	of       *shape
	fields   map[string]*shape
}

var (
	textShape     = &shape{kind: shapeText}
	optionalText  = &shape{kind: shapeText, nullable: true}
	numberShape   = &shape{kind: shapeNumber}
	optionalNum   = &shape{kind: shapeNumber, nullable: true}
	yesNoShape    = &shape{kind: shapeBoolean}
	computedShape = &shape{kind: shapeComputed}
)

// templateVariables are the variables a body may use: Symphony's issue, with every normalized field, and
// attempt, absent on the first round.
var templateVariables = map[string]*shape{
	"issue": {kind: shapeObject, fields: map[string]*shape{
		"id": textShape, "identifier": textShape, "title": textShape, "description": textShape,
		"priority": optionalNum, "state": optionalText, "branch_name": optionalText, "url": optionalText,
		"labels": {kind: shapeList, of: textShape},
		"blocked_by": {kind: shapeList, of: &shape{kind: shapeObject, fields: map[string]*shape{
			"id": optionalText, "identifier": optionalText, "state": optionalText}}},
		"created_at": optionalText, "updated_at": optionalText,
	}},
	"attempt": optionalNum,
}

func forloopFields() map[string]*shape {
	return map[string]*shape{"index": numberShape, "index0": numberShape, "rindex": numberShape,
		"rindex0": numberShape, "length": numberShape, "first": yesNoShape, "last": yesNoShape, "name": textShape}
}

var (
	forloopShape  = &shape{kind: shapeObject, fields: forloopFields()}
	tablerowShape = func() *shape {
		fields := forloopFields()
		for name, s := range map[string]*shape{"row": numberShape, "col": numberShape, "col0": numberShape,
			"col_first": yesNoShape, "col_last": yesNoShape} {
			fields[name] = s
		}
		return &shape{kind: shapeObject, fields: fields}
	}()
)

type scopeShapes map[string]*shape

func (s scopeShapes) with(name string, sh *shape) scopeShapes {
	c := make(scopeShapes, len(s)+1)
	for k, v := range s {
		c[k] = v
	}
	c[name] = sh
	return c
}

// member is the shape key reads from a value of shape: an object's own fields; a list's size, first, last and
// an element at a whole-number index (also one a number variable gives); a text's size.
func member(sh *shape, key any) (*shape, error) {
	switch k := key.(type) {
	case *shape:
		if sh.kind == shapeList && k.kind == shapeNumber {
			return sh.of, nil
		}
		return nil, errUndefinedReference
	case string:
		switch sh.kind {
		case shapeObject:
			if field, ok := sh.fields[k]; ok {
				return field, nil
			}
		case shapeList:
			if k == "size" {
				return numberShape, nil
			}
			if k == "first" || k == "last" {
				return sh.of, nil
			}
		case shapeText:
			if k == "size" {
				return numberShape, nil
			}
		}
	case float64:
		if sh.kind == shapeList && k == math.Trunc(k) && !math.IsInf(k, 0) {
			return sh.of, nil
		}
	}
	return nil, errUndefinedReference
}

// element is the shape of each element a loop or an expression filter takes from a collection.
func element(sh *shape) *shape {
	switch sh.kind {
	case shapeList:
		return sh.of
	case shapeText:
		return textShape
	}
	return computedShape
}

var expressionFilters = map[string]bool{"where_exp": true, "reject_exp": true, "group_by_exp": true,
	"has_exp": true, "find_exp": true, "find_index_exp": true}

func shapeOf(t *tok, scope scopeShapes) (*shape, error) {
	if t == nil {
		return nil, errUndefinedReference
	}
	switch t.kind {
	case kindPropertyAccess:
		var sh *shape
		keys := t.props
		if t.variable != nil {
			s, err := shapeOf(t.variable, scope)
			if err != nil {
				return nil, err
			}
			sh = s
		} else {
			head := t.props[0]
			if head.kind != kindWord && head.kind != kindQuoted {
				return nil, errUndefinedReference
			}
			s, ok := scope[head.text]
			if !ok {
				return nil, errUndefinedReference
			}
			sh, keys = s, t.props[1:]
		}
		for _, key := range keys {
			var k any
			switch key.kind {
			case kindWord, kindQuoted:
				k = key.text
			case kindNumber:
				k = key.number
			case kindPropertyAccess:
				s, err := shapeOf(key, scope)
				if err != nil {
					return nil, err
				}
				k = s
			default:
				return nil, errUndefinedReference
			}
			next, err := member(sh, k)
			if err != nil {
				return nil, err
			}
			sh = next
		}
		return sh, nil
	case kindRange:
		if _, err := shapeOf(t.lhs, scope); err != nil {
			return nil, err
		}
		if _, err := shapeOf(t.rhs, scope); err != nil {
			return nil, err
		}
		return &shape{kind: shapeList, of: numberShape}, nil
	case kindNumber:
		return numberShape, nil
	case kindQuoted:
		return textShape, nil
	case kindLiteral:
		return computedShape, nil
	case kindFilteredValue:
		if err := checkFiltered(t.initial, t.filters, scope); err != nil {
			return nil, err
		}
		return computedShape, nil
	}
	return nil, errUndefinedReference
}

func checkExpression(e *expression, scope scopeShapes) (*shape, error) {
	var single *shape
	for _, t := range e.postfix {
		if t.kind == kindOperator {
			continue
		}
		s, err := shapeOf(t, scope)
		if err != nil {
			return nil, err
		}
		single = s
	}
	if len(e.postfix) == 1 && e.postfix[0].kind != kindOperator {
		return single, nil
	}
	return computedShape, nil
}

func checkFilterArguments(args []filterArg, scope scopeShapes) error {
	for _, a := range args {
		if a.value == nil {
			continue
		}
		if _, err := shapeOf(a.value, scope); err != nil {
			return err
		}
	}
	return nil
}

func checkExpressionFilter(args []filterArg, item *shape, scope scopeShapes) error {
	if len(args) < 2 || args[0].keyed || args[1].keyed || args[0].value == nil || args[1].value == nil ||
		args[0].value.kind != kindQuoted || args[1].value.kind != kindQuoted {
		return errUndefinedReference
	}
	t := reader(args[1].value.text)
	filtered, err := t.readFilteredValue()
	if err != nil {
		return errSyntax
	}
	if err := readEnd(t); err != nil {
		return errSyntax
	}
	value, err := newValue(filtered)
	if err != nil {
		return errSyntax
	}
	if err := checkFiltered(value.initial, value.filters, scope.with(args[0].value.text, item)); err != nil {
		return err
	}
	return checkFilterArguments(args[2:], scope)
}

func checkFiltered(initial *expression, filters []*filterToken, scope scopeShapes) error {
	input, err := checkExpression(initial, scope)
	if err != nil {
		return err
	}
	for _, f := range filters {
		if !filterNames[f.name] {
			return errSyntax
		}
		if expressionFilters[f.name] {
			err = checkExpressionFilter(f.args, element(input), scope)
		} else {
			err = checkFilterArguments(f.args, scope)
		}
		if err != nil {
			return err
		}
		input = computedShape
	}
	return nil
}

func checkValue(v *valueExpr, scope scopeShapes) error {
	return checkFiltered(v.initial, v.filters, scope)
}

func checkHash(h *hashArgs, scope scopeShapes) error {
	for _, name := range h.names {
		if t := h.values[name]; t != nil {
			if _, err := shapeOf(t, scope); err != nil {
				return err
			}
		}
	}
	return nil
}

type walked struct {
	scope    scopeShapes
	assigned map[string]bool
	order    []string
}

func copyScope(s scopeShapes) scopeShapes {
	c := make(scopeShapes, len(s))
	for k, v := range s {
		c[k] = v
	}
	return c
}

// walk checks every variable path of templates run in order from outer (see the TypeScript walk).
func walk(templates []node, outer scopeShapes) (*walked, error) {
	w := &walked{scope: copyScope(outer), assigned: map[string]bool{}}
	scope := w.scope
	define := func(name string) {
		scope[name] = computedShape
		w.assigned[name] = true
	}
	follow := func(inner *walked) {
		for name, s := range inner.scope {
			scope[name] = s
		}
		for name := range inner.assigned {
			w.assigned[name] = true
		}
	}
	branches := func(alternatives []*walked, exhaustive bool) {
		added := make([]map[string]bool, len(alternatives))
		for i, branch := range alternatives {
			added[i] = map[string]bool{}
			for name := range branch.scope {
				if _, ok := scope[name]; !ok {
					added[i][name] = true
				}
			}
		}
		for _, branch := range alternatives {
			for name := range branch.assigned {
				w.assigned[name] = true
				if _, ok := scope[name]; ok {
					scope[name] = computedShape
				}
			}
		}
		if exhaustive && len(added) > 0 {
			for name := range added[0] {
				every := true
				for _, names := range added {
					if !names[name] {
						every = false
						break
					}
				}
				if every {
					scope[name] = computedShape
				}
			}
		}
	}
	for _, n := range templates {
		switch x := n.(type) {
		case *htmlNode, *rawNode, *commentNode, *inlineCommentNode, *breakNode, *continueNode:
		case *outputNode:
			if err := checkValue(x.value, scope); err != nil {
				return nil, err
			}
		case *assignNode:
			if err := checkValue(x.value, scope); err != nil {
				return nil, err
			}
			define(x.key)
		case *echoNode:
			if x.value != nil {
				if err := checkValue(x.value, scope); err != nil {
					return nil, err
				}
			}
		case *cycleNode:
			for _, candidate := range x.candidates {
				if _, err := shapeOf(candidate, scope); err != nil {
					return nil, err
				}
			}
			if x.group != nil {
				if _, err := shapeOf(x.group, scope); err != nil {
					return nil, err
				}
			}
		case *counterNode:
			define(x.variable)
		case *captureNode:
			inner, err := walk(x.templates, scope)
			if err != nil {
				return nil, err
			}
			follow(inner)
			define(x.variable)
		case *liquidNode:
			inner, err := walk(x.templates, scope)
			if err != nil {
				return nil, err
			}
			follow(inner)
		case *ifNode:
			var alternatives []*walked
			for _, branch := range x.branches {
				if err := checkValue(branch.value, scope); err != nil {
					return nil, err
				}
			}
			bodies := make([][]node, 0, len(x.branches)+1)
			for _, branch := range x.branches {
				bodies = append(bodies, *branch.templates)
			}
			if x.elseTemplates != nil {
				bodies = append(bodies, *x.elseTemplates)
			}
			for _, body := range bodies {
				b, err := walk(body, scope)
				if err != nil {
					return nil, err
				}
				alternatives = append(alternatives, b)
			}
			branches(alternatives, x.elseTemplates != nil)
		case *unlessNode:
			for _, branch := range x.branches {
				if err := checkValue(branch.value, scope); err != nil {
					return nil, err
				}
			}
			var alternatives []*walked
			bodies := make([][]node, 0, len(x.branches)+1)
			for _, branch := range x.branches {
				bodies = append(bodies, *branch.templates)
			}
			bodies = append(bodies, *x.elseTemplates)
			for _, body := range bodies {
				b, err := walk(body, scope)
				if err != nil {
					return nil, err
				}
				alternatives = append(alternatives, b)
			}
			branches(alternatives, false)
		case *caseNode:
			if err := checkValue(x.value, scope); err != nil {
				return nil, err
			}
			for _, branch := range x.branches {
				for _, v := range branch.values {
					if _, err := shapeOf(v, scope); err != nil {
						return nil, err
					}
				}
			}
			var alternatives []*walked
			for _, branch := range x.branches {
				b, err := walk(*branch.templates, scope)
				if err != nil {
					return nil, err
				}
				alternatives = append(alternatives, b)
			}
			b, err := walk(*x.elseTemplates, scope)
			if err != nil {
				return nil, err
			}
			branches(append(alternatives, b), false)
		case *forNode:
			collection, err := shapeOf(x.collection, scope)
			if err != nil {
				return nil, err
			}
			each := element(collection)
			if err := checkHash(x.hash, scope.with("continue", numberShape)); err != nil {
				return nil, err
			}
			body, err := walk(x.templates, scope.with(x.variable, each).with("forloop", forloopShape))
			if err != nil {
				return nil, err
			}
			otherwise, err := walk(x.elseTemplates, scope)
			if err != nil {
				return nil, err
			}
			branches([]*walked{body, otherwise}, false)
		case *tablerowNode:
			collection, err := shapeOf(x.collection, scope)
			if err != nil {
				return nil, err
			}
			each := element(collection)
			if err := checkHash(x.args, scope); err != nil {
				return nil, err
			}
			body, err := walk(x.templates, scope.with(x.variable, each).with("tablerowloop", tablerowShape))
			if err != nil {
				return nil, err
			}
			branches([]*walked{body}, false)
		default:
			return nil, errUndefinedReference
		}
	}
	return w, nil
}
