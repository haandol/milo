package runner

import (
	"encoding/json"
	"strings"

	contract "github.com/haandol/milo/server/internal/contract/runtime"
)

// uncoveredReason is the reason of a tracked file that no coverage entry of the answer names.
const uncoveredReason = "The import did not account for this file."

// coverageTree is the end of a coverage path that stands for every tracked file under its directory.
const coverageTree = "/**"

// citeFixedFiles is a model answer in which every evidence that cites a fixed-source file has that file's
// digest: the prompt lists the files without digests, and the runner is what fixed them. The quote stays the
// model's and is still judged against the file. An answer that is not JSON is returned as it is.
func citeFixedFiles(text string, files []contract.RuntimeSnapshotFile) string {
	decoder := json.NewDecoder(strings.NewReader(text))
	decoder.UseNumber()
	var answer any
	if _, ok := parseJSON(text); !ok || decoder.Decode(&answer) != nil {
		return text
	}
	digests := make(map[string]string, len(files))
	for _, file := range files {
		digests[file.Path] = file.Digest
	}
	var cite func(value any)
	cite = func(value any) {
		switch value := value.(type) {
		case []any:
			for _, item := range value {
				cite(item)
			}
		case map[string]any:
			path, _ := value["path"].(string)
			_, quoted := value["quote"]
			if _, cited := value["digest"].(string); cited && quoted {
				if digest, ok := digests[path]; ok {
					value["digest"] = digest
				}
			}
			for _, item := range value {
				cite(item)
			}
		}
	}
	cite(answer)
	raw, err := json.Marshal(answer)
	if err != nil {
		return text
	}
	return string(raw)
}

// completeCandidate sets what the runner knows and the model's answer leaves to it: the coverage of every fixed
// file and the version of the tool that prepared the candidate.
func (t *task) completeCandidate(candidate *contract.Candidate, files []contract.RuntimeSnapshotFile) {
	switch candidate.Kind {
	case contract.RuntimeReviewEvidenceSessionProfileStageBaseline:
		candidate.Coverage = coverFixedFiles(candidate.Coverage, files)
		candidate.ToolVersion = pointer(*t.opts.Readiness.AdrWriter)
	case contract.RuntimeReviewEvidenceSessionProfileStageOntology:
		candidate.ToolVersion = pointer(*t.opts.Readiness.OntologyWriter)
	}
}

// coverFixedFiles gives every fixed-source file its own coverage entry from an answer whose entries name files
// or directories: a file's own entry wins, then the closest directory's, and a file none covers is unknown. An
// entry that repeats a path or names no fixed-source file is kept, so the control service refuses the answer; a
// directory without such files accounts for nothing and is dropped.
func coverFixedFiles(coverage []contract.CandidateCoverage, files []contract.RuntimeSnapshotFile) []contract.CandidateCoverage {
	given := make(map[string]contract.CandidateCoverage, len(coverage))
	refused := []contract.CandidateCoverage{}
	for _, entry := range coverage {
		if _, repeated := given[entry.Path]; repeated {
			refused = append(refused, entry)
			continue
		}
		given[entry.Path] = entry
	}
	fixed := make(map[string]bool, len(files))
	covered := make([]contract.CandidateCoverage, 0, len(files))
	for _, file := range files {
		fixed[file.Path] = true
		entry, found := given[file.Path]
		for at := strings.LastIndexByte(file.Path, '/'); !found && at >= 0; at = strings.LastIndexByte(file.Path[:at], '/') {
			entry, found = given[file.Path[:at]+coverageTree]
		}
		if !found {
			entry = contract.CandidateCoverage{Status: contract.ECoverageStatusUnknown, Reason: uncoveredReason}
		}
		entry.Path = file.Path
		covered = append(covered, entry)
	}
	for _, entry := range coverage {
		if !fixed[entry.Path] && !strings.HasSuffix(entry.Path, coverageTree) {
			refused = append(refused, entry)
		}
	}
	return append(covered, refused...)
}
