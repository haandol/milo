package reviewdomain

import (
	"regexp"
	"strings"

	"github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/js"
	"github.com/haandol/milo/server/internal/jsjson"
)

// YAMLReader reads a YAML document as the yaml package's parse(content, { prettyErrors: false }) does, as a JSON
// value (nil, bool, float64, string, []any or *jsjson.Object, keys in document order); false when that parse
// throws. The caller supplies it.
type YAMLReader func(content string) (any, bool)

// DefinitionReader reads a factory definition as the profile feature's definition parser does for the product goal:
// its validated front matter, or false when the text is no valid definition. The caller supplies it
// (profiledomain.ReadDefinition).
type DefinitionReader func(content string) (runtime.FactoryDefinition, bool)

// Readers are the parsers the review facts read pipelines and factory definitions with.
type Readers struct {
	YAML       YAMLReader
	Definition DefinitionReader
}

// ScriptsText is the `scripts` of a package manifest as JSON text ("null" for a missing manifest or one
// without scripts); false when the manifest cannot be read.
func ScriptsText(content *string) (string, bool) {
	if content == nil {
		return "null", true
	}
	value, err := jsjson.Parse(*content)
	if err != nil || value == nil {
		// Reading `scripts` of JSON null throws as well.
		return "", false
	}
	manifest, ok := value.(*jsjson.Object)
	if !ok {
		return "null", true
	}
	scripts, present := manifest.Get("scripts")
	if !present || scripts == nil {
		return "null", true
	}
	return string(jsjson.MustStringify(scripts)), true
}

// PackageScripts are the script names of a package manifest in property order (none for a missing
// manifest); false when the manifest cannot be read.
func PackageScripts(content *string) ([]string, bool) {
	if content == nil {
		return []string{}, true
	}
	value, err := jsjson.Parse(*content)
	if err != nil || value == nil {
		return nil, false
	}
	manifest, ok := value.(*jsjson.Object)
	if !ok {
		return []string{}, true
	}
	scripts, _ := manifest.Get("scripts")
	if !jsjson.Truthy(scripts) {
		return []string{}, true
	}
	names := []string{}
	switch v := scripts.(type) {
	case *jsjson.Object, []any:
		for _, entry := range entries(v) {
			names = append(names, entry[0].(string))
		}
	}
	return names, true
}

var (
	// GitHubWorkflow is a GitHub Actions workflow file.
	GitHubWorkflow = js.MustRegexp(`^\.github\/workflows\/[^/]+\.ya?ml$`, "")
	// GitLabPipeline is a GitLab pipeline file.
	GitLabPipeline = js.MustRegexp(`(^|\/)\.gitlab-ci\.ya?ml$`, "")
	// CircleCIConfig is a CircleCI configuration file.
	CircleCIConfig = js.MustRegexp(`^\.circleci\/config\.ya?ml$`, "")
)

// GitLabKeywords are the top-level GitLab pipeline keys that configure the pipeline instead of naming a job.
var GitLabKeywords = map[string]bool{
	"default": true, "include": true, "stages": true, "variables": true, "workflow": true, "image": true,
	"services": true, "cache": true, "before_script": true, "after_script": true,
}

// objectOf is a JSON value as an object, false when it is none.
func objectOf(value any) (*jsjson.Object, bool) {
	object, ok := value.(*jsjson.Object)
	return object, ok && object != nil
}

// PipelineJobs are the jobs a GitHub Actions workflow, a GitLab pipeline or a CircleCI configuration
// declares, by id and by display name; false when the file is none of these, cannot be read as one, or names
// a job at run time.
func PipelineJobs(path, content string, read YAMLReader) (map[string]bool, bool) {
	kind := ""
	switch {
	case GitHubWorkflow.Test(path):
		kind = "github"
	case GitLabPipeline.Test(path):
		kind = "gitlab"
	case CircleCIConfig.Test(path):
		kind = "circleci"
	default:
		return nil, false
	}
	parsed, ok := read(content)
	if !ok {
		return nil, false
	}
	value, ok := objectOf(parsed)
	if !ok {
		return nil, false
	}
	jobs := map[string]bool{}
	add := func(id string, job any) {
		jobs[id] = true
		if object, ok := objectOf(job); ok {
			if name, ok := object.String("name"); ok {
				jobs[name] = true
			}
		}
	}
	if kind == "gitlab" {
		for _, entry := range entries(value) {
			id := entry[0].(string)
			if _, isJob := objectOf(entry[1]); !GitLabKeywords[id] && !strings.HasPrefix(id, ".") && isJob {
				add(id, entry[1])
			}
		}
	} else {
		declared, _ := value.Get("jobs")
		object, ok := objectOf(declared)
		if !ok {
			return nil, false
		}
		for _, entry := range entries(object) {
			add(entry[0].(string), entry[1])
		}
		workflows, _ := value.Get("workflows")
		if all, ok := objectOf(workflows); kind == "circleci" && ok {
			for _, workflow := range entries(all) {
				listed, ok := objectOf(workflow[1])
				if !ok {
					continue
				}
				items, _ := listed.Get("jobs")
				list, _ := items.([]any)
				for _, item := range list {
					if id, ok := item.(string); ok {
						jobs[id] = true
					} else if object, ok := objectOf(item); ok {
						for _, entry := range entries(object) {
							add(entry[0].(string), entry[1])
						}
					}
				}
			}
		}
	}
	for job := range jobs {
		if strings.Contains(job, "${{") {
			return nil, false
		}
	}
	return jobs, true
}

// Names reports whether value names name as a whole word, so `test` is not found in `latest` or `test-free`.
func Names(value, name string) bool {
	return regexp.MustCompile(`(^|[^\w-])` + regexp.QuoteMeta(name) + `($|[^\w-])`).MatchString(value)
}

var (
	matrixPart   = js.MustRegexp(`\s*\([^)]*\)$`, "")
	workflowPart = js.MustRegexp(` \/ |: `, "")
)

// Declares reports whether a job set declares a required check, also by its bare name without a matrix or
// workflow part.
func Declares(jobs map[string]bool, name string) bool {
	bare := matrixPart.ReplaceFirst(name, "")
	parts := workflowPart.Split(bare)
	return jobs[name] || jobs[bare] || jobs[parts[len(parts)-1]]
}

// removedLines are the lines a unified diff deletes, outside its file headers.
func removedLines(patch string) []string {
	var removed []string
	for _, line := range strings.Split(patch, "\n") {
		if strings.HasPrefix(line, "-") && !strings.HasPrefix(line, "---") {
			removed = append(removed, line)
		}
	}
	return removed
}

// RemovedRequiredCi are the required CI checks a changed pipeline or check file no longer declares. A file
// read by its jobs removes a required check that names one of the base's jobs when the head declares no such
// job, whatever text still mentions the name. Any other file keeps a check its base names only when the head
// still names it and no deleted line does: a removal that cannot be ruled out counts as one. before and after
// are nil for a version without the file or its text.
func RemovedRequiredCi(file *cstore.DiffFile, before, after *string, required []string, read YAMLReader) []string {
	removed := []string{}
	if before == nil {
		return removed
	}
	jobsBefore, readBefore := PipelineJobs(file.Path, *before, read)
	var jobsAfter map[string]bool
	readAfter := false
	if after != nil {
		jobsAfter, readAfter = PipelineJobs(file.Path, *after, read)
	}
	for _, name := range required {
		if !Names(*before, name) {
			continue
		}
		switch {
		case readBefore && readAfter:
			if Declares(jobsBefore, name) && !Declares(jobsAfter, name) {
				removed = append(removed, file.Path+" "+name)
			}
		case after != nil && !Names(*after, name):
			removed = append(removed, file.Path+" "+name)
		case after == nil || file.Patch == nil || deletedLineNames(removedLines(*file.Patch), name):
			removed = append(removed, file.Path+" "+name+" (작업 단위로 판정하지 못함)")
		}
	}
	return removed
}

func deletedLineNames(lines []string, name string) bool {
	for _, line := range lines {
		if Names(line, name) {
			return true
		}
	}
	return false
}

// DefinitionGates are the required CI and registered check names a factory definition states, a list it
// omits being empty; false when the text is no valid definition.
func DefinitionGates(content string, read DefinitionReader) ([]string, bool) {
	definition, ok := read(content)
	if !ok {
		return nil, false
	}
	gates := []string{}
	if names, ok := definition.RequiredCi.Get(); ok {
		for _, name := range names {
			gates = append(gates, "requiredCi "+name)
		}
	}
	if checks, ok := definition.Checks.Get(); ok {
		for _, check := range checks {
			gates = append(gates, "checks "+check.Name)
		}
	}
	return gates, true
}

// RemovedDefinitionGates are the required CI and registered checks the base's factory definition states and
// the head's no longer does: a deleted definition (kept false) removes all of them, and one the head can no
// longer be read as removes what it stated.
func RemovedDefinitionGates(before, after *string, kept bool, read DefinitionReader) []string {
	removed := []string{}
	if before == nil {
		return removed
	}
	stated, ok := DefinitionGates(*before, read)
	if !ok || len(stated) == 0 {
		return removed
	}
	next := []string{}
	if kept {
		if after == nil {
			ok = false
		} else {
			next, ok = DefinitionGates(*after, read)
		}
		if !ok {
			return []string{domain.FactoryPath + " (정의를 읽지 못함)"}
		}
	}
	for _, gate := range stated {
		if !contains(next, gate) {
			removed = append(removed, domain.FactoryPath+" "+gate)
		}
	}
	return removed
}

func contains(values []string, value string) bool {
	for _, item := range values {
		if item == value {
			return true
		}
	}
	return false
}
