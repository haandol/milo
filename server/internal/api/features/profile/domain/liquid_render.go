package profiledomain

import (
	"errors"
	"math"
	"strings"
	"time"

	"github.com/haandol/milo/server/internal/jsjson"
)

// The engine's bounds: the body length it parses, the wall-clock time a render may take (checked before each
// node, as the engine checks it) and the memory its filters and ranges may claim.
const (
	parseLimit  = 200_000
	renderLimit = 1000 * time.Millisecond
	memoryLimit = 20_000_000
)

var errRender = errors.New("template render")

type limiter struct {
	base  float64
	limit float64
}

func (l *limiter) use(count float64) error {
	if count > 0 {
		if !(l.base+count <= l.limit) {
			return errRender
		}
		l.base += count
	}
	return nil
}

// scopeObj is a scope of names: one the engine creates without a prototype (the render's own scope and a
// loop's), or a plain object, which also has every Object.prototype member (a filter expression's element).
type scopeObj struct {
	vars  map[string]any
	proto bool
}

func newScope() *scopeObj { return &scopeObj{vars: map[string]any{}} }

func (s *scopeObj) has(key string) bool {
	if _, ok := s.vars[key]; ok {
		return true
	}
	return s.proto && objectPrototype[key]
}

type renderCtx struct {
	scopes         []*scopeObj
	env            any
	globals        *jsjson.Object
	registers      *jsjson.Object
	breakCalled    bool
	continueCalled bool
	memory         *limiter
	deadline       time.Time
	now            func() time.Time
}

func newRenderCtx(env *jsjson.Object, now func() time.Time) *renderCtx {
	return &renderCtx{
		scopes:    []*scopeObj{newScope()},
		env:       env,
		globals:   jsjson.NewObject(),
		registers: jsjson.NewObject(),
		memory:    &limiter{limit: memoryLimit},
		deadline:  now().Add(renderLimit),
		now:       now,
	}
}

// spawn is the context a filter evaluates a property path in: the element as its environment, sharing the
// render's limits.
func (c *renderCtx) spawn(item any) *renderCtx {
	return &renderCtx{
		scopes:    []*scopeObj{newScope()},
		env:       item,
		globals:   c.globals,
		registers: jsjson.NewObject(),
		memory:    c.memory,
		deadline:  c.deadline,
		now:       c.now,
	}
}

func (c *renderCtx) push(s *scopeObj) { c.scopes = append(c.scopes, s) }

func (c *renderCtx) pop() { c.scopes = c.scopes[:len(c.scopes)-1] }

func (c *renderCtx) bottom() *scopeObj { return c.scopes[0] }

func (c *renderCtx) getRegister(key string, fallback any) any {
	value, _ := c.registers.Get(key)
	if !truthy(value) {
		value = fallback
	}
	c.registers.Set(key, value)
	return value
}

func (c *renderCtx) checkTime() error {
	if c.now().After(c.deadline) {
		return errRender
	}
	return nil
}

// hasProperty is the `in` test of an environment: an own property, or a member a drop's class gives it. Any
// other inherited member reads as nothing from the environment and from the globals alike.
func hasProperty(v any, key string) bool {
	if d, ok := v.(*drop); ok {
		return hasOwn(d, key) || dropMethod(d, key) || objectPrototype[key]
	}
	return hasOwn(v, key)
}

func (c *renderCtx) findScope(key any) any {
	k := propertyKey(key)
	for i := len(c.scopes) - 1; i >= 0; i-- {
		if c.scopes[i].has(k) {
			return c.scopes[i]
		}
	}
	if hasProperty(c.env, k) {
		return c.env
	}
	return c.globals
}

func (c *renderCtx) get(paths []any) (any, error) {
	if len(paths) == 0 {
		return c.getFromScope(c.findScope(nil), paths)
	}
	return c.getFromScope(c.findScope(paths[0]), paths)
}

func (c *renderCtx) getFromScope(scope any, paths []any) (any, error) {
	var err error
	for _, path := range paths {
		if scope, err = c.readProperty(scope, path); err != nil {
			return nil, err
		}
	}
	return scope, nil
}

func pathOf(text string) []any {
	parts := splitString(text, ".")
	paths := make([]any, len(parts))
	for i, p := range parts {
		paths[i] = p
	}
	return paths
}

// readProperty is the engine's property read: own properties only, a drop's members, an array's element at a
// number, and size, first and last of a value that has no such property.
func (c *renderCtx) readProperty(obj any, key any) (any, error) {
	key = toValue(key)
	if isNil(obj) {
		return obj, nil
	}
	if s, ok := obj.(*scopeObj); ok {
		k := propertyKey(key)
		value := s.vars[k]
		switch k {
		case "size":
			if _, own := s.vars["size"]; own || value != nil {
				return value, nil
			}
			return float64(len(s.vars)), nil
		}
		return value, nil
	}
	if a, ok := obj.(*jsArray); ok {
		if n, ok := key.(float64); ok {
			return readArrayElement(a, n), nil
		}
	}
	k := propertyKey(key)
	if d, ok := obj.(*drop); ok {
		if hasOwn(d, k) {
			return getOwn(d, k), nil
		}
		if dropMethod(d, k) || objectPrototype[k] {
			return callDropMember(d, k)
		}
		return nil, nil
	}
	value := getOwn(obj, k)
	name, _ := key.(string)
	switch name {
	case "size":
		return readSize(obj), nil
	case "first":
		if a, ok := obj.(*jsArray); ok {
			return readArrayElement(a, 0), nil
		}
		return getOwn(obj, "first"), nil
	case "last":
		if a, ok := obj.(*jsArray); ok {
			return readArrayElement(a, -1), nil
		}
		return getOwn(obj, "last"), nil
	}
	return value, nil
}

func readArrayElement(a *jsArray, index float64) any {
	if index < 0 {
		index += float64(len(a.items))
	}
	if index < 0 || index != math.Trunc(index) || index >= float64(len(a.items)) {
		return nil
	}
	return a.items[int(index)]
}

func readSize(obj any) any {
	if hasOwn(obj, "size") {
		return getOwn(obj, "size")
	}
	switch x := obj.(type) {
	case string:
		return float64(length16(x))
	case *jsArray:
		return float64(len(x.items))
	case *jsjson.Object:
		return float64(x.Len())
	}
	return nil
}

// callDropMember calls a function member of a drop with no arguments, as a property read does.
func callDropMember(d *drop, key string) (any, error) {
	if d.kind == dropForloop || d.kind == dropTablerow {
		switch key {
		case "next":
			d.i++
			return nil, nil
		case "index0":
			return d.i, nil
		case "index":
			return d.i + 1, nil
		case "first":
			return d.i == 0, nil
		case "last":
			return d.i == d.length-1, nil
		case "rindex":
			return d.length - d.i, nil
		case "rindex0":
			return d.length - d.i - 1, nil
		case "valueOf":
			return toValue(d), nil
		case "liquidMethodMissing":
			return nil, nil
		}
		if d.kind == dropTablerow {
			switch key {
			case "row":
				return d.row(), nil
			case "col0":
				return d.col0(), nil
			case "col":
				return d.col0() + 1, nil
			case "col_first":
				return d.col0() == 0, nil
			case "col_last":
				return strictEquals(d.col0()+1, d.cols), nil
			}
		}
	} else {
		switch key {
		case "equals":
			return d.kind != dropEmpty, nil
		case "gt", "geq", "lt", "leq":
			return false, nil
		case "valueOf":
			return toValue(d), nil
		case "liquidMethodMissing":
			return nil, nil
		}
	}
	switch key {
	case "toString", "toLocaleString":
		return "[object Object]", nil
	case "hasOwnProperty", "isPrototypeOf", "propertyIsEnumerable":
		return false, nil
	case "__lookupGetter__", "__lookupSetter__":
		return nil, nil
	case "__proto__":
		return jsjson.NewObject(), nil
	}
	// The class constructor and the __define*__ members throw when called this way.
	return nil, errRender
}

func (d *drop) row() float64 { return math.Floor(d.i/toNumber(d.cols)) + 1 }

func (d *drop) col0() float64 { return math.Mod(d.i, toNumber(d.cols)) }

// Evaluation.

func (c *renderCtx) evalToken(t *tok) (any, error) {
	if t == nil {
		return nil, nil
	}
	if value, ok := t.content(); ok {
		return value, nil
	}
	switch t.kind {
	case kindPropertyAccess:
		return c.evalPropertyAccess(t)
	case kindRange:
		return c.evalRange(t)
	}
	return nil, nil
}

func (c *renderCtx) evalTokenValue(t *tok) (any, error) {
	v, err := c.evalToken(t)
	return toValue(v), err
}

func (c *renderCtx) evalPropertyAccess(t *tok) (any, error) {
	props := make([]any, len(t.props))
	for i, p := range t.props {
		v, err := c.evalTokenValue(p)
		if err != nil {
			return nil, err
		}
		props[i] = v
	}
	if t.variable != nil {
		variable, err := c.evalToken(t.variable)
		if err != nil {
			return nil, err
		}
		return c.getFromScope(variable, props)
	}
	return c.get(props)
}

func (c *renderCtx) evalRange(t *tok) (any, error) {
	low, err := c.evalTokenValue(t.lhs)
	if err != nil {
		return nil, err
	}
	high, err := c.evalTokenValue(t.rhs)
	if err != nil {
		return nil, err
	}
	if err := c.memory.use(toNumber(high) - toNumber(low) + 1); err != nil {
		return nil, err
	}
	start, stop := toNumber(low), toNumber(high)+1
	var items []any
	for i := start; i < stop; i++ {
		if i+1 == i {
			// The engine would never finish such a range.
			return nil, errRender
		}
		items = append(items, i)
	}
	return newArray(items...), nil
}

func (c *renderCtx) evaluate(e *expression) (any, error) {
	var operands []any
	pop := func() any {
		if len(operands) == 0 {
			return nil
		}
		v := operands[len(operands)-1]
		operands = operands[:len(operands)-1]
		return v
	}
	for _, t := range e.postfix {
		if t.kind != kindOperator {
			v, err := c.evalToken(t)
			if err != nil {
				return nil, err
			}
			operands = append(operands, v)
			continue
		}
		r := pop()
		var result any
		if t.operator == "not" {
			result = falsy(toValue(r))
		} else {
			l := pop()
			result = applyOperator(t.operator, l, r)
		}
		operands = append(operands, result)
	}
	if len(operands) == 0 {
		return nil, nil
	}
	return operands[0], nil
}

func applyOperator(op string, l, r any) bool {
	switch op {
	case "==":
		return liquidEquals(l, r)
	case "!=":
		return !liquidEquals(l, r)
	case ">", "<", ">=", "<=":
		if isComparable(l) || isComparable(r) {
			return false
		}
		lv, rv := toValue(l), toValue(r)
		switch op {
		case ">":
			return jsGreater(lv, rv)
		case "<":
			return jsLess(lv, rv)
		case ">=":
			return jsGreaterEqual(lv, rv)
		}
		return jsLessEqual(lv, rv)
	case "contains":
		lv := toValue(l)
		if a, ok := lv.(*jsArray); ok {
			for _, item := range a.items {
				if liquidEquals(item, r) {
					return true
				}
			}
			return false
		}
		if s, ok := lv.(string); ok {
			return indexUnits(u16(s), u16(toStr(toValue(r))), 0) > -1
		}
		return false
	case "and":
		return !falsy(toValue(l)) && !falsy(toValue(r))
	case "or":
		return !falsy(toValue(l)) || !falsy(toValue(r))
	}
	return false
}

// dropEquals is a comparable drop's equals.
func dropEquals(d *drop, value any) bool {
	switch d.kind {
	case dropNil:
		return isNil(toValue(value))
	case dropBlank:
		if b, ok := value.(bool); ok && !b {
			return true
		}
		if isNil(toValue(value)) {
			return true
		}
		if s, ok := value.(string); ok {
			for _, r := range s {
				if !jsjson.IsSpace(r) {
					return false
				}
			}
			return true
		}
	}
	if isEmptyDrop(value) {
		return false
	}
	value = toValue(value)
	switch x := value.(type) {
	case string:
		return x == ""
	case *jsArray:
		return len(x.items) == 0
	}
	if isObject(value) {
		return len(objectKeys(value)) == 0
	}
	return false
}

func liquidEquals(l, r any) bool {
	if isComparable(l) {
		return dropEquals(l.(*drop), r)
	}
	if isComparable(r) {
		return dropEquals(r.(*drop), l)
	}
	l, r = toValue(l), toValue(r)
	if la, ok := l.(*jsArray); ok {
		ra, ok := r.(*jsArray)
		if !ok || len(la.items) != len(ra.items) {
			return false
		}
		for i := range la.items {
			if !liquidEquals(la.items[i], ra.items[i]) {
				return false
			}
		}
		return true
	}
	return strictEquals(l, r)
}

func (c *renderCtx) value(v *valueExpr) (any, error) {
	return c.filtered(v.initial, v.filters)
}

func (c *renderCtx) filtered(initial *expression, filters []*filterToken) (any, error) {
	val, err := c.evaluate(initial)
	if err != nil {
		return nil, err
	}
	for _, f := range filters {
		handler := filterTable[f.name]
		if handler == nil {
			return nil, errRender
		}
		args := make([]any, len(f.args))
		for i, arg := range f.args {
			v, err := c.evalToken(arg.value)
			if err != nil {
				return nil, err
			}
			if arg.keyed {
				args[i] = newArray(arg.key, v)
			} else {
				args[i] = v
			}
		}
		if val, err = handler(c, val, args); err != nil {
			return nil, err
		}
	}
	return val, nil
}

// Rendering.

type emitter struct{ b strings.Builder }

func (e *emitter) write(v any) { e.b.WriteString(stringify(v)) }

func (c *renderCtx) renderTemplates(templates []node, em *emitter) (string, error) {
	if em == nil {
		em = &emitter{}
	}
	if err := c.checkTime(); err != nil {
		return "", err
	}
	for _, tpl := range templates {
		if err := c.checkTime(); err != nil {
			return "", err
		}
		html, err := c.renderNode(tpl, em)
		if err != nil {
			return "", err
		}
		if truthy(html) {
			em.write(html)
		}
		if c.breakCalled || c.continueCalled {
			break
		}
	}
	return em.b.String(), nil
}

func (c *renderCtx) renderNode(n node, em *emitter) (any, error) {
	switch x := n.(type) {
	case *htmlNode:
		em.write(x.text)
	case *outputNode:
		v, err := c.value(x.value)
		if err != nil {
			return nil, err
		}
		em.write(toValue(v))
	case *assignNode:
		v, err := c.value(x.value)
		if err != nil {
			return nil, err
		}
		c.bottom().vars[x.key] = v
	case *forNode:
		return nil, c.renderFor(x, em)
	case *captureNode:
		html, err := c.renderTemplates(x.templates, nil)
		if err != nil {
			return nil, err
		}
		c.bottom().vars[x.variable] = html
	case *caseNode:
		target, err := c.value(x.value)
		if err != nil {
			return nil, err
		}
		target = toValue(target)
		hit := false
		for _, branch := range x.branches {
			for _, valueToken := range branch.values {
				v, err := c.evalToken(valueToken)
				if err != nil {
					return nil, err
				}
				if liquidEquals(target, v) {
					if _, err := c.renderTemplates(*branch.templates, em); err != nil {
						return nil, err
					}
					hit = true
					break
				}
			}
		}
		if !hit {
			if _, err := c.renderTemplates(*x.elseTemplates, em); err != nil {
				return nil, err
			}
		}
	case *commentNode, *inlineCommentNode:
	case *counterNode:
		env := c.env.(*jsjson.Object)
		current, _ := env.Get(x.variable)
		n, ok := current.(float64)
		if !ok {
			n = 0
		}
		if x.increment {
			env.Set(x.variable, n+1)
			em.write(n)
		} else {
			env.Set(x.variable, n-1)
			em.write(n - 1)
		}
	case *cycleNode:
		return c.renderCycle(x)
	case *ifNode:
		for _, branch := range x.branches {
			v, err := c.value(branch.value)
			if err != nil {
				return nil, err
			}
			if !falsy(toValue(v)) {
				_, err := c.renderTemplates(*branch.templates, em)
				return nil, err
			}
		}
		var elseTemplates []node
		if x.elseTemplates != nil {
			elseTemplates = *x.elseTemplates
		}
		_, err := c.renderTemplates(elseTemplates, em)
		return nil, err
	case *rawNode:
		return x.text, nil
	case *tablerowNode:
		return nil, c.renderTablerow(x, em)
	case *unlessNode:
		for _, branch := range x.branches {
			v, err := c.value(branch.value)
			if err != nil {
				return nil, err
			}
			if falsy(toValue(v)) == branch.unless {
				_, err := c.renderTemplates(*branch.templates, em)
				return nil, err
			}
		}
		_, err := c.renderTemplates(*x.elseTemplates, em)
		return nil, err
	case *breakNode:
		c.breakCalled = true
	case *continueNode:
		c.continueCalled = true
	case *echoNode:
		if x.value == nil {
			return nil, nil
		}
		v, err := c.value(x.value)
		if err != nil {
			return nil, err
		}
		em.write(toValue(v))
	case *liquidNode:
		_, err := c.renderTemplates(x.templates, em)
		return nil, err
	}
	return nil, nil
}

// toEnumerable is what a loop takes from a collection: an array, a non-empty text as itself, an object's
// [key, value] pairs.
func toEnumerable(v any) []any {
	v = toValue(v)
	switch x := v.(type) {
	case *jsArray:
		return x.items
	case string:
		if x != "" {
			return []any{x}
		}
		return nil
	}
	if isObject(v) {
		keys := objectKeys(v)
		pairs := make([]any, len(keys))
		for i, k := range keys {
			pairs[i] = newArray(k, getOwn(v, k))
		}
		return pairs
	}
	return nil
}

func (c *renderCtx) renderHash(h *hashArgs) (map[string]any, error) {
	values := map[string]any{}
	for _, name := range h.names {
		t := h.values[name]
		if t == nil {
			values[name] = true
			continue
		}
		v, err := c.evalToken(t)
		if err != nil {
			return nil, err
		}
		values[name] = v
	}
	return values, nil
}

func (c *renderCtx) renderFor(n *forNode, em *emitter) error {
	collectionValue, err := c.evalToken(n.collection)
	if err != nil {
		return err
	}
	collection := newArray(toEnumerable(collectionValue)...)
	if len(collection.items) == 0 {
		_, err := c.renderTemplates(n.elseTemplates, em)
		return err
	}
	continueKey := "continue-" + n.variable + "-" + n.collection.getText()
	scope := newScope()
	scope.vars["continue"] = c.getRegister(continueKey, jsjson.NewObject())
	c.push(scope)
	hash, err := c.renderHash(n.hash)
	c.pop()
	if err != nil {
		return err
	}
	for _, modifier := range []string{"offset", "limit", "reversed"} {
		v, ok := hash[modifier]
		if !ok || v == nil {
			continue
		}
		switch modifier {
		case "offset":
			collection = sliceArray(collection, v, nil)
		case "limit":
			collection = sliceArray(collection, 0.0, v)
		default:
			reversed := make([]any, len(collection.items))
			for i, item := range collection.items {
				reversed[len(reversed)-1-i] = item
			}
			collection = newArray(reversed...)
		}
	}
	offset := hash["offset"]
	if !truthy(offset) {
		offset = 0.0
	}
	c.registers.Set(continueKey, jsAdd(offset, float64(len(collection.items))))
	loop := &drop{kind: dropForloop, length: float64(len(collection.items)),
		name: n.variable + "-" + n.collection.getText()}
	body := newScope()
	body.vars["forloop"] = loop
	c.push(body)
	defer c.pop()
	for _, item := range collection.items {
		body.vars[n.variable] = item
		c.continueCalled, c.breakCalled = false, false
		if _, err := c.renderTemplates(n.templates, em); err != nil {
			return err
		}
		if c.breakCalled {
			break
		}
		loop.i++
	}
	c.continueCalled, c.breakCalled = false, false
	return nil
}

func (c *renderCtx) renderTablerow(n *tablerowNode, em *emitter) error {
	collectionValue, err := c.evalToken(n.collection)
	if err != nil {
		return err
	}
	collection := newArray(toEnumerable(collectionValue)...)
	args, err := c.renderHash(n.args)
	if err != nil {
		return err
	}
	offset := args["offset"]
	if !truthy(offset) {
		offset = 0.0
	}
	limit, ok := args["limit"]
	if !ok || limit == nil {
		limit = float64(len(collection.items))
	}
	collection = sliceArray(collection, offset, jsAdd(offset, limit))
	cols := args["cols"]
	if !truthy(cols) {
		cols = float64(len(collection.items))
	}
	loop := &drop{kind: dropTablerow, length: float64(len(collection.items)), cols: cols,
		name: n.variable + "-" + n.collection.getText()}
	scope := newScope()
	scope.vars["tablerowloop"] = loop
	c.push(scope)
	defer c.pop()
	for idx := 0; idx < len(collection.items); idx++ {
		scope.vars[n.variable] = collection.items[idx]
		if loop.col0() == 0 {
			if loop.row() != 1 {
				em.write("</tr>")
			}
			em.write(`<tr class="row` + numberString(loop.row()) + `">`)
		}
		em.write(`<td class="col` + numberString(loop.col0()+1) + `">`)
		if _, err := c.renderTemplates(n.templates, em); err != nil {
			return err
		}
		em.write("</td>")
		loop.i++
	}
	if len(collection.items) > 0 {
		em.write("</tr>")
	}
	return nil
}

func (c *renderCtx) renderCycle(n *cycleNode) (any, error) {
	group, err := c.evalToken(n.group)
	if err != nil {
		return nil, err
	}
	texts := make([]string, len(n.candidates))
	for i, candidate := range n.candidates {
		texts[i] = candidate.getText()
	}
	fingerprint := "cycle:" + toStr(group) + ":" + strings.Join(texts, ",")
	groupsValue := c.getRegister("cycle", jsjson.NewObject())
	groups, ok := groupsValue.(*jsjson.Object)
	if !ok {
		return nil, errRender
	}
	idxValue, _ := groups.Get(fingerprint)
	idx, _ := idxValue.(float64)
	if idxValue == nil {
		idx = 0
	}
	candidate := n.candidates[int(idx)]
	groups.Set(fingerprint, math.Mod(idx+1, float64(len(n.candidates))))
	value, err := newValue(candidate)
	if err != nil {
		return nil, errRender
	}
	v, err := c.value(value)
	if err != nil {
		return nil, err
	}
	return toValue(v), nil
}
