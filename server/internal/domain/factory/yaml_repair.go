package factory

import (
	"errors"
	"io"
	"regexp"
	"slices"
	"strconv"
	"strings"
	"unicode/utf8"

	"gopkg.in/yaml.v3"
)

// Repairs of a text libyaml refuses where the `yaml` package reads it, each taken only when the text it makes
// reads as the `yaml` package reads the original.

// repaired reads a text libyaml refused after the repairs that make it read what the `yaml` package reads:
// anchor names libyaml does not take, tabs the `yaml` package reads as white space where libyaml refuses them
// (before a comment, after an indicator), then keys left empty. Each repair is taken only when the text it
// makes is read and holds what the repair meant: every anchor renamed is an anchor or alias of the document.
func (c *composer) repaired(text string) (*yaml.Node, string, error) {
	named := c.marks.anchorNames(text)
	tabbed := withoutTabs(named)
	for _, candidate := range []string{named, tabbed} {
		attempts := []func(string) (string, *yaml.Node, error){
			func(t string) (string, *yaml.Node, error) { d, err := decodeOne(t); return t, d, err },
			withEmptyKeys,
			withFlowEmptyKeys,
		}
		for i, attempt := range attempts {
			if i == 0 && candidate == text {
				continue
			}
			changed, document, err := attempt(candidate)
			if errors.Is(err, io.EOF) && i == 0 {
				return nil, changed, err
			}
			if err == nil && c.marks.namesRead(document) {
				return document, changed, nil
			}
		}
	}
	return nil, text, errYAML
}

// namesRead reports whether every anchor name anchorNames gave is an anchor or an alias of the document.
func (p *placeholders) namesRead(document *yaml.Node) bool {
	if len(p.names) == 0 {
		return true
	}
	read := map[string]bool{}
	var walk func(n *yaml.Node)
	walk = func(n *yaml.Node) {
		if n.Anchor != "" {
			read[n.Anchor] = true
		}
		if n.Kind == yaml.AliasNode {
			read[n.Value] = true
		}
		for _, child := range n.Content {
			walk(child)
		}
	}
	walk(document)
	for k := range p.names {
		if !read[p.namePrefix+strconv.Itoa(k)+"z"] {
			return false
		}
	}
	return true
}

// withoutTabs removes the tabs that indent a comment line and turns into spaces the tabs that separate an
// indicator (`- `, `: `) from what follows, which the `yaml` package reads as white space and libyaml refuses.
func withoutTabs(text string) string {
	lines := strings.Split(text, "\n")
	// A tab-indented line inside or right after a block scalar is refused by both parsers, so it stays.
	inBlock, headerIndent := false, 0
	for i, line := range lines {
		rest := strings.TrimLeft(line, " \t")
		indent := len(line) - len(strings.TrimLeft(line, " "))
		if inBlock && rest != "" && !strings.HasPrefix(line[indent:], "\t") && indent <= headerIndent {
			inBlock = false
		}
		if blockHeader.MatchString(line) {
			inBlock, headerIndent = true, indent
			continue
		}
		if inBlock {
			continue
		}
		if (rest == "" || strings.HasPrefix(rest, "#")) && strings.Contains(line[:len(line)-len(rest)], "\t") {
			lines[i] = rest
			continue
		}
		var b strings.Builder
		quote := byte(0)
		for at := 0; at < len(line); at++ {
			ch := line[at]
			switch {
			case quote != 0:
				if ch == quote {
					quote = 0
				}
			case ch == '"' || ch == '\'':
				quote = ch
			case ch == '\t' && at >= 2 && line[at-1] == ' ' && (line[at-2] == ':' || line[at-2] == '-'):
				for at < len(line) && line[at] == '\t' {
					b.WriteByte(' ')
					at++
				}
				at--
				continue
			}
			b.WriteByte(ch)
		}
		lines[i] = b.String()
	}
	return strings.Join(lines, "\n")
}

// withFlowEmptyKeys reads a flow mapping's entry whose key is left empty (`{: value}`) as the `yaml` package
// does, the key null: each such `:` gets an explicit empty key (`? `) before it. A key added that the document
// read does not hold at that place was text of a scalar, so it is taken back and the text read again.
func withFlowEmptyKeys(text string) (string, *yaml.Node, error) {
	lines := strings.Split(text, "\n")
	type place struct{ line, at int }
	candidates := map[place]bool{}
	for i, line := range lines {
		for at := 0; at < len(line); at++ {
			if line[at] != ':' || at+1 < len(line) && strings.IndexByte(" \t,}]", line[at+1]) < 0 {
				continue
			}
			before := strings.TrimRight(line[:at], " \t")
			if before != "" && (before[len(before)-1] == '{' || before[len(before)-1] == ',') {
				candidates[place{i, at}] = true
			}
		}
	}
	for len(candidates) > 0 {
		out := make([]string, len(lines))
		columns := map[place]place{}
		for i, line := range lines {
			var b strings.Builder
			for at := 0; at < len(line); at++ {
				if candidates[place{i, at}] {
					b.WriteString("? ")
					columns[place{i + 1, utf8.RuneCountInString(b.String()) + 1}] = place{i, at}
				}
				b.WriteByte(line[at])
			}
			out[i] = b.String()
		}
		changed := strings.Join(out, "\n")
		document, err := decodeOne(changed)
		if err != nil {
			return text, nil, errYAML
		}
		keys := map[place]bool{}
		var walk func(n *yaml.Node)
		walk = func(n *yaml.Node) {
			if n.Kind == yaml.MappingNode && n.Style&yaml.FlowStyle != 0 {
				for i := 0; i+1 < len(n.Content); i += 2 {
					if key := n.Content[i]; key.Kind == yaml.ScalarNode && key.Value == "" && key.Style == 0 {
						keys[place{key.Line, key.Column}] = true
					}
				}
			}
			for _, child := range n.Content {
				walk(child)
			}
		}
		walk(document)
		missing := false
		for column, original := range columns {
			if !keys[column] {
				delete(candidates, original)
				missing = true
			}
		}
		if !missing {
			return changed, document, nil
		}
	}
	return text, nil, errYAML
}

// anchorNames gives each anchor and alias whose name libyaml does not take (anything but letters, digits, `_`
// and `-`; the `yaml` package takes any character but white space and the flow indicators) a name it takes,
// which reveal maps back wherever the text ends up in a value.
func (p *placeholders) anchorNames(text string) string {
	prefix := "m1l0anchor"
	for strings.Contains(text, prefix) {
		prefix += "x"
	}
	var b strings.Builder
	for i := 0; i < len(text); {
		c := text[i]
		start := i == 0 || strings.IndexByte(" \t\n[{,", text[i-1]) >= 0
		if (c == '&' || c == '*') && start {
			end := i + 1
			for end < len(text) && strings.IndexByte(" \t\n,[]{}", text[end]) < 0 {
				end++
			}
			name := text[i+1 : end]
			if name != "" && strings.TrimFunc(name, func(r rune) bool {
				return r == '_' || r == '-' || r >= '0' && r <= '9' || r >= 'a' && r <= 'z' || r >= 'A' && r <= 'Z'
			}) != "" {
				k := slices.Index(p.names, name)
				if k < 0 {
					k = len(p.names)
					p.names = append(p.names, name)
				}
				b.WriteByte(c)
				b.WriteString(prefix + strconv.Itoa(k) + "z")
				p.namePrefix = prefix
				p.used = true
				i = end
				continue
			}
		}
		b.WriteByte(c)
		i++
	}
	return b.String()
}

// withEmptyKeys reads a block mapping's entry whose key is left empty (a line `: value`, also after sequence
// indicators), which the `yaml` package reads as the key null and libyaml refuses: each such line gets an
// explicit empty key (`?`) before its `:`. A `:` that answers an explicit key on the line before is that key's
// value and is left alone. A key added that the document read does not hold was a line of a scalar's content,
// so it is taken back and the text read again; the text is taken once every key added is a key of it.
func withEmptyKeys(text string) (string, *yaml.Node, error) {
	lines := strings.Split(text, "\n")
	candidates := map[int]bool{}
	for i, line := range lines {
		rest := strings.TrimLeft(line, " ")
		for strings.HasPrefix(rest, "- ") {
			rest = strings.TrimLeft(rest[2:], " ")
		}
		if !strings.HasPrefix(rest, ":") || len(rest) > 1 && rest[1] != ' ' && rest[1] != '\t' {
			continue
		}
		indent := len(line) - len(strings.TrimLeft(line, " "))
		answered := false
		for j := i - 1; j >= 0; j-- {
			before := strings.TrimLeft(lines[j], " ")
			if before == "" || strings.HasPrefix(before, "#") {
				continue
			}
			answered = len(lines[j])-len(before) == indent && strings.HasPrefix(before, "?") &&
				(len(before) == 1 || before[1] == ' ' || before[1] == '\t')
			break
		}
		if !answered {
			candidates[i] = true
		}
	}
	for len(candidates) > 0 {
		var out []string
		added := map[int]int{}
		for i, line := range lines {
			if !candidates[i] {
				out = append(out, line)
				continue
			}
			column := len(line) - len(strings.TrimLeft(strings.TrimLeft(line, " -"), " "))
			column = strings.Index(line[column:], ":") + column
			out = append(out, line[:column]+"?", strings.Repeat(" ", column)+line[column:])
			added[len(out)-1] = i
		}
		changed := strings.Join(out, "\n")
		document, err := decodeOne(changed)
		if err != nil {
			return text, nil, errYAML
		}
		keys := map[int]bool{}
		var walk func(n *yaml.Node)
		walk = func(n *yaml.Node) {
			if n.Kind == yaml.MappingNode && n.Style&yaml.FlowStyle == 0 {
				for i := 0; i+1 < len(n.Content); i += 2 {
					if key := n.Content[i]; key.Kind == yaml.ScalarNode && key.Value == "" && key.Style == 0 {
						keys[key.Line] = true
					}
				}
			}
			for _, child := range n.Content {
				walk(child)
			}
		}
		walk(document)
		missing := false
		for line, original := range added {
			if !keys[line] {
				delete(candidates, original)
				missing = true
			}
		}
		if !missing {
			return changed, document, nil
		}
	}
	return text, nil, errYAML
}

// blockHeader is a line whose value is a block scalar's header.
var blockHeader = regexp.MustCompile(`(?:^|[ \t:-])[|>][0-9+-]*[ \t]*(?:#.*)?$`)
