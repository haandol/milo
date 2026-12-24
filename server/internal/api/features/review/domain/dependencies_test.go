package reviewdomain

import (
	"encoding/json"
	"maps"
	"slices"
	"testing"

	cstore "github.com/haandol/milo/server/internal/contract/store"
)

type dependencyFixture struct {
	Paths []struct {
		Path            string `json:"path"`
		ProjectManifest bool   `json:"projectManifest"`
		Lockfile        bool   `json:"lockfile"`
		Submodule       bool   `json:"submodule"`
		Compared        bool   `json:"compared"`
		Other           bool   `json:"other"`
		Named           bool   `json:"named"`
		Requirements    bool   `json:"requirements"`
		Manifest        bool   `json:"manifest"`
	} `json:"paths"`
	Declared []struct {
		Name         string `json:"name"`
		Path         string `json:"path"`
		Content      string `json:"content"`
		Requirements bool   `json:"requirements"`
		Declared     *struct {
			Names   []string `json:"names"`
			Sources []string `json:"sources"`
		} `json:"declared"`
	} `json:"declared"`
	Included []struct {
		Name      string           `json:"name"`
		Snapshots []SourceSnapshot `json:"snapshots"`
		Included  [][2]string      `json:"included"`
	} `json:"included"`
	Units struct {
		Complete []struct {
			Path string  `json:"path"`
			Unit *string `json:"unit"`
		} `json:"complete"`
		Incomplete bool `json:"incomplete"`
	} `json:"units"`
	References struct {
		Resolve []struct {
			From      string  `json:"from"`
			Reference string  `json:"reference"`
			Resolved  *string `json:"resolved"`
		} `json:"resolve"`
		RequirementReferences []struct {
			Content    string   `json:"content"`
			References []string `json:"references"`
		} `json:"requirementReferences"`
		Gradle []struct {
			Path       string `json:"path"`
			Content    string `json:"content"`
			References []struct {
				Path   string `json:"path"`
				Script bool   `json:"script"`
			} `json:"references"`
		} `json:"gradle"`
	} `json:"references"`
	Inline []struct {
		Name    string     `json:"name"`
		Path    string     `json:"path"`
		Content string     `json:"content"`
		Forms   [][]string `json:"forms"`
	} `json:"inline"`
	Brings []struct {
		Name   string          `json:"name"`
		File   cstore.DiffFile `json:"file"`
		Base   SourceSnapshot  `json:"base"`
		Head   SourceSnapshot  `json:"head"`
		Brings bool            `json:"brings"`
	} `json:"brings"`
	Texts []struct {
		Path     string         `json:"path"`
		Snapshot SourceSnapshot `json:"snapshot"`
		Text     *string        `json:"text"`
	} `json:"texts"`
	Manifests [][3]string `json:"manifests"`
}

func dependencyCases(t *testing.T) dependencyFixture {
	var f dependencyFixture
	fixture(t, "dependencies.json", &f)
	return f
}

// Every registered format reads each path of the tests as the TypeScript's path rules do.
func TestDeclarationFormatsMatchPathsAsTypeScript(t *testing.T) {
	for _, item := range dependencyCases(t).Paths {
		got := []bool{
			IsProjectManifest(item.Path), IsLockfile(item.Path), IsSubmoduleDeclaration(item.Path),
			IsComparedManifest(item.Path), IsOtherDeclaration(item.Path), IsNamedDeclaration(item.Path),
			IsRequirements(item.Path, Included{}), IsManifest(item.Path, Included{}),
		}
		want := []bool{
			item.ProjectManifest, item.Lockfile, item.Submodule, item.Compared, item.Other, item.Named,
			item.Requirements, item.Manifest,
		}
		if !slices.Equal(got, want) {
			t.Errorf("%q: got %v, want %v", item.Path, got, want)
		}
	}
}

// tests/review-tier-rules.test.ts "reads an entry added to %s it cannot compare as an unconfirmed
// dependency": each such manifest is a registered declaration the control service does not compare.
func TestManifestsItCannotCompareAreUncomparedDeclarations(t *testing.T) {
	for _, item := range dependencyCases(t).Manifests {
		path := item[0]
		if !IsManifest(path, Included{}) || IsCompared(path, Included{}) {
			t.Errorf("%s: manifest %v, compared %v; want an uncompared manifest", path,
				IsManifest(path, Included{}), IsCompared(path, Included{}))
		}
	}
}

// What every compared manifest of the tests declares, names and sources, as the TypeScript reads it.
func TestDeclaredAsTypeScript(t *testing.T) {
	for _, item := range dependencyCases(t).Declared {
		t.Run(item.Name, func(t *testing.T) {
			got, ok := DeclaredIn(item.Path, item.Content, item.Requirements)
			if ok != (item.Declared != nil) {
				t.Fatalf("read = %v, want %v", ok, item.Declared != nil)
			}
			if !ok {
				return
			}
			names := slices.Sorted(maps.Keys(got.Names))
			sources := slices.Sorted(maps.Keys(got.Sources))
			if !slices.Equal(names, slices.Sorted(slices.Values(item.Declared.Names))) ||
				!slices.Equal(sources, slices.Sorted(slices.Values(item.Declared.Sources))) {
				t.Errorf("declared names %q sources %q, want %q %q", names, sources, item.Declared.Names, item.Declared.Sources)
			}
		})
	}
}

// "reads an entry added to the requirements list %s as a new dependency": the name an added requirement
// declares, normalized as pip compares names.
func TestRequirementListsDeclareNormalizedNames(t *testing.T) {
	for _, c := range []struct{ path, old, added, name string }{
		{"dev-requirements.txt", "pytest\n", "requests\n", "requests"},
		{"test-requirements.txt", "pytest\n", "Flask_Login>=0.6\n", "flask-login"},
		{"requirements/base.txt", "flask\n", "requests==2.32 ; python_version >= \"3.9\"\n", "requests"},
		{"requirements/ci/lint.txt", "flake8\n", "ruff\n", "ruff"},
		{"constraints-ci.txt", "flask<4\n", "urllib3<3\n", "urllib3"},
	} {
		if !IsRequirements(c.path, Included{}) {
			t.Errorf("%s is no requirements list", c.path)
		}
		before, _ := DeclaredIn(c.path, c.old, true)
		after, _ := DeclaredIn(c.path, c.old+c.added, true)
		if before.Names[c.name] || !after.Names[c.name] || len(after.Sources) != 0 {
			t.Errorf("%s: before %v, after %v; want %s added by name", c.path, before, after, c.name)
		}
	}
}

// Declarations other declarations include by path, transitively, and how each is read.
func TestIncludedDeclarationsAsTypeScript(t *testing.T) {
	for _, item := range dependencyCases(t).Included {
		t.Run(item.Name, func(t *testing.T) {
			got := IncludedDeclarations(item.Snapshots)
			want := Included{}
			for _, entry := range item.Included {
				want[entry[0]] = Inclusion(entry[1])
			}
			if !maps.Equal(got, want) {
				t.Errorf("included %v, want %v", got, want)
			}
		})
	}
}

// "compares a pip list another list includes by -r or -c, whatever its name" and "reads a changed Gradle
// script plugin, version catalog or buildSrc declaration as unconfirmed".
func TestIncludedListsAreComparedAndGradleDeclarationsAreNot(t *testing.T) {
	cases := dependencyCases(t).Included
	pip := IncludedDeclarations(cases[0].Snapshots)
	for _, path := range []string{"common.txt", "pins/prod.pins"} {
		if !IsCompared(path, pip) {
			t.Errorf("%s is not compared", path)
		}
	}
	nested := IncludedDeclarations(cases[1].Snapshots)
	if !IsCompared("deps/shared/core.list", nested) {
		t.Error("a list included through another included list is not compared")
	}
	gradle := IncludedDeclarations(cases[2].Snapshots)
	for _, path := range []string{"gradle/dependencies.gradle", "gradle/extra.deps", "catalogs/app.toml", "gradle/tools.versions.toml", "buildSrc/src/main/kotlin/Deps.kt"} {
		if !IsManifest(path, gradle) || IsCompared(path, gradle) {
			t.Errorf("%s: want an uncompared declaration", path)
		}
	}
	copied := IncludedDeclarations(cases[3].Snapshots)
	if IsManifest("app/config/app.properties", copied) {
		t.Error("a file a copy task reads is a declaration")
	}
}

func TestPackageUnitsAsTypeScript(t *testing.T) {
	f := dependencyCases(t)
	snapshot := SourceSnapshot{Complete: true}
	for _, path := range []string{"package.json", "packages/a/package.json", "packages/a/src/deep/Cargo.toml", "services/b/main.go", "tools/x/go.mod"} {
		snapshot.Files = append(snapshot.Files, SourceFile{Path: path})
	}
	unitOf := PackageUnits(&snapshot)
	for _, item := range f.Units.Complete {
		unit, determined := unitOf(item.Path)
		want := ""
		if item.Unit != nil {
			want = *item.Unit
		}
		if !determined || unit != want {
			t.Errorf("%s: unit %q (%v), want %q", item.Path, unit, determined, want)
		}
	}
	snapshot.Complete = false
	if _, determined := PackageUnits(&snapshot)("packages/a/index.ts"); determined != !f.Units.Incomplete {
		t.Error("an incomplete snapshot determines units")
	}
}

func TestReferencesAsTypeScript(t *testing.T) {
	f := dependencyCases(t).References
	for _, item := range f.Resolve {
		got, ok := Resolve(item.From, item.Reference)
		if ok != (item.Resolved != nil) || (ok && got != *item.Resolved) {
			t.Errorf("Resolve(%q, %q) = %q, %v; want %v", item.From, item.Reference, got, ok, item.Resolved)
		}
	}
	for _, item := range f.RequirementReferences {
		if got := RequirementReferences(item.Content); !slices.Equal(got, item.References) && !(len(got) == 0 && len(item.References) == 0) {
			t.Errorf("RequirementReferences = %q, want %q", got, item.References)
		}
	}
	gradleBuild := map[string]string{}
	for _, item := range dependencyCases(t).Included[2].Snapshots[0].Files {
		gradleBuild[item.Path] = *item.Content
	}
	snapshot := SourceSnapshot{Complete: true, Files: []SourceFile{{Path: "a/settings.gradle"}}}
	for path := range gradleBuild {
		snapshot.Files = append(snapshot.Files, SourceFile{Path: path})
	}
	for _, item := range f.Gradle {
		got := GradleReferences(item.Path, item.Content, []SourceSnapshot{snapshot})
		var want []GradleReference
		for _, reference := range item.References {
			want = append(want, GradleReference{Path: reference.Path, Script: reference.Script})
		}
		if !slices.Equal(got, want) {
			t.Errorf("GradleReferences(%s) = %v, want %v", item.Path, got, want)
		}
	}
}

// The external references every registered inline form finds in the tests' contents, as the TypeScript finds
// them, and the forms each file name allows.
func TestInlineDeclarationsAsTypeScript(t *testing.T) {
	for _, item := range dependencyCases(t).Inline {
		t.Run(item.Name, func(t *testing.T) {
			for i, form := range InlineDeclarations {
				want := item.Forms[i]
				if form.Applies(item.Path) != (want != nil) {
					t.Fatalf("form %d applies %v to %s", i, form.Applies(item.Path), item.Path)
				}
				if want == nil {
					continue
				}
				if got := form.References(item.Content); !slices.Equal(got, want) && !(len(got) == 0 && len(want) == 0) {
					t.Errorf("form %d references %q, want %q", i, got, want)
				}
			}
		})
	}
}

// "external code a change brings in without a declaration file": the brought-in forms are new external code,
// the kept ones are not, and unreadable versions count as the TypeScript counts them.
func TestBringsExternalCodeAsTypeScript(t *testing.T) {
	for _, item := range dependencyCases(t).Brings {
		t.Run(item.Name, func(t *testing.T) {
			if got := BringsExternalCode(&item.File, &item.Base, &item.Head); got != item.Brings {
				t.Errorf("BringsExternalCode = %v, want %v", got, item.Brings)
			}
		})
	}
}

func TestSnapshotTextAsTypeScript(t *testing.T) {
	for _, item := range dependencyCases(t).Texts {
		got := Text(&item.Snapshot, item.Path)
		if (got == nil) != (item.Text == nil) || (got != nil && *got != *item.Text) {
			raw, _ := json.Marshal(item.Snapshot)
			t.Errorf("Text(%s) of %s = %v, want %v", item.Path, raw, got, item.Text)
		}
	}
}
