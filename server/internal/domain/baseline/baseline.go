// Package baseline holds the pure rules of a project's harness baseline and of Milo's product evaluation: how
// two source trees differ as Milo writes changes, whether a tree is exactly a source plus changes, what text
// a path has after changes, which registered checks the harness guidance does not tell a worker how to run,
// which decision documents are Accepted, and whether review tiers pass the product evaluation. It performs no
// I/O; trees are the runtime contract's snapshots and changes the canonical store's file changes.
package baseline

import (
	"encoding/base64"
	"regexp"
	"slices"
	"strings"

	"github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/workscope"
	"github.com/haandol/milo/server/internal/js"
	"github.com/haandol/milo/server/internal/jsjson"
)

func modeOf(file *runtime.RuntimeSnapshotFile) runtime.RuntimeSnapshotFileMode {
	if file.Mode == nil {
		return runtime.The100644
	}
	return *file.Mode
}

// changedMode is the mode a published change writes: the source mode unless the change states the executable
// bit, as the Git tree writer does.
func changedMode(change cstore.FileChange, prior *runtime.RuntimeSnapshotFile) runtime.RuntimeSnapshotFileMode {
	if change.Executable == nil {
		if prior != nil {
			return modeOf(prior)
		}
		return runtime.The100644
	}
	if *change.Executable {
		return runtime.The100755
	}
	return runtime.The100644
}

func lookup(files map[string]runtime.RuntimeSnapshotFile, path string) *runtime.RuntimeSnapshotFile {
	if file, ok := files[path]; ok {
		return &file
	}
	return nil
}

// SameSourceFile reports whether two versions of a path are the same file: both absent, or the same digest,
// kind and mode, where a file without a mode is a regular non-executable file.
func SameSourceFile(prior, next *runtime.RuntimeSnapshotFile) bool {
	if prior == nil || next == nil {
		return prior == nil && next == nil
	}
	return prior.Digest == next.Digest && prior.Kind == next.Kind && modeOf(prior) == modeOf(next)
}

// ChangesBetween lists the changes that turn base into head as Milo writes them, in path order by UTF-16 code
// units: every added or changed regular file with its bytes, encoding and executable bit, and every removed
// path. Paths in leave are not compared. It reports false when either tree is incomplete or repeats a path, or
// when a changed file is not a readable regular file, so the difference cannot be stated.
func ChangesBetween(base, head runtime.RuntimeSnapshot, leave map[string]bool) ([]cstore.FileChange, bool) {
	before, after, paths, ok := comparedTrees(base, head)
	if !ok {
		return nil, false
	}
	changes := []cstore.FileChange{}
	for _, path := range paths {
		file := lookup(after, path)
		if leave[path] || SameSourceFile(lookup(before, path), file) {
			continue
		}
		if file == nil {
			changes = append(changes, cstore.FileChange{Path: path, Encoding: cstore.Utf8})
			continue
		}
		if file.Content == nil || (file.Kind != runtime.RuntimeSnapshotFileKindText && file.Kind != runtime.RuntimeSnapshotFileKindBinary) {
			return nil, false
		}
		content, executable := *file.Content, modeOf(file) == runtime.The100755
		changes = append(changes, cstore.FileChange{
			Path: path, Content: &content, Encoding: cstore.EChangeEncoding(file.Encoding), Executable: &executable,
		})
	}
	return changes, true
}

// TreeIsSourcePlusChanges reports whether tree is exactly source with changes applied: the changes between the
// two complete trees are exactly the given changes that change anything, each with the written bytes, encoding
// and mode (a mode the change does not state stays the source's). Every other file keeps its digest, kind and
// mode, and no file is added or removed beyond the changes. An incomplete tree, a repeated path on either side
// or among the changes, or an unreadable changed file never matches, so an unclear read never confirms a tree.
func TreeIsSourcePlusChanges(source runtime.RuntimeSnapshot, changes []cstore.FileChange, tree runtime.RuntimeSnapshot) bool {
	intended := map[string]cstore.FileChange{}
	for _, change := range changes {
		intended[change.Path] = change
	}
	actual, ok := ChangesBetween(source, tree, nil)
	if !ok || len(intended) != len(changes) {
		return false
	}
	before := workscope.SnapshotFilesByPath(source)
	effective := 0
	for _, change := range changes {
		if !ChangeKeepsSource(change, lookup(before, change.Path)) {
			effective++
		}
	}
	if len(actual) != effective {
		return false
	}
	for _, found := range actual {
		change, ok := intended[found.Path]
		prior := lookup(before, found.Path)
		if !ok || ChangeKeepsSource(change, prior) {
			return false
		}
		if found.Content == nil || change.Content == nil {
			if (found.Content == nil) != (change.Content == nil) {
				return false
			}
			continue
		}
		written := runtime.The100644
		if found.Executable != nil && *found.Executable {
			written = runtime.The100755
		}
		if *change.Content != *found.Content || change.Encoding != found.Encoding || changedMode(change, prior) != written {
			return false
		}
	}
	return true
}

// ChangeKeepsSource reports whether a change would leave the source file exactly as it is: the same bytes,
// encoding and mode of a regular file, or the deletion of an absent one.
func ChangeKeepsSource(change cstore.FileChange, file *runtime.RuntimeSnapshotFile) bool {
	if change.Content == nil {
		return file == nil
	}
	return file != nil && (file.Kind == runtime.RuntimeSnapshotFileKindText || file.Kind == runtime.RuntimeSnapshotFileKindBinary) &&
		file.Content != nil && *file.Content == *change.Content && string(file.Encoding) == string(change.Encoding) &&
		modeOf(file) == changedMode(change, file)
}

// text is a file's content as text: UTF-8 content as it is, and base64 content decoded as atob and TextDecoder
// decode it (whitespace ignored, padding optional, invalid UTF-8 replaced, a byte order mark dropped). Content
// that is not base64 has no text and reads as empty.
func text(content, encoding string) string {
	if encoding != string(runtime.Base64) {
		return content
	}
	data := strings.Map(func(r rune) rune {
		switch r {
		case '\t', '\n', '\f', '\r', ' ':
			return -1
		}
		return r
	}, content)
	if len(data)%4 == 0 {
		if strings.HasSuffix(data, "==") {
			data = data[:len(data)-2]
		} else if strings.HasSuffix(data, "=") {
			data = data[:len(data)-1]
		}
	}
	if len(data)%4 == 1 {
		return ""
	}
	for i := 0; i < len(data); i++ {
		if c := data[i]; !(c >= 'A' && c <= 'Z' || c >= 'a' && c <= 'z' || c >= '0' && c <= '9' || c == '+' || c == '/') {
			return ""
		}
	}
	bytes, err := base64.RawStdEncoding.DecodeString(data)
	if err != nil {
		return ""
	}
	return strings.TrimPrefix(jsjson.DecodeUTF8(bytes), "\uFEFF")
}

// ResultingText is the text of a path after the changes, or nil for a missing, deleted or unreadable file.
func ResultingText(source runtime.RuntimeSnapshot, changes []cstore.FileChange, path string) *string {
	if i := slices.IndexFunc(changes, func(change cstore.FileChange) bool { return change.Path == path }); i >= 0 {
		change := changes[i]
		if change.Content == nil {
			return nil
		}
		result := text(*change.Content, string(change.Encoding))
		return &result
	}
	file := lookup(workscope.SnapshotFilesByPath(source), path)
	if file == nil || file.Content == nil {
		return nil
	}
	result := text(*file.Content, string(file.Encoding))
	return &result
}

var shellSafe = regexp.MustCompile(`^[\w@%+=:,./-]+$`)

// commandSpellings are the ways a guide can spell a registered command: its arguments joined by spaces, plainly
// or shell-quoted, with the program as registered or by its file name.
func commandSpellings(command []string) []string {
	quote := func(argument string) string {
		if shellSafe.MatchString(argument) {
			return argument
		}
		return "'" + strings.ReplaceAll(argument, "'", `'\''`) + "'"
	}
	program := ""
	if len(command) > 0 {
		program = command[0]
	}
	segments := strings.Split(program, "/")
	named := append([]string{segments[len(segments)-1]}, command[min(1, len(command)):]...)
	var spellings []string
	for _, argv := range [][]string{command, named} {
		quoted := make([]string, len(argv))
		for i, argument := range argv {
			quoted[i] = quote(argument)
		}
		spellings = append(spellings, strings.Join(argv, " "), strings.Join(quoted, " "))
	}
	return spellings
}

// UndocumentedChecks lists, in order, the registered development checks that the harness guidance does not tell
// a worker how to run: no given document contains the command in any of its literal spellings. A missing (nil)
// document guides nothing.
func UndocumentedChecks[C cstore.DevelopmentCheck | runtime.Check](checks []C, guidance []*string) []C {
	undocumented := []C{}
	for _, check := range checks {
		documented := false
		var command []string
		switch registered := any(check).(type) {
		case cstore.DevelopmentCheck:
			command = registered.Command
		case runtime.Check:
			command = registered.Command
		}
		for _, spelling := range commandSpellings(command) {
			for _, document := range guidance {
				if document != nil && strings.Contains(*document, spelling) {
					documented = true
				}
			}
		}
		if !documented {
			undocumented = append(undocumented, check)
		}
	}
	return undocumented
}

// ReviewedDocument reports whether a path holds what an administrator reviews in a baseline beyond its analysis:
// the harness and decision documents (an AGENTS.md or AGENTS.override.md in any directory, DESIGN.md,
// docs/development.md, anything under .codex/ or .agents/ — the adr-writer settings among them — and anything
// under docs/adr/) and the factory definitions (MILO.md and anything under .milo/). Codex reads every one of the
// instruction files as guidance. A baseline reads such a file as existing material, so a change to it the
// candidate did not propose never shows as a document change or a conflict there.
func ReviewedDocument(path string) bool {
	switch path {
	case "DESIGN.md", "docs/development.md", domain.FactoryPath:
		return true
	}
	switch name := path[strings.LastIndex(path, "/")+1:]; name {
	case "AGENTS.md", "AGENTS.override.md":
		return true
	}
	for _, prefix := range []string{"docs/adr/", ".milo/", ".codex/", ".agents/"} {
		if strings.HasPrefix(path, prefix) {
			return true
		}
	}
	return false
}

// ChangedPaths lists the paths whose file differs between two trees (added, removed, or another digest, kind
// or mode), in path order by UTF-16 code units. It reports false when either tree is incomplete or repeats a
// path, so the difference cannot be stated.
func ChangedPaths(base, head runtime.RuntimeSnapshot) ([]string, bool) {
	before, after, paths, ok := comparedTrees(base, head)
	if !ok {
		return nil, false
	}
	changed := []string{}
	for _, path := range paths {
		if !SameSourceFile(lookup(before, path), lookup(after, path)) {
			changed = append(changed, path)
		}
	}
	return changed, true
}

// comparedTrees are two trees' files by path and every path either holds, in path order by UTF-16 code units.
// ok is false when either tree is incomplete or repeats a path, so the difference cannot be stated.
func comparedTrees(base, head runtime.RuntimeSnapshot) (before, after map[string]runtime.RuntimeSnapshotFile, paths []string, ok bool) {
	if !base.Complete || !head.Complete {
		return nil, nil, nil, false
	}
	before = workscope.SnapshotFilesByPath(base)
	after = workscope.SnapshotFilesByPath(head)
	if len(before) != len(base.Files) || len(after) != len(head.Files) {
		return nil, nil, nil, false
	}
	paths = make([]string, 0, len(before)+len(after))
	for path := range before {
		paths = append(paths, path)
	}
	for path := range after {
		if _, ok := before[path]; !ok {
			paths = append(paths, path)
		}
	}
	slices.SortFunc(paths, js.CompareUTF16)
	return before, after, paths, true
}

// HarnessArtifact keeps the `/init` instruction file distinguishable from Milo's additional preparation outputs.
func HarnessArtifact(path string) cstore.BaselineChangeArtifact {
	if path == "AGENTS.md" {
		return cstore.InitInstructions
	}
	return cstore.Preparation
}

var (
	accepted = regexp.MustCompile(`^Accepted\b`)
	// status reads a document's first Status section: a line starts after any line terminator (LF, CR, U+2028,
	// U+2029) and the status runs to the next one.
	status      = regexp.MustCompile(`(?m)(?:^|[\r\x{2028}\x{2029}])##[ \t]+Status[ \t]*\r?\n(?:[ \t]*\r?\n)*[ \t]*([^\n\r\x{2028}\x{2029}]+)`)
	statusMarks = regexp.MustCompile("^[*_`]+")
)

func statusLine(content string) (string, bool) {
	match := status.FindStringSubmatch(content)
	if match == nil {
		return "", false
	}
	return jsjson.Trim(statusMarks.ReplaceAllString(match[1], "")), true
}

// AcceptedDecisionPaths are the decision documents under docs/adr/ that are currently Accepted, by their own
// Status section or by the decision index. Editing or deleting one changes an approved decision, which needs
// its own decision. An index that cannot be read adds nothing beyond the records read before the point it
// stops being readable; each document's own Status section still applies.
func AcceptedDecisionPaths(snapshot runtime.RuntimeSnapshot) map[string]bool {
	paths := map[string]bool{}
	files := workscope.SnapshotFilesByPath(snapshot)
	for path, file := range files {
		if !strings.HasPrefix(path, "docs/adr/") || !strings.HasSuffix(path, ".md") || file.Content == nil {
			continue
		}
		if line, ok := statusLine(text(*file.Content, string(file.Encoding))); ok && accepted.MatchString(line) {
			paths[path] = true
		}
	}
	if index := lookup(files, workscope.MappingPath); index != nil && index.Content != nil {
		indexed(paths, text(*index.Content, string(index.Encoding)))
	}
	return paths
}

// indexed adds the paths the decision index records as Accepted with string path and status. It stops at the
// first part it cannot read as a list of records (a null category or record, decisions that are a number, a
// boolean or an object), keeping what it added before; absent decisions and a string of decisions add nothing.
func indexed(paths map[string]bool, content string) {
	mapping, err := jsjson.Parse(content)
	if err != nil || mapping == nil {
		return
	}
	object, _ := mapping.(*jsjson.Object)
	categories, _ := object.Get("categories")
	if categories == nil {
		return
	}
	for _, category := range js.ObjectValues(categories) {
		if category == nil {
			return
		}
		section, _ := category.(*jsjson.Object)
		adrs, _ := section.Get("adrs")
		var records []any
		switch v := adrs.(type) {
		case nil:
			continue
		case string:
			// Iterating a string yields its characters, none of which is a record.
			continue
		case []any:
			records = v
		default:
			// A number, a boolean or an object is not iterable.
			return
		}
		for _, record := range records {
			if record == nil {
				return
			}
			entry, _ := record.(*jsjson.Object)
			path, isPath := entry.String("path")
			state, isState := entry.String("status")
			if isPath && isState && accepted.MatchString(state) {
				paths[path] = true
			}
		}
	}
}
