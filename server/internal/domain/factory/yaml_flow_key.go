package factory

import (
	"strings"

	"gopkg.in/yaml.v3"
)

// flowKeyRefused reports whether the `yaml` package refuses the pair at index i of a block mapping ("Map
// comment with trailing content"): a flow collection written as an implicit key after a pair with a value,
// when white space, a blank line or a comment separates it from that value. Its parser keeps that white space
// as an item of its own once a pair has a value, and a flow collection starting a key adds another item
// instead of taking it. A value that ends in a block scalar takes the indentation of the line after it.
func (c *composer) flowKeyRefused(mapping *yaml.Node, i int) bool {
	key := mapping.Content[i]
	if i < 2 || (key.Kind != yaml.SequenceNode && key.Kind != yaml.MappingNode) || key.Style&yaml.FlowStyle == 0 {
		return false
	}
	line := key.Line - 1
	if line < 1 || line >= len(c.lines) || key.Column-1 > len(c.lines[line]) {
		return false
	}
	for _, r := range c.lines[line][:key.Column-1] {
		if r != ' ' {
			// An explicit key, or a key on the line of a sequence entry.
			return false
		}
	}
	last := mapping.Content[i-1]
	for last.Style&yaml.FlowStyle == 0 && (last.Kind == yaml.MappingNode || last.Kind == yaml.SequenceNode) &&
		len(last.Content) > 0 {
		last = last.Content[len(last.Content)-1]
	}
	block := last.Kind == yaml.ScalarNode && last.Style&(yaml.LiteralStyle|yaml.FoldedStyle) != 0
	if last.Kind == yaml.ScalarNode && !block && last.Value == "" &&
		last.Style&(yaml.DoubleQuotedStyle|yaml.SingleQuotedStyle) == 0 {
		// No value: the white space belongs to the pair still open.
		return false
	}
	previous := string(c.lines[line-1])
	trimmed := strings.TrimLeft(previous, " \t")
	indent := len(previous) - len(trimmed)
	blank := trimmed == ""
	comment := strings.HasPrefix(trimmed, "#")
	if block {
		return blank || (comment && indent <= key.Column-1)
	}
	return key.Column > 1 || blank || comment
}
