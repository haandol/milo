package reviewdomain

import (
	"strings"

	"github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/js"
	"github.com/haandol/milo/server/internal/jsjson"
)

// externalReferences are the external references content at path makes in every registered inline form its
// file name allows.
func externalReferences(path, content string) map[string]bool {
	found := map[string]bool{}
	for _, form := range InlineDeclarations {
		if form.Applies(path) {
			for _, reference := range form.References(content) {
				found[reference] = true
			}
		}
	}
	return found
}

// contentOf is a text file's content; false when it is unreadable, and "" when the entry holds no text
// (binary, links).
func contentOf(file *SourceFile) (string, bool) {
	if file.Kind != runtime.RuntimeSnapshotFileKindText {
		return "", true
	}
	if file.Content == nil {
		return "", false
	}
	if file.Encoding == runtime.Base64 {
		return jsjson.DecodeUTF8(js.DecodeBase64(*file.Content)), true
	}
	return *file.Content, true
}

func find(snapshot *SourceSnapshot, path string) *SourceFile {
	for i := range snapshot.Files {
		if snapshot.Files[i].Path == path {
			return &snapshot.Files[i]
		}
	}
	return nil
}

// BringsExternalCode reports whether a changed code, markup, style, script or notebook file brings in
// external code no declaration file records, in one of the registered inline forms (InlineDeclarations): an
// external module specifier or URL import, a script or stylesheet tag loading from another host, an import
// map entry, a stylesheet import, or inline script dependency metadata such as a Python script block or a Ruby
// `bundler/inline` Gemfile, that the file's base version (its earlier path for a rename) does not already
// make. A head version that cannot be read may bring in anything the change adds, and with an unreadable base
// version an external reference on an added line, or any when the diff is unknown, counts as new: either is
// unconfirmed, never none.
func BringsExternalCode(file *cstore.DiffFile, base, head *SourceSnapshot) bool {
	if file.Kind == cstore.Binary {
		return false
	}
	applies := false
	for _, form := range InlineDeclarations {
		applies = applies || form.Applies(file.Path)
	}
	if !applies {
		return false
	}
	next := find(head, file.Path)
	if next == nil {
		return false
	}
	after, readable := contentOf(next)
	if !readable {
		return file.Additions > 0
	}
	now := externalReferences(file.Path, after)
	if len(now) == 0 {
		return false
	}
	from := file.Path
	if file.PreviousPath != nil {
		from = *file.PreviousPath
	}
	before, readable := "", true
	if previous := find(base, from); previous != nil {
		before, readable = contentOf(previous)
	}
	if readable {
		was := externalReferences(from, before)
		for reference := range now {
			if !was[reference] {
				return true
			}
		}
		return false
	}
	if file.Patch == nil || *file.Patch == "" {
		return true
	}
	var added []string
	for _, line := range strings.Split(*file.Patch, "\n") {
		if strings.HasPrefix(line, "+") && !strings.HasPrefix(line, "+++") {
			added = append(added, line)
		}
	}
	text := strings.Join(added, "\n")
	for reference := range now {
		if strings.Contains(text, reference) {
			return true
		}
	}
	return false
}
