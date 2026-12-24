package reviewdomain

import (
	"strings"

	"github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/js"
	"github.com/haandol/milo/server/internal/jsjson"
)

// SourceSnapshot is the source of a repository at one commit as a provider read it: its files, and whether
// the read was complete.
type SourceSnapshot = runtime.RuntimeSnapshot

// SourceFile is one entry of a source snapshot.
type SourceFile = runtime.RuntimeSnapshotFile

// packageRoot is a unit under a conventional monorepo root.
var packageRoot = js.MustRegexp(`^(packages|services|apps|libs|modules|cmd|functions|lambdas)\/[^/]+\/`, "")

var (
	// IsProjectManifest reports whether a path is a project manifest of any registered ecosystem: a
	// declaration and the root of a package unit.
	IsProjectManifest = PathMatcher(ProjectManifests)
	// IsLockfile reports whether a path is a registered lockfile.
	IsLockfile = PathMatcher(Lockfiles)
	// IsSubmoduleDeclaration reports whether a path declares Git submodules.
	IsSubmoduleDeclaration = PathMatcher(SubmoduleDeclarations)
	// IsComparedManifest reports whether a path is a manifest compared declaration by declaration.
	IsComparedManifest = PathMatcher(ComparedManifests)
	// IsOtherDeclaration reports whether a path is a declaration that belongs to no single project.
	IsOtherDeclaration = PathMatcher(OtherDeclarations)
)

// IsNamedDeclaration reports whether path declares dependencies by its registered name: a project manifest or
// another declaration.
func IsNamedDeclaration(path string) bool { return IsProjectManifest(path) || IsOtherDeclaration(path) }

var (
	// gradleScript are Gradle scripts, which may apply further scripts and read further version catalogs by path.
	gradleScript = js.MustRegexp(`(^|\/)[^/]+\.gradle(\.kts)?$`, "")
	// pipInput are pip-tools input lists, which may include further lists by path like a requirements list.
	pipInput = js.MustRegexp(`(^|\/)[^/]+\.in$`, "")
)

// Inclusion is how a declaration another declaration includes by path is read.
type Inclusion string

const (
	// IncludedRequirements is a pip list, compared requirement by requirement.
	IncludedRequirements Inclusion = "requirements"
	// IncludedOpaque is a declaration that is never compared.
	IncludedOpaque Inclusion = "opaque"
)

// Included are the declaration files other declarations include by path, and how each is read (see
// IncludedDeclarations).
type Included map[string]Inclusion

// IsRequirements reports whether a pip list is read at path: by its name, or because another pip list
// includes it.
func IsRequirements(path string, included Included) bool {
	return requirementLists.Test(path) || included[path] == IncludedRequirements
}

// IsCompared reports whether the control service compares the manifest at path declaration by declaration.
func IsCompared(path string, included Included) bool {
	return IsComparedManifest(path) || IsRequirements(path, included)
}

// IsManifest reports whether path is a file of a registered declaration format; lockfiles only record their
// resolution. A changed declaration file of a format the control service cannot compare is never read as
// declaring nothing new: a line added to one is an unconfirmed dependency. Neither is one another declaration
// includes by path, whatever its name.
func IsManifest(path string, included Included) bool {
	_, has := included[path]
	return IsCompared(path, included) || IsNamedDeclaration(path) || has
}

// Text is the text of the snapshot's file at path; nil when it has none, holds no text or could not be read.
// A base64 file reads as its bytes decoded as UTF-8 with replacement.
func Text(snapshot *SourceSnapshot, path string) *string {
	for i := range snapshot.Files {
		file := &snapshot.Files[i]
		if file.Path != path {
			continue
		}
		if file.Content == nil || file.Kind != runtime.RuntimeSnapshotFileKindText {
			return nil
		}
		text := *file.Content
		if file.Encoding == runtime.Base64 {
			text = jsjson.DecodeUTF8(js.DecodeBase64(text))
		}
		return &text
	}
	return nil
}

// Has reports whether the snapshot holds an entry at path.
func Has(snapshot *SourceSnapshot, path string) bool {
	for _, file := range snapshot.Files {
		if file.Path == path {
			return true
		}
	}
	return false
}

// Directory is the directory of a repository path; the root is "".
func Directory(path string) string {
	if at := strings.LastIndexByte(path, '/'); at >= 0 {
		return path[:at]
	}
	return ""
}

// Resolve is reference resolved against the repository directory from; false when it leaves the repository.
func Resolve(from, reference string) (string, bool) {
	if strings.HasPrefix(reference, "/") || strings.Contains(reference, "://") {
		return "", false
	}
	var parts []string
	if from != "" {
		parts = strings.Split(from, "/")
	}
	for _, part := range strings.Split(reference, "/") {
		if part == "" || part == "." {
			continue
		}
		if part != ".." {
			parts = append(parts, part)
			continue
		}
		// `parts.pop()` of an empty list, or of an empty segment, is falsy.
		if len(parts) == 0 || parts[len(parts)-1] == "" {
			return "", false
		}
		parts = parts[:len(parts)-1]
	}
	if len(parts) == 0 {
		return "", false
	}
	return strings.Join(parts, "/"), true
}

var requirementReference = js.MustRegexp(`^\s*(?:-r|--requirement|-c|--constraint)(?:\s*=\s*|\s+)?([^\s#]+)`, "")

// RequirementReferences are a pip list's `-r`/`--requirement` and `-c`/`--constraint` references, as written.
func RequirementReferences(content string) []string {
	var found []string
	for _, line := range lines(content) {
		if reference, ok := group(line, requirementReference.Exec(line), 1); ok && reference != "" {
			found = append(found, reference)
		}
	}
	return found
}

// GradleReference is a declaration a Gradle script reads by path, and whether it is a script it applies.
type GradleReference struct {
	Path   string
	Script bool
}

var (
	gradleReference = js.MustRegexp(`\bapply\s*\(?\s*from\s*[:=]\s*((?:rootProject\.)?file\s*\(\s*)?['"]([^'"]+)['"]|\bfrom\s*\(?\s*files?\s*\(\s*['"]([^'"]+)['"]`, "")
	gradleRooted    = js.MustRegexp(`^\$\{?(rootDir|rootProject\.(projectDir|rootDir))\}?\/`, "")
)

// GradleReferences are the scripts a Gradle script applies with `apply from` and the TOML version catalogs it
// reads with `from(files(…))`, as repository paths. `$rootDir`, `$rootProject.projectDir` and
// `rootProject.file` name the build root — the nearest directory at or above the script that holds a settings
// script, else the repository root — and any other path is relative to the script's directory. A path built
// from other variables is not followed, and a `from` of anything but a catalog (a copy task's source) is no
// declaration.
func GradleReferences(path, content string, snapshots []SourceSnapshot) []GradleReference {
	settles := func(dir string) bool {
		prefix := ""
		if dir != "" {
			prefix = dir + "/"
		}
		for _, name := range []string{"settings.gradle", "settings.gradle.kts"} {
			for i := range snapshots {
				if Has(&snapshots[i], prefix+name) {
					return true
				}
			}
		}
		return false
	}
	root := Directory(path)
	for root != "" && !settles(root) {
		root = Directory(root)
	}
	var found []GradleReference
	for _, m := range gradleReference.All(content) {
		written, script := group(content, m, 2)
		if !script {
			written, _ = group(content, m, 3)
		}
		rooted := gradleRooted.Exec(written)
		file, _ := group(content, m, 1)
		from := Directory(path)
		if rooted != nil || strings.HasPrefix(file, "rootProject") {
			from = root
		}
		reference := written
		if rooted != nil {
			reference = written[rooted[1]:]
		}
		target, ok := Resolve(from, reference)
		if ok && !strings.Contains(target, "$") && (script || strings.HasSuffix(target, ".toml")) {
			found = append(found, GradleReference{Path: target, Script: script})
		}
	}
	return found
}

// IncludedDeclarations are the declaration files that other declarations of the base or the head include by
// path, transitively and whatever their names: the pip lists a pip list names by `-r`/`--requirement` or
// `-c`/`--constraint`, which are compared as requirement lists, and the scripts a Gradle script applies by
// `apply from` and the version catalogs it reads by `from(files(…))`, which are never compared.
func IncludedDeclarations(snapshots []SourceSnapshot) Included {
	type item struct {
		path   string
		gradle bool
	}
	included := Included{}
	var pending []item
	for _, snapshot := range snapshots {
		for _, file := range snapshot.Files {
			if requirementLists.Test(file.Path) || pipInput.Test(file.Path) {
				pending = append(pending, item{path: file.Path})
			} else if gradleScript.Test(file.Path) {
				pending = append(pending, item{path: file.Path, gradle: true})
			}
		}
	}
	seen := map[item]bool{}
	for len(pending) > 0 {
		next := pending[len(pending)-1]
		pending = pending[:len(pending)-1]
		if seen[next] {
			continue
		}
		seen[next] = true
		for i := range snapshots {
			content := Text(&snapshots[i], next.path)
			if content == nil {
				continue
			}
			if !next.gradle {
				for _, reference := range RequirementReferences(*content) {
					target, ok := Resolve(Directory(next.path), reference)
					if !ok {
						continue
					}
					if !requirementLists.Test(target) && !pipInput.Test(target) && !IsNamedDeclaration(target) {
						if _, has := included[target]; !has {
							included[target] = IncludedRequirements
						}
					}
					pending = append(pending, item{path: target})
				}
				continue
			}
			for _, reference := range GradleReferences(next.path, *content, snapshots) {
				if !IsNamedDeclaration(reference.Path) {
					included[reference.Path] = IncludedOpaque
				}
				if reference.Script {
					pending = append(pending, item{path: reference.Path, gradle: true})
				}
			}
		}
	}
	return included
}

// Declared is what a compared manifest declares: the registry dependency names, and the sources it takes
// packages from other than by name — editable, URL, path and VCS requirements, included lists and index
// options of a pip list; overrides, resolutions, non-registry specifiers and custom repositories of a package
// manifest; and `replace` directives of a Go module. A source added there may bring in any package, so it
// cannot be compared by name.
type Declared struct {
	Names map[string]bool
	// Order holds the names in the order the manifest first declares them.
	Order   []string
	Sources map[string]bool
}

// addName records a declared name once, in declaration order.
func (d *Declared) addName(name string) {
	if !d.Names[name] {
		d.Names[name] = true
		d.Order = append(d.Order, name)
	}
}

// PackageSections are the dependency sections of a package manifest.
var PackageSections = []string{
	"dependencies", "devDependencies", "peerDependencies", "optionalDependencies", "require", "require-dev",
}

var (
	// registrySpecifier is a version range, dist-tag or workspace reference, which resolves a dependency by
	// its name.
	registrySpecifier = js.MustRegexp(`^(workspace:|catalog:)?[\w.^~<>=|*+\s-]*$`, "")
	// requirementSource is a pip list line that takes a package from elsewhere than the index by name:
	// options, URLs and paths.
	requirementSource = js.MustRegexp(`^[-.~]|\/|^(git|hg|svn|bzr)\+|^file:`, "i")
	packageManifest   = js.MustRegexp(`(^|\/)(package|composer)\.json$`, "")
	goModule          = js.MustRegexp(`(^|\/)go\.mod$`, "")
	continuedLine     = js.MustRegexp(`\\\r?\n`, "")
	pipComment        = js.MustRegexp(`(^|\s)#.*$`, "")
	spaces            = js.MustRegexp(`\s+`, "")
	nameEnd           = js.MustRegexp(`[<>=!~;[\s@]`, "")
	nameSeparators    = js.MustRegexp(`[-_.]+`, "")
	goComment         = js.MustRegexp(`\/\/.*`, "")
	goBlock           = js.MustRegexp(`^(require|replace)\s*\($`, "")
)

// entries are Object.entries of a JSON value: an object's members in property order, an array's elements by
// index.
func entries(value any) [][2]any {
	switch v := value.(type) {
	case *jsjson.Object:
		var found [][2]any
		for _, key := range v.Keys() {
			member, _ := v.Get(key)
			found = append(found, [2]any{key, member})
		}
		return found
	case []any:
		found := make([][2]any, len(v))
		for i, element := range v {
			found[i] = [2]any{jsjson.FormatNumber(float64(i)), element}
		}
		return found
	}
	return nil
}

// DeclaredIn is what the compared manifest at path declares; false when it cannot be read as its format,
// including a dependency section that is not a name-to-specifier map.
func DeclaredIn(path, content string, requirements bool) (Declared, bool) {
	declared := Declared{Names: map[string]bool{}, Sources: map[string]bool{}}
	if packageManifest.Test(path) {
		value, err := jsjson.Parse(content)
		manifest, ok := value.(*jsjson.Object)
		if err != nil || !ok || manifest == nil {
			return Declared{}, false
		}
		for _, key := range PackageSections {
			section, present := manifest.Get(key)
			if !present {
				continue
			}
			members, ok := section.(*jsjson.Object)
			if !ok || members == nil {
				return Declared{}, false
			}
			for _, entry := range entries(members) {
				name := entry[0].(string)
				declared.addName(name)
				specifier, isText := entry[1].(string)
				if !isText || !registrySpecifier.Test(jsjson.Trim(specifier)) {
					declared.Sources[key+"."+name+"="+string(jsjson.MustStringify(entry[1]))] = true
				}
			}
		}
		pnpm, _ := manifest.Object("pnpm")
		overrides, _ := manifest.Get("overrides")
		resolutions, _ := manifest.Get("resolutions")
		pnpmOverrides, hasPnpmOverrides := pnpm.Get("overrides")
		repositories, _ := manifest.Get("repositories")
		for _, section := range []struct {
			key     string
			value   any
			present bool
		}{
			{"overrides", overrides, manifest.Has("overrides")},
			{"resolutions", resolutions, manifest.Has("resolutions")},
			{"pnpm.overrides", pnpmOverrides, hasPnpmOverrides},
			{"repositories", repositories, manifest.Has("repositories")},
		} {
			if !section.present {
				continue
			}
			list := entries(section.value)
			switch v := section.value.(type) {
			case *jsjson.Object:
				if v == nil {
					list = [][2]any{{"", nil}}
				}
			case []any:
			default:
				list = [][2]any{{"", section.value}}
			}
			for _, entry := range list {
				declared.Sources[section.key+"."+entry[0].(string)+"="+string(jsjson.MustStringify(entry[1]))] = true
			}
		}
		return declared, true
	}
	if requirements {
		// A trailing backslash continues a requirement; `#` starts a comment only at a line start or after a space.
		for _, raw := range lines(continuedLine.ReplaceAll(content, " ")) {
			line := jsjson.Trim(pipComment.ReplaceFirst(raw, ""))
			if line == "" {
				continue
			}
			if requirementSource.Test(line) {
				declared.Sources[spaces.ReplaceAll(line, " ")] = true
				continue
			}
			// The name holds no white space, so trimming it changes nothing.
			name := nameSeparators.ReplaceAll(domain.NormalizeName(nameEnd.Split(line)[0]), "-")
			if name != "" {
				declared.addName(name)
			}
		}
		return declared, true
	}
	if goModule.Test(path) {
		block := ""
		for _, raw := range strings.Split(content, "\n") {
			line := jsjson.Trim(goComment.ReplaceFirst(raw, ""))
			if opened := goBlock.Exec(line); opened != nil {
				block, _ = group(line, opened, 1)
			} else if block != "" && line == ")" {
				block = ""
			} else if block == "require" && line != "" {
				declared.addName(spaces.Split(line)[0])
			} else if block == "replace" && line != "" {
				declared.Sources[spaces.ReplaceAll(line, " ")] = true
			} else if strings.HasPrefix(line, "require ") {
				declared.addName(spaces.Split(line)[1])
			} else if strings.HasPrefix(line, "replace ") {
				declared.Sources[spaces.ReplaceAll(line[len("replace "):], " ")] = true
			}
		}
		return declared, true
	}
	return Declared{}, false
}

// PackageUnits resolves paths to the package or service unit they belong to in snapshot: the nearest
// directory below the repository root that holds a project manifest of any ecosystem (ProjectManifests), else
// a unit under a conventional monorepo root, else none (""). Files of a single-package repository belong to
// no unit, so the repository root never proves that two locations are in the same package. A snapshot read
// incompletely may lack the manifest nearest to a path, so there every unit is undetermined (false).
func PackageUnits(snapshot *SourceSnapshot) func(path string) (unit string, determined bool) {
	if !snapshot.Complete {
		return func(string) (string, bool) { return "", false }
	}
	projects := map[string]bool{}
	for _, file := range snapshot.Files {
		if IsProjectManifest(file.Path) {
			projects[Directory(file.Path)] = true
		}
	}
	return func(path string) (string, bool) {
		for dir := Directory(path); dir != ""; dir = Directory(dir) {
			if projects[dir] {
				return dir, true
			}
		}
		if root := packageRoot.Exec(path); root != nil {
			return path[:root[1]-1], true
		}
		return "", true
	}
}
