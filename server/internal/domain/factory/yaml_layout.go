package factory

import (
	"strings"

	"gopkg.in/yaml.v3"
)

// The `yaml` package's indentation rules for flow collections and quoted scalars that continue on more lines,
// which libyaml does not apply.

// flowIndented applies the `yaml` package's rule for a flow collection inside a block collection: each line it
// continues on is indented past the block item that holds it (indentNext), except a line that closes the
// outermost collection one column less indented, and no line is a document marker.
func (c *composer) flowIndented(n *yaml.Node, indentNext int, inFlow bool) bool {
	switch {
	case n.Kind == yaml.MappingNode && n.Style&yaml.FlowStyle == 0:
		for i := 0; i+1 < len(n.Content); i += 2 {
			key := n.Content[i]
			if !c.flowIndented(key, key.Column, false) || !c.flowIndented(n.Content[i+1], key.Column, false) {
				return false
			}
		}
		return true
	case n.Kind == yaml.SequenceNode && n.Style&yaml.FlowStyle == 0:
		for _, item := range n.Content {
			if !c.flowIndented(item, n.Column, false) {
				return false
			}
		}
		return true
	case n.Kind == yaml.MappingNode || n.Kind == yaml.SequenceNode:
		if !inFlow && !c.flowLines(n.Line-1, n.Column-1, indentNext) {
			return false
		}
		for _, child := range n.Content {
			if !c.flowIndented(child, indentNext, true) {
				return false
			}
		}
		return true
	case n.Kind == yaml.ScalarNode && n.Style&(yaml.DoubleQuotedStyle|yaml.SingleQuotedStyle) != 0:
		return c.quotedLines(n.Line-1, n.Column-1, indentNext)
	}
	return true
}

// quotedLines applies the `yaml` package's rule for a quoted scalar that continues on more lines: each line
// that is not blank is indented as far as indentNext, and at the top level no line is a document marker.
func (c *composer) quotedLines(line, column, indentNext int) bool {
	if line < 0 || line >= len(c.lines) {
		return true
	}
	runes := c.lines[line]
	for column < len(runes) && runes[column] != '"' && runes[column] != '\'' {
		column++
	}
	if column >= len(runes) {
		return true
	}
	end, _, ok := c.skipQuoted(line, column)
	if !ok {
		return true
	}
	for l := line + 1; l <= end; l++ {
		runes := c.lines[l]
		indent := 0
		for indent < len(runes) && runes[indent] == ' ' {
			indent++
		}
		if indentNext > 0 {
			if indent < len(runes) && indent < indentNext {
				return false
			}
			continue
		}
		if len(runes) >= 3 && (string(runes[:3]) == "---" || string(runes[:3]) == "...") &&
			(len(runes) == 3 || runes[3] == ' ' || runes[3] == '\t') {
			return false
		}
	}
	return true
}

// flowLines scans a flow collection from its node's start to its closing indicator.
func (c *composer) flowLines(line, column, indentNext int) bool {
	depth := 0
	started := false
	// scalarStart is whether the next character that is not white space begins a node, so a quote there opens
	// a quoted scalar; a quote inside a plain scalar (`it's`) is content.
	scalarStart, afterQuoted := false, false
	for ; line < len(c.lines); line, column = line+1, 0 {
		runes := c.lines[line]
		if started {
			indent := 0
			for indent < len(runes) && runes[indent] == ' ' {
				indent++
			}
			rest := indent
			for rest < len(runes) && (runes[rest] == ' ' || runes[rest] == '\t') {
				rest++
			}
			if rest < len(runes) && runes[rest] != '#' {
				marker := indent == 0 && len(runes) >= 3 && (string(runes[:3]) == "..." || string(runes[:3]) == "---") &&
					(len(runes) == 3 || runes[3] == ' ' || runes[3] == '\t')
				closing := indent == indentNext-1 && depth == 1 && (runes[rest] == ']' || runes[rest] == '}')
				if (indent < indentNext || marker) && !closing {
					return false
				}
			}
			column = rest
		}
		for i := column; i < len(runes); i++ {
			quoted := false
			switch r := runes[i]; {
			case r == ' ' || r == '\t':
				quoted = afterQuoted
			case r == '[' || r == '{':
				depth++
				started, scalarStart = true, true
			case (r == ']' || r == '}') && started:
				depth--
				if depth == 0 {
					return true
				}
				scalarStart = false
			case r == '#' && (i == 0 || runes[i-1] == ' ' || runes[i-1] == '\t'):
				i = len(runes)
			case r == ',' && started:
				scalarStart = true
			case (r == ':' || r == '?') && started:
				// An indicator only before white space, the line's end or a flow indicator, or a `:` after a
				// quoted key; otherwise part of a plain scalar.
				scalarStart = i+1 == len(runes) || strings.ContainsRune(" \t,[]{}", runes[i+1]) || (r == ':' && afterQuoted)
			case (r == '"' || r == '\'') && started && scalarStart:
				end, next, ok := c.skipQuoted(line, i)
				if !ok {
					return true
				}
				if end != line {
					line, i = end, next-1
					runes = c.lines[line]
				} else {
					i = next - 1
				}
				scalarStart, quoted = false, true
			default:
				scalarStart = false
			}
			afterQuoted = quoted
		}
	}
	return true
}

// skipQuoted finds the end of a quoted scalar starting at (line, i): the line and the index after its closing
// quote.
func (c *composer) skipQuoted(line, i int) (int, int, bool) {
	quote := c.lines[line][i]
	i++
	for ; line < len(c.lines); line, i = line+1, 0 {
		runes := c.lines[line]
		for ; i < len(runes); i++ {
			switch {
			case quote == '"' && runes[i] == '\\':
				i++
			case runes[i] == quote && quote == '\'' && i+1 < len(runes) && runes[i+1] == '\'':
				i++
			case runes[i] == quote:
				return line, i + 1, true
			}
		}
	}
	return 0, 0, false
}
