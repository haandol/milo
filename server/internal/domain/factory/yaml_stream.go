package factory

import (
	"regexp"
	"strings"
)

// The `yaml` package's reading of a whole text that libyaml reads otherwise: CRLF line breaks, and the
// directives before the document.

var versionTest = regexp.MustCompile(`^\d+\.\d+$`)

// withDirectives rewrites the directives before the document as libyaml takes the ones the `yaml` package
// reads: libyaml refuses a %YAML version other than 1.1, a repeated %YAML and an unknown directive, which the
// `yaml` package reads (an unknown directive or version with a warning). Each such line becomes a comment but
// the first, which becomes `%YAML 1.1`, so the document still needs its `---`. Line breaks are LF (CRLF
// already read as LF). It refuses the directives the `yaml` package refuses (a %YAML or %TAG with another
// number of parts, a version that is no number), and a document %YAML 1.1 declares, whose YAML 1.1 schema
// is not read here.
func withDirectives(text string) (string, bool) {
	lines := strings.SplitAfter(text, "\n")
	placed, version := false, "1.2"
	for i, line := range lines {
		bare := line
		if i == 0 {
			bare = strings.TrimPrefix(bare, "\uFEFF")
		}
		bare = strings.TrimSuffix(bare, "\n")
		trimmed := strings.TrimLeft(bare, " \t")
		if trimmed == "" || trimmed[0] == '#' {
			continue
		}
		if bare[0] != '%' {
			break
		}
		parts := strings.FieldsFunc(directiveText(bare), func(r rune) bool { return r == ' ' || r == '\t' })
		switch parts[0] {
		case "%TAG":
			if len(parts) != 3 {
				return "", false
			}
			continue
		case "%YAML":
			if len(parts) != 2 {
				return "", false
			}
			switch {
			case parts[1] == "1.1" || parts[1] == "1.2":
				version = parts[1]
			case !versionTest.MatchString(parts[1]):
				return "", false
			}
		}
		replacement := "#"
		if !placed {
			replacement, placed = "%YAML 1.1", true
		}
		prefix := line[:len(line)-len(strings.TrimPrefix(line, "\uFEFF"))]
		lines[i] = prefix + replacement + line[len(strings.TrimSuffix(line, "\n")):]
	}
	if version == "1.1" {
		return "", false
	}
	return strings.Join(lines, ""), true
}

// directiveText is a directive line as the `yaml` package's lexer takes it: up to a comment that white space
// precedes, without the white space at its end.
func directiveText(line string) string {
	for at := strings.IndexByte(line, '#'); at != -1; {
		if at > 0 && (line[at-1] == ' ' || line[at-1] == '\t') {
			line = line[:at]
			break
		}
		next := strings.IndexByte(line[at+1:], '#')
		if next == -1 {
			break
		}
		at += 1 + next
	}
	return strings.TrimRight(line, " \t")
}
