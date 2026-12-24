package modelcalls

import (
	"math"
	"regexp"
	"strconv"
	"strings"
)

// exitCodeLine is the line of a tool's text answer that reports how its command exited, as Codex writes it in
// the header before the command's output.
var exitCodeLine = regexp.MustCompile(`^(?:Exit code:|Process exited with code) (-?[0-9]{1,10})$`)

// headerLines is the most lines of a text answer read for its exit code; the header ends at its `Output:`
// line, and nothing after it, the command's own output, is read.
const headerLines = 8

// exitCode is the exit code a tool's answer reports, nil when it reports none: the `metadata.exit_code` (or
// `exit_code`) of a structured answer, or the exit code line of a text answer's header.
func exitCode(raw any, output string) *int64 {
	structured := raw
	if s, ok := raw.(string); ok {
		structured = nil
		if strings.HasPrefix(strings.TrimLeft(s, " \t\r\n"), "{") {
			if parsed, err := parseJSON(s); err == nil {
				structured = parsed
			}
		}
	}
	if _, ok := structured.(*object); ok {
		for _, value := range []any{property(property(structured, "metadata"), "exit_code"), property(structured, "exit_code")} {
			if code, ok := integer(value); ok {
				return &code
			}
		}
		return nil
	}
	lines := strings.Split(output, "\n")
	for _, line := range lines[:min(len(lines), headerLines)] {
		line = strings.TrimRight(line, "\r")
		if line == "Output:" {
			break
		}
		if match := exitCodeLine.FindStringSubmatch(line); match != nil {
			if code, err := strconv.ParseInt(match[1], 10, 64); err == nil && code >= math.MinInt32 && code <= math.MaxUint32 {
				return &code
			}
		}
	}
	return nil
}

// integer is a number that is an exit code: an integer within 32 bits, signed or not.
func integer(value any) (int64, bool) {
	f, ok := value.(float64)
	if !ok || f != math.Trunc(f) || f < math.MinInt32 || f > math.MaxUint32 {
		return 0, false
	}
	return int64(f), true
}

const (
	beginPatch = "*** Begin Patch"
	endPatch   = "*** End Patch"
)

// changedFiles are the files a tool call's patch changes, within ChangedFilesMax listed files of at most
// PathMax characters, and how many more it changes. A patch is the `apply_patch` envelope, which a call of
// the apply_patch tool or a shell command carries in its arguments; a call without one, or whose patch cannot
// be read, changes none.
func changedFiles(raw any, arguments string) ([]File, int64) {
	candidates := []string{arguments}
	if s, ok := raw.(string); ok && strings.Contains(s, beginPatch) {
		if parsed, err := parseJSON(s); err == nil {
			candidates = append(candidates, leaves(parsed)...)
		}
	} else if !ok {
		candidates = append(candidates, leaves(raw)...)
	}
	for _, candidate := range candidates {
		if !strings.Contains(candidate, beginPatch) {
			continue
		}
		if files, ok := parsePatch(candidate); ok {
			return bounded(files)
		}
	}
	return nil, 0
}

// leaves are the strings a JSON value holds, in order.
func leaves(value any) []string {
	switch v := value.(type) {
	case string:
		return []string{v}
	case []any:
		var result []string
		for _, element := range v {
			result = append(result, leaves(element)...)
		}
		return result
	case *object:
		var result []string
		for _, key := range v.keys {
			result = append(result, leaves(v.values[key])...)
		}
		return result
	}
	return nil
}

func bounded(files []File) ([]File, int64) {
	var listed []File
	var omitted int64
	for _, file := range files {
		long := len(file.Path) > PathMax && length(file.Path) > PathMax ||
			file.MovedTo != nil && len(*file.MovedTo) > PathMax && length(*file.MovedTo) > PathMax
		if long || len(listed) == ChangedFilesMax {
			omitted++
			continue
		}
		listed = append(listed, file)
	}
	return listed, omitted
}

// parsePatch reads the files a patch envelope changes and the lines it adds and removes from each: from
// `*** Begin Patch` to `*** End Patch`, `*** Add File:` followed by added lines, `*** Delete File:`, and
// `*** Update File:` with an optional `*** Move to:` and hunks of `@@` headers, context, removed and added
// lines. It reports false for anything else.
func parsePatch(text string) ([]File, bool) {
	body := text[strings.Index(text, beginPatch)+len(beginPatch):]
	end := strings.Index(body, endPatch)
	if end < 0 {
		return nil, false
	}
	body = strings.ReplaceAll(body[:end], "\r\n", "\n")
	lines := strings.Split(body, "\n")
	// The rest of the begin line, and the text before the end marker on its line, are blank.
	if strings.TrimSpace(lines[0]) != "" || strings.TrimSpace(lines[len(lines)-1]) != "" {
		return nil, false
	}
	lines = lines[1 : len(lines)-1]
	var files []File
	var current *File
	hunks := false
	header := func(line, marker string) (string, bool) {
		if !strings.HasPrefix(line, marker) {
			return "", false
		}
		return strings.TrimSpace(line[len(marker):]), true
	}
	for _, line := range lines {
		if path, ok := header(line, "*** Add File:"); ok {
			files, current, hunks = append(files, File{Path: path, Change: Added}), nil, false
		} else if path, ok := header(line, "*** Delete File:"); ok {
			files, current, hunks = append(files, File{Path: path, Change: Deleted}), nil, false
		} else if path, ok := header(line, "*** Update File:"); ok {
			files, current, hunks = append(files, File{Path: path, Change: Updated}), nil, false
		} else if path, ok := header(line, "*** Move to:"); ok {
			if current == nil || current.Change != Updated || current.MovedTo != nil || hunks || path == "" {
				return nil, false
			}
			current.MovedTo = &path
			continue
		} else {
			if current == nil {
				if strings.TrimSpace(line) == "" {
					continue
				}
				return nil, false
			}
			switch {
			case current.Change == Deleted && strings.TrimSpace(line) == "":
			case current.Change == Added && strings.HasPrefix(line, "+"):
				current.Added++
			case current.Change == Updated && (strings.HasPrefix(line, "@@") || line == "*** End of File" ||
				line == "" || strings.HasPrefix(line, " ")):
				hunks = true
			case current.Change == Updated && strings.HasPrefix(line, "-"):
				current.Removed++
				hunks = true
			case current.Change == Updated && strings.HasPrefix(line, "+"):
				current.Added++
				hunks = true
			default:
				return nil, false
			}
			continue
		}
		current = &files[len(files)-1]
		if current.Path == "" {
			return nil, false
		}
	}
	return files, len(files) > 0
}
