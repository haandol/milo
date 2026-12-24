package factory

import (
	"errors"
	"io"
	"math"
	"math/big"
	"regexp"
	"strconv"
	"strings"

	"gopkg.in/yaml.v3"

	"github.com/haandol/milo/server/internal/js"
	"github.com/haandol/milo/server/internal/jsjson"
)

// YAML is read as the TypeScript server reads it with the `yaml` package's parse: YAML 1.2's core schema, one
// document, no repeated key, and no more alias expansions than the options allow (the front matter none of a
// node that holds a scalar). gopkg.in/yaml.v3 parses the text into nodes; everything the `yaml` package
// decides past the syntax (scalar resolution, tags, keys, aliases, documents) is decided here, its way.

var errYAML = errors.New("text is no YAML the yaml package reads")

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
	// The YAML 1.1 timestamp a !!timestamp tag reads.
	timestampTest = regexp.MustCompile(`^([0-9]{4})-([0-9]{1,2})-([0-9]{1,2})` +
		`(?:(?:t|T|[ \t]+)([0-9]{1,2}):([0-9]{1,2}):([0-9]{1,2}(\.[0-9]+)?)` +
		`(?:[ \t]*(Z|[-+][012]?[0-9](?::[0-9]{2})?))?)?$`)
)

const yamlTag = "tag:yaml.org,2002:"

// anchorData is what the `yaml` package keeps of an anchored node while it converts the document: its value
// and the counts that limit its expansions.
type anchorData struct {
	value      any
	count      int
	aliasCount int
	resolved   bool
	// building is set while a list's items are read; an alias of it meanwhile is a selfReference.
	building       bool
	selfReferenced bool
}

// selfReference stands for the list an alias inside it names until the list is complete.
type selfReference struct{ node *yaml.Node }

// symbol is the value a `!!merge` tag gives a scalar: a JavaScript symbol.
type symbol struct{}

type composer struct {
	marks   placeholders
	lines   [][]rune
	anchors map[*yaml.Node]*anchorData
	// maxAliasCount is the `yaml` package's option of the name; negative for no limit.
	maxAliasCount int
}

// readYAML parses front matter as the definition parser does, into a JavaScript value: nil for a document with
// no content.
func readYAML(front string) (any, error) { return ReadYAML(front, DefinitionYAML) }

// read parses a text into a JavaScript value: nil for a document with no content.
func read(source string, options YAMLOptions) (any, error) {
	c := &composer{anchors: map[*yaml.Node]*anchorData{}, maxAliasCount: options.MaxAliasCount}
	// A CRLF reads as one line break, as an LF does.
	source = strings.ReplaceAll(source, "\r\n", "\n")
	source, ok := withDirectives(source)
	if !ok {
		return nil, errYAML
	}
	// The `yaml` package reads the end of the text as the end of a line, a last line of only white space as
	// none; libyaml ends a block scalar at the end of the text without its line break.
	if !strings.HasSuffix(source, "\n") {
		if last := strings.LastIndexByte(source, '\n'); strings.Trim(source[last+1:], " \t") == "" {
			source = source[:last+1]
		} else {
			source += "\n"
		}
	}
	text, ok := c.marks.hide(source)
	if !ok {
		return nil, errYAML
	}
	document, err := decodeOne(text)
	if err != nil && !errors.Is(err, io.EOF) {
		document, text, err = c.repaired(text)
	}
	if errors.Is(err, io.EOF) {
		return nil, nil
	}
	if err != nil {
		return nil, errYAML
	}
	c.lines = splitLines(text)
	if document.Kind != yaml.DocumentNode || len(document.Content) == 0 {
		return nil, nil
	}
	root := document.Content[0]
	if err := c.check(root, 0); err != nil {
		return nil, err
	}
	if !c.flowIndented(root, 0, false) {
		return nil, errYAML
	}
	return c.value(root)
}

// decodeOne parses the one document of a text: io.EOF when it holds none, an error when it holds a second one
// or text the parser cannot read.
func decodeOne(text string) (*yaml.Node, error) {
	decoder := yaml.NewDecoder(strings.NewReader(text))
	var document yaml.Node
	if err := decoder.Decode(&document); err != nil {
		return nil, err
	}
	var next yaml.Node
	if err := decoder.Decode(&next); !errors.Is(err, io.EOF) {
		return nil, errYAML
	}
	return &document, nil
}

func splitLines(text string) [][]rune {
	text = strings.ReplaceAll(text, "\r\n", "\n")
	text = strings.ReplaceAll(text, "\r", "\n")
	parts := strings.Split(text, "\n")
	lines := make([][]rune, len(parts))
	for i, part := range parts {
		for j := 0; j < len(part); {
			r, size := jsjson.DecodeRune(part, j)
			j += size
			lines[i] = append(lines[i], r)
		}
	}
	return lines
}

// tagName is the full name of a node's explicit tag, "!" for the non-specific tag, or "" for none.
func (c *composer) tagName(n *yaml.Node) string {
	if n.Style&yaml.TaggedStyle != 0 {
		tag := n.Tag
		if strings.HasPrefix(tag, "!!") {
			return yamlTag + tag[2:]
		}
		return tag
	}
	if c.nonSpecific(n) {
		return "!"
	}
	return ""
}

// nonSpecific reports whether the node's properties, where the parser marks the node's start, hold the
// non-specific tag `!`, which gopkg.in/yaml.v3 drops.
func (c *composer) nonSpecific(n *yaml.Node) bool {
	line, column := n.Line-1, n.Column-1
	if line < 0 || line >= len(c.lines) || column < 0 || column >= len(c.lines[line]) {
		return false
	}
	runes := c.lines[line][column:]
	for len(runes) > 0 && (runes[0] == '&' || runes[0] == '!') {
		end := 0
		for end < len(runes) && runes[end] != ' ' && runes[end] != '\t' {
			end++
		}
		if runes[0] == '!' && end == 1 {
			return true
		}
		runes = runes[end:]
		for len(runes) > 0 && (runes[0] == ' ' || runes[0] == '\t') {
			runes = runes[1:]
		}
	}
	return false
}

// maxDepth is the deepest nesting of collections read. The `yaml` package reads nesting recursively until
// Node.js's call stack runs out, from about 1,100 to 1,700 levels depending on the collections and the run;
// below 1,000 it always reads it.
const maxDepth = 1000

// check finds what the `yaml` package refuses while it composes the document, before any value is made: a
// repeated key, a tag that cannot apply, and nesting past maxDepth.
func (c *composer) check(n *yaml.Node, depth int) error {
	if depth > maxDepth {
		return errYAML
	}
	switch n.Kind {
	case yaml.AliasNode:
		// The `yaml` package reads a colon right after an alias as part of its name, which names no anchor.
		if line, at := n.Line-1, n.Column+len([]rune(n.Value)); line >= 0 && line < len(c.lines) &&
			at < len(c.lines[line]) && c.lines[line][at] == ':' {
			return errYAML
		}
	case yaml.MappingNode:
		var keys []*yaml.Node
		for i := 0; i+1 < len(n.Content); i += 2 {
			key := n.Content[i]
			if n.Style&yaml.FlowStyle == 0 && c.flowKeyRefused(n, i) {
				return errYAML
			}
			for _, earlier := range keys {
				if c.sameKey(earlier, key) {
					return errYAML
				}
			}
			keys = append(keys, key)
		}
	}
	for _, child := range n.Content {
		if err := c.check(child, depth+1); err != nil {
			return err
		}
	}
	return nil
}

// sameKey is the `yaml` package's uniqueKeys test: the same node, or two scalars whose values are ===.
func (c *composer) sameKey(a, b *yaml.Node) bool {
	if a == b {
		return true
	}
	if a.Kind != yaml.ScalarNode || b.Kind != yaml.ScalarNode {
		return false
	}
	x, errA := c.scalar(a)
	y, errB := c.scalar(b)
	if errA != nil || errB != nil {
		return false
	}
	return js.StrictEqual(x, y)
}

// value converts a node as the `yaml` package's toJS does.
func (c *composer) value(n *yaml.Node) (any, error) {
	if n.Kind == yaml.AliasNode {
		return c.alias(n)
	}
	if n.Anchor == "" {
		return c.convert(n, nil)
	}
	data := &anchorData{count: 1}
	c.anchors[n] = data
	return c.convert(n, data)
}

// created records the value of an anchored node as soon as it exists, before its children are converted.
func created(data *anchorData, value any) {
	if data != nil && !data.resolved {
		data.value, data.resolved = value, true
	}
}

func (c *composer) alias(n *yaml.Node) (any, error) {
	source := n.Alias
	if source == nil {
		return nil, errYAML
	}
	data := c.anchors[source]
	if data == nil {
		if _, err := c.value(source); err != nil {
			return nil, err
		}
		data = c.anchors[source]
	}
	if data == nil || !data.resolved {
		return nil, errYAML
	}
	if c.maxAliasCount >= 0 {
		data.count++
		if data.aliasCount == 0 {
			data.aliasCount = c.aliasCount(source)
		}
		if data.count*data.aliasCount > c.maxAliasCount {
			return nil, errYAML
		}
	}
	if data.building {
		// An alias inside the list it names: the list itself, once it is complete.
		data.selfReferenced = true
		return &selfReference{source}, nil
	}
	return data.value, nil
}

// aliasCount is the `yaml` package's getAliasCount: 1 for a scalar, the largest of a collection's items.
func (c *composer) aliasCount(n *yaml.Node) int {
	switch n.Kind {
	case yaml.AliasNode:
		if data := c.anchors[n.Alias]; data != nil {
			return data.count * data.aliasCount
		}
		return 0
	case yaml.MappingNode, yaml.SequenceNode:
		count := 0
		for _, child := range n.Content {
			count = max(count, c.aliasCount(child))
		}
		return count
	}
	return 1
}

func (c *composer) convert(n *yaml.Node, data *anchorData) (any, error) {
	switch n.Kind {
	case yaml.ScalarNode:
		v, err := c.scalar(n)
		created(data, v)
		return v, err
	case yaml.SequenceNode:
		return c.sequence(n, data)
	case yaml.MappingNode:
		return c.mapping(n, data)
	}
	return nil, errYAML
}

func (c *composer) sequence(n *yaml.Node, data *anchorData) (any, error) {
	switch c.tagName(n) {
	case yamlTag + "omap":
		if _, err := c.pairs(n); err != nil {
			return nil, err
		}
		v := &opaque{class: "Map"}
		created(data, v)
		return v, nil
	case yamlTag + "pairs":
		return c.pairsValue(n, data)
	}
	items := make([]any, 0, len(n.Content))
	created(data, items)
	if data != nil {
		data.building = true
	}
	for _, child := range n.Content {
		v, err := c.value(child)
		if err != nil {
			return nil, err
		}
		items = append(items, v)
	}
	if data != nil {
		data.building = false
		data.value = items
		if data.selfReferenced {
			resolveSelf(items, n, items, map[any]bool{})
		}
	}
	return items, nil
}

// resolveSelf puts a complete list in place of each selfReference to it inside value.
func resolveSelf(value any, node *yaml.Node, list []any, seen map[any]bool) {
	switch v := value.(type) {
	case []any:
		if len(v) > 0 {
			if seen[&v[0]] {
				return
			}
			seen[&v[0]] = true
		}
		for i, item := range v {
			if ref, ok := item.(*selfReference); ok && ref.node == node {
				v[i] = list
				continue
			}
			resolveSelf(item, node, list, seen)
		}
	case *jsjson.Object:
		if seen[v] {
			return
		}
		seen[v] = true
		for _, key := range v.Keys() {
			item, _ := v.Get(key)
			if ref, ok := item.(*selfReference); ok && ref.node == node {
				v.Set(key, list)
				continue
			}
			resolveSelf(item, node, list, seen)
		}
	}
}

// pairs reads a sequence a !!omap or !!pairs tag names as key and value pairs: each item a mapping of at most
// one pair, or a node that is a key without a value.
func (c *composer) pairs(n *yaml.Node) ([][2]*yaml.Node, error) {
	var result [][2]*yaml.Node
	for _, item := range n.Content {
		switch {
		case item.Kind == yaml.MappingNode && len(item.Content) > 2:
			return nil, errYAML
		case item.Kind == yaml.MappingNode && len(item.Content) == 2:
			result = append(result, [2]*yaml.Node{item.Content[0], item.Content[1]})
		case item.Kind == yaml.MappingNode:
			result = append(result, [2]*yaml.Node{nil, nil})
		default:
			result = append(result, [2]*yaml.Node{item, nil})
		}
	}
	if c.tagName(n) == yamlTag+"omap" {
		for i, pair := range result {
			for _, earlier := range result[:i] {
				if pair[0] != nil && earlier[0] != nil && pair[0].Kind == yaml.ScalarNode &&
					earlier[0].Kind == yaml.ScalarNode && c.sameKey(pair[0], earlier[0]) {
					return nil, errYAML
				}
			}
		}
	}
	return result, nil
}

func (c *composer) pairsValue(n *yaml.Node, data *anchorData) (any, error) {
	pairs, err := c.pairs(n)
	if err != nil {
		return nil, err
	}
	items := make([]any, 0, len(pairs))
	created(data, items)
	for _, pair := range pairs {
		object := jsjson.NewObject()
		if err := c.addPair(object, pair[0], pair[1]); err != nil {
			return nil, err
		}
		items = append(items, object)
	}
	if data != nil {
		data.value = items
	}
	return items, nil
}

func (c *composer) mapping(n *yaml.Node, data *anchorData) (any, error) {
	if c.tagName(n) == yamlTag+"set" {
		for i := 1; i < len(n.Content); i += 2 {
			if v := n.Content[i]; v.Kind != yaml.ScalarNode || !c.isNull(v) {
				return nil, errYAML
			}
		}
		v := &opaque{class: "Set"}
		created(data, v)
		return v, nil
	}
	object := jsjson.NewObject()
	created(data, object)
	for i := 0; i+1 < len(n.Content); i += 2 {
		if err := c.addPair(object, n.Content[i], n.Content[i+1]); err != nil {
			return nil, err
		}
	}
	return object, nil
}

func (c *composer) isNull(n *yaml.Node) bool {
	v, err := c.scalar(n)
	return err == nil && v == nil
}

// addPair sets a pair on an object as the `yaml` package's addPairToJSMap does: the key becomes a string (null
// the empty string, a collection its flow YAML), and a repeated string keeps its first place.
func (c *composer) addPair(object *jsjson.Object, keyNode, valueNode *yaml.Node) error {
	var key any
	if keyNode != nil {
		var err error
		if key, err = c.value(keyNode); err != nil {
			return err
		}
	}
	if _, ok := key.(symbol); ok {
		return c.merge(object, valueNode)
	}
	var name string
	switch k := key.(type) {
	case nil:
		name = ""
	case string:
		name = k
	case float64:
		name = numberString(k)
	case bool:
		name = strconv.FormatBool(k)
	default:
		name = c.flow(keyNode)
	}
	var value any
	if valueNode != nil {
		var err error
		if value, err = c.value(valueNode); err != nil {
			return err
		}
	}
	object.Set(name, value)
	return nil
}

// merge adds the keys of the mappings a `!!merge` key names (a mapping, an alias of one, or a list of them)
// that the object does not have yet, as the `yaml` package's merge does: the aliases resolve without counting,
// and each key becomes String(key).
func (c *composer) merge(object *jsjson.Object, value *yaml.Node) error {
	if value == nil {
		return errYAML
	}
	if value.Kind == yaml.AliasNode {
		value = value.Alias
	}
	sources := []*yaml.Node{value}
	if value.Kind == yaml.SequenceNode {
		sources = value.Content
	}
	for _, source := range sources {
		if source.Kind == yaml.AliasNode {
			source = source.Alias
		}
		if source == nil || source.Kind != yaml.MappingNode {
			return errYAML
		}
		var keys []string
		values := map[string]any{}
		for i := 0; i+1 < len(source.Content); i += 2 {
			key, err := c.value(source.Content[i])
			if err != nil {
				return err
			}
			item, err := c.value(source.Content[i+1])
			if err != nil {
				return err
			}
			name := jsString(key)
			if _, ok := values[name]; !ok {
				keys = append(keys, name)
			}
			values[name] = item
		}
		for _, name := range keys {
			if !object.Has(name) {
				object.Set(name, values[name])
			}
		}
	}
	return nil
}

// jsString is String(v).
func jsString(v any) string {
	switch v := v.(type) {
	case nil:
		return "null"
	case string:
		return v
	case bool:
		return strconv.FormatBool(v)
	case float64:
		return numberString(v)
	case []any:
		parts := make([]string, len(v))
		for i, item := range v {
			if item != nil {
				parts[i] = jsString(item)
			}
		}
		return strings.Join(parts, ",")
	case symbol:
		return "Symbol(<<)"
	}
	return "[object Object]"
}

// scalar resolves a scalar as the core schema does: a plain scalar by the schema's tests, a quoted or block
// scalar as a string, and an explicitly tagged one by its tag.
func (c *composer) scalar(n *yaml.Node) (any, error) {
	value := c.marks.reveal(n.Value)
	tag := c.tagName(n)
	plain := n.Style&(yaml.DoubleQuotedStyle|yaml.SingleQuotedStyle|yaml.LiteralStyle|yaml.FoldedStyle) == 0
	switch {
	case tag == "":
		if !plain {
			return value, nil
		}
		return resolvePlain(value), nil
	case tag == "!" || tag == yamlTag+"str":
		return value, nil
	case tag == yamlTag+"null" && nullTest.MatchString(value):
		return nil, nil
	case tag == yamlTag+"bool" && boolTest.MatchString(value):
		return value[0] == 't' || value[0] == 'T', nil
	case tag == yamlTag+"int" && (intOctTest.MatchString(value) || intTest.MatchString(value) || intHexTest.MatchString(value)):
		return resolvePlain(value), nil
	case tag == yamlTag+"float" && (floatNaNTest.MatchString(value) || floatExpTest.MatchString(value) || floatTest.MatchString(value)):
		return resolvePlain(value), nil
	case tag == yamlTag+"merge":
		return symbol{}, nil
	case tag == yamlTag+"binary":
		return &opaque{class: "Buffer", bytes: js.DecodeBase64(value)}, nil
	case tag == yamlTag+"timestamp":
		if !timestampTest.MatchString(value) {
			return nil, errYAML
		}
		return &opaque{class: "Date"}, nil
	}
	// An unresolved tag: the value stays a string.
	return value, nil
}

// resolvePlain is the core schema's reading of a plain scalar.
func resolvePlain(s string) any {
	switch {
	case nullTest.MatchString(s):
		return nil
	case boolTest.MatchString(s):
		return s[0] == 't' || s[0] == 'T'
	case intOctTest.MatchString(s):
		return parseInteger(s[2:], 8)
	case intTest.MatchString(s):
		f, _ := strconv.ParseFloat(s, 64)
		return f
	case intHexTest.MatchString(s):
		return parseInteger(s[2:], 16)
	case floatNaNTest.MatchString(s):
		switch {
		case strings.HasSuffix(strings.ToLower(s), "nan"):
			return math.NaN()
		case s[0] == '-':
			return math.Inf(-1)
		}
		return math.Inf(1)
	case floatExpTest.MatchString(s), floatTest.MatchString(s):
		f, _ := strconv.ParseFloat(s, 64)
		return f
	}
	return s
}

// parseInteger is parseInt(digits, radix), rounded to the nearest double as JavaScript rounds it.
func parseInteger(digits string, radix int) float64 {
	n, _ := new(big.Int).SetString(digits, radix)
	f, _ := new(big.Float).SetInt(n).Float64()
	return f
}
