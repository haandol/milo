// Package workscope holds the pure rules that judge business meaning against the fixed source: whether a
// citation binds a claim to the exact repository bytes, whether an ontology's business model can be reviewed,
// when two ontologies state the same meaning, and whether a request's work scope connects every affected
// business boundary, rule, step, handoff and scenario to evidenced work. It performs no I/O and grants no
// authority; its results are problems people read, in the order the rules find them.
//
// Records are the canonical store's types (store.WorkScope, store.Ontology, store.Analysis) and a repository
// tree is the runtime contract's snapshot (runtime.RuntimeSnapshot), the value the work runtime receives.
package workscope

import (
	"regexp"
	"strings"

	"github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/js"
	"github.com/haandol/milo/server/internal/jsjson"
)

// Citation is a piece of evidence as either contract writes it: a path, the digest of the cited file and an
// exact quotation from it.
type Citation interface {
	cstore.Evidence | runtime.Evidence
}

// MappingPath is the decision index whose records say which decision documents are Accepted.
const MappingPath = "docs/adr/.mapping.json"

// SnapshotFilesByPath indexes a snapshot's files by path. A repeated path keeps its first file, as every
// source lookup of candidate validation does.
func SnapshotFilesByPath(snapshot runtime.RuntimeSnapshot) map[string]runtime.RuntimeSnapshotFile {
	files := make(map[string]runtime.RuntimeSnapshotFile, len(snapshot.Files))
	for _, file := range snapshot.Files {
		if _, ok := files[file.Path]; !ok {
			files[file.Path] = file
		}
	}
	return files
}

// ValidEvidence reports whether evidence binds a claim to the snapshot's exact bytes: there is at least one
// citation, and each names a readable file of the snapshot with the cited digest whose content contains the
// non-empty quotation.
func ValidEvidence[E Citation](evidence []E, snapshot runtime.RuntimeSnapshot) bool {
	return newIndex(snapshot).valid(citations(evidence))
}

// HasAcceptedContractEvidence reports whether some citation is valid evidence from an implemented contract: a
// decision document the decision index records as Accepted, optionally with its date, whose own Status section
// states that same status. A proposal, a document whose Status section disagrees with the index, or an index
// that cannot be read never counts.
func HasAcceptedContractEvidence[E Citation](evidence []E, snapshot runtime.RuntimeSnapshot) bool {
	return newIndex(snapshot).acceptedContract(citations(evidence))
}

func citations[E Citation](evidence []E) []cstore.Evidence {
	items := make([]cstore.Evidence, len(evidence))
	for i, item := range evidence {
		items[i] = cstore.Evidence(item)
	}
	return items
}

// index is a snapshot's files by path, with the Accepted decisions of its decision index read once.
type index struct {
	files    map[string]*runtime.RuntimeSnapshotFile
	read     bool
	approved map[string]string
	readable bool
}

func newIndex(snapshot runtime.RuntimeSnapshot) *index {
	files := make(map[string]*runtime.RuntimeSnapshotFile, len(snapshot.Files))
	for i := range snapshot.Files {
		if _, ok := files[snapshot.Files[i].Path]; !ok {
			files[snapshot.Files[i].Path] = &snapshot.Files[i]
		}
	}
	return &index{files: files}
}

func matches(item cstore.Evidence, file *runtime.RuntimeSnapshotFile) bool {
	return file != nil && file.Content != nil && file.Digest == item.Digest && item.Quote != "" &&
		strings.Contains(*file.Content, item.Quote)
}

func (x *index) valid(evidence []cstore.Evidence) bool {
	if len(evidence) == 0 {
		return false
	}
	for _, item := range evidence {
		if !matches(item, x.files[item.Path]) {
			return false
		}
	}
	return true
}

func (x *index) acceptedContract(evidence []cstore.Evidence) bool {
	approved, ok := x.accepted()
	if !ok {
		return false
	}
	for _, item := range evidence {
		status, recorded := approved[item.Path]
		file := x.files[item.Path]
		if recorded && file != nil && file.Content != nil && *file.Content != "" &&
			strings.Contains(*file.Content, "## Status\n\n"+status) && matches(item, file) {
			return true
		}
	}
	return false
}

var acceptedRecord = regexp.MustCompile(`^Accepted(?: \(\d{4}-\d{2}-\d{2}\))?$`)

// accepted reads the decision index: the status of each record that is Accepted, as text, by path, a later
// record of a path replacing an earlier one. A shape it cannot read (an unparsable index, missing categories, a
// category without decisions, or a missing record) leaves no index at all.
func (x *index) accepted() (map[string]string, bool) {
	if x.read {
		return x.approved, x.readable
	}
	x.read = true
	file := x.files[MappingPath]
	if file == nil || file.Content == nil || *file.Content == "" {
		return nil, false
	}
	mapping, err := jsjson.Parse(*file.Content)
	if err != nil {
		return nil, false
	}
	object, ok := mapping.(*jsjson.Object)
	if !ok {
		// A property of null is an error; any other non-object has no categories.
		return nil, false
	}
	categories, ok := object.Get("categories")
	if !ok || categories == nil {
		return nil, false
	}
	var records []any
	for _, category := range js.ObjectValues(categories) {
		if category == nil {
			return nil, false
		}
		var adrs any = jsjson.Undefined{}
		if object, ok := category.(*jsjson.Object); ok {
			if value, ok := object.Get("adrs"); ok {
				adrs = value
			}
		}
		if list, ok := adrs.([]any); ok {
			records = append(records, list...)
		} else {
			records = append(records, adrs)
		}
	}
	approved := map[string]string{}
	for _, record := range records {
		if record == nil {
			return nil, false
		}
		if _, missing := record.(jsjson.Undefined); missing {
			return nil, false
		}
		object, _ := record.(*jsjson.Object)
		var status any = jsjson.Undefined{}
		if value, ok := object.Get("status"); ok {
			status = value
		}
		text := js.String(status)
		if !acceptedRecord.MatchString(text) {
			continue
		}
		if path, ok := object.String("path"); ok {
			approved[path] = text
		}
	}
	x.approved, x.readable = approved, true
	return approved, true
}
