// Package architecture holds the server's repository rules that neither the compiler nor go vet checks: its tests
// read the module's Go sources and fail, naming each file and what to do instead, when code breaks one. It has
// only tests, so no release builds it.
package architecture

import (
	"errors"
	"fmt"
	"go/ast"
	"go/build"
	"go/parser"
	"go/token"
	"io/fs"
	"maps"
	"os"
	"path/filepath"
	"regexp"
	"slices"
	"strconv"
	"strings"
	"testing"
)

const module = "github.com/haandol/milo/server"

// moduleRoot is the server module's directory; go test runs a package's tests in the package's directory.
func moduleRoot(t *testing.T) string {
	t.Helper()
	dir, err := filepath.Abs(filepath.Join("..", ".."))
	if err != nil {
		t.Fatal(err)
	}
	if _, err := os.Stat(filepath.Join(dir, "go.mod")); err != nil {
		t.Fatalf("the server module is not at %s: %v", dir, err)
	}
	return dir
}

// skipped is a directory the go command ignores: testdata, and names starting with a dot or an underscore.
func skipped(name string) bool {
	return name == "testdata" || strings.HasPrefix(name, ".") || strings.HasPrefix(name, "_")
}

// goFile is one parsed Go source of the module.
type goFile struct {
	path string // slash-separated, relative to the module
	test bool
	fset *token.FileSet
	file *ast.File
}

// goFiles parses every Go source of the module the go command builds or tests.
func goFiles(t *testing.T, root string) []goFile {
	t.Helper()
	var files []goFile
	err := filepath.WalkDir(root, func(path string, entry fs.DirEntry, err error) error {
		if err != nil {
			return err
		}
		if entry.IsDir() {
			if path != root && skipped(entry.Name()) {
				return filepath.SkipDir
			}
			return nil
		}
		if !strings.HasSuffix(entry.Name(), ".go") {
			return nil
		}
		rel, err := filepath.Rel(root, path)
		if err != nil {
			return err
		}
		fset := token.NewFileSet()
		file, err := parser.ParseFile(fset, path, nil, parser.SkipObjectResolution)
		if err != nil {
			return err
		}
		files = append(files, goFile{filepath.ToSlash(rel), strings.HasSuffix(entry.Name(), "_test.go"), fset, file})
		return nil
	})
	if err != nil {
		t.Fatal(err)
	}
	if len(files) < 100 {
		t.Fatalf("read %d Go files under %s; the walk missed the module", len(files), root)
	}
	return files
}

// importName is the name a file refers to an imported package by, or "" when it does not import it.
func importName(file *ast.File, path string) string {
	for _, spec := range file.Imports {
		if imported, _ := strconv.Unquote(spec.Path.Value); imported == path {
			if spec.Name != nil {
				return spec.Name.Name
			}
			return path[strings.LastIndex(path, "/")+1:]
		}
	}
	return ""
}

// zoneReads answers where a file reads the host's time zone data, as "line: what". A test may set and restore
// time.Local to show that the code does not depend on it; nothing may read zone files or convert to Local.
func zoneReads(fset *token.FileSet, file *ast.File, test bool) []string {
	var found []string
	at := func(node ast.Node, what string) {
		found = append(found, fmt.Sprintf("%d: %s", fset.Position(node.Pos()).Line, what))
	}
	for _, spec := range file.Imports {
		switch path, _ := strconv.Unquote(spec.Path.Value); {
		case path == "time/tzdata":
			at(spec, `imports "time/tzdata"`)
		case path == "time" && spec.Name != nil && spec.Name.Name == ".":
			at(spec, `dot-imports "time"`)
		}
	}
	name := importName(file, "time")
	ast.Inspect(file, func(node ast.Node) bool {
		switch node := node.(type) {
		case *ast.SelectorExpr:
			if id, ok := node.X.(*ast.Ident); ok && name != "" && id.Name == name {
				switch node.Sel.Name {
				case "LoadLocation", "LoadLocationFromTZData":
					at(node, "time."+node.Sel.Name)
				case "Local":
					if !test {
						at(node, "time.Local")
					}
				}
			}
		case *ast.CallExpr:
			if selector, ok := node.Fun.(*ast.SelectorExpr); ok && selector.Sel.Name == "Local" && len(node.Args) == 0 {
				at(node, "the Local method of a time")
			}
		}
		return true
	})
	return found
}

func TestTimeZonesComeFromTheTzPackage(t *testing.T) {
	t.Parallel()
	var found []string
	for _, f := range goFiles(t, moduleRoot(t)) {
		if strings.HasPrefix(f.path, "internal/tz/") {
			continue
		}
		for _, read := range zoneReads(f.fset, f.file, f.test) {
			found = append(found, f.path+":"+read)
		}
	}
	if len(found) > 0 {
		t.Fatalf("these read the host's time zone data, which differs between a developer machine, Lambda and the "+
			"images:\n  %s\nRead a named zone with tz.Load (server/internal/tz), which embeds the pinned toolchain's "+
			"database, and give every time an explicit zone (tz.Load or time.UTC) instead of the host's Local.",
			strings.Join(found, "\n  "))
	}
}

func TestZoneReadsFindsEveryHostZoneRead(t *testing.T) {
	t.Parallel()
	read := func(source string, test bool) []string {
		fset := token.NewFileSet()
		file, err := parser.ParseFile(fset, "example.go", source, parser.SkipObjectResolution)
		if err != nil {
			t.Fatal(err)
		}
		return zoneReads(fset, file, test)
	}
	source := `package example

import (
	clock "time"
	_ "time/tzdata"
)

func zones(at clock.Time) {
	clock.LoadLocation("Asia/Tokyo")
	clock.LoadLocationFromTZData("Asia/Tokyo", nil)
	_ = at.In(clock.Local)
	_ = at.Local()
	_ = at.In(clock.UTC)
	_ = at.UTC()
}
`
	want := []string{
		`5: imports "time/tzdata"`,
		"9: time.LoadLocation",
		"10: time.LoadLocationFromTZData",
		"11: time.Local",
		"12: the Local method of a time",
	}
	if got := read(source, false); !slices.Equal(got, want) {
		t.Fatalf("zoneReads = %q, want %q", got, want)
	}
	// A test may set time.Local to show the code ignores it.
	if got := read(source, true); !slices.Equal(got, slices.Delete(slices.Clone(want), 3, 4)) {
		t.Fatalf("zoneReads in a test = %q", got)
	}
	if got := read("package example\n\nimport . \"time\"\n", false); !slices.Equal(got, []string{`3: dot-imports "time"`}) {
		t.Fatalf("zoneReads of a dot import = %q", got)
	}
}

// goPackage is a package of the module, with the imports of its non-test files.
type goPackage struct {
	path    string
	imports []string
}

// goPackages reads every package of the module the go command builds, as go build would on this platform.
func goPackages(t *testing.T, root string) map[string]goPackage {
	t.Helper()
	packages := map[string]goPackage{}
	err := filepath.WalkDir(root, func(dir string, entry fs.DirEntry, err error) error {
		if err != nil || !entry.IsDir() {
			return err
		}
		if dir != root && skipped(entry.Name()) {
			return filepath.SkipDir
		}
		found, err := build.Default.ImportDir(dir, 0)
		if errors.As(err, new(*build.NoGoError)) {
			return nil
		}
		if err != nil {
			return err
		}
		rel, err := filepath.Rel(root, dir)
		if err != nil {
			return err
		}
		path := module
		if rel != "." {
			path += "/" + filepath.ToSlash(rel)
		}
		packages[path] = goPackage{path, found.Imports}
		return nil
	})
	if err != nil {
		t.Fatal(err)
	}
	if len(packages) < 50 {
		t.Fatalf("read %d packages under %s; the walk missed the module", len(packages), root)
	}
	return packages
}

// under reports whether an import path is one of the paths or inside one of them.
func under(path string, prefixes ...string) bool {
	for _, prefix := range prefixes {
		if path == prefix || strings.HasPrefix(path, prefix+"/") {
			return true
		}
	}
	return false
}

func internal(names ...string) []string {
	paths := make([]string, len(names))
	for i, name := range names {
		paths[i] = module + "/internal/" + name
	}
	return paths
}

// ioImports is what a pure rule never imports: the process, files, the network, a database, logging and AWS.
var ioImports = []string{"os", "net", "database/sql", "syscall", "log", "plugin", "github.com/aws", "github.com/jackc"}

var featureDomain = regexp.MustCompile(`^` + regexp.QuoteMeta(module) + `/internal/api/features/[^/]+/domain(?:/|$)`)

// layer is one rule of the package layering: what the packages it covers may not import, and the way out.
type layer struct {
	covers  func(path string) bool
	refuses func(imported string) bool
	instead string
}

var layers = []layer{
	{
		covers: func(path string) bool { return under(path, internal("domain")...) },
		refuses: func(imported string) bool {
			return under(imported, module) && !under(imported, internal("domain", "contract", "js", "jsjson", "tz")...) ||
				under(imported, ioImports...)
		},
		instead: "internal/domain holds pure domain rules. Keep the I/O in the caller (internal/api, internal/control, " +
			"internal/connectors or internal/runtime) and pass the rule the values it reads.",
	},
	{
		covers: featureDomain.MatchString,
		refuses: func(imported string) bool {
			return under(imported, internal("api")...) && !featureDomain.MatchString(imported) ||
				under(imported, internal("store", "control", "runtime", "awssdk", "logging")...) || under(imported, ioImports...)
		},
		instead: "A feature's domain package holds its rules without I/O, below its handler and routes. Put what " +
			"reads the store, the platform or a provider in the feature's handler package and pass the rule values.",
	},
	{
		covers: func(path string) bool { return under(path, internal("runtime")...) },
		refuses: func(imported string) bool {
			return under(imported, internal("api", "control", "store", "connectors")...)
		},
		instead: "The Code Runtime returns candidates and evidence and holds no authority or provider credentials. " +
			"Return what the API must record through the runtime contract (internal/contract/runtime).",
	},
	{
		covers:  func(path string) bool { return under(path, internal("connectors")...) },
		refuses: func(imported string) bool { return under(imported, internal("api", "control", "store", "runtime")...) },
		instead: "A connector adapts one provider and returns what it answered; the API decides and records. Take " +
			"the values the adapter needs as arguments, or define the interface it needs in the connector.",
	},
	{
		covers: func(path string) bool { return under(path, internal("store")...) },
		refuses: func(imported string) bool {
			return under(imported, internal("api", "control", "runtime", "connectors")...)
		},
		instead: "The canonical store sits below the API and the control plane. Keep the rule that needs them in " +
			"the caller, or move what the store shares into internal/domain.",
	},
	{
		covers: func(path string) bool { return under(path, internal("contract", "js", "jsjson", "tz")...) },
		refuses: func(imported string) bool {
			return under(imported, module) && !under(imported, internal("contract", "js", "jsjson", "tz")...)
		},
		instead: "The contract types, the JavaScript-exact strings and JSON, and the time zones are shared by every " +
			"layer and import none of them. Move the dependent part to the package that uses it.",
	},
}

func TestPackagesImportOnlyTheLayersBelowThem(t *testing.T) {
	t.Parallel()
	packages := goPackages(t, moduleRoot(t))
	found := map[string][]string{}
	for _, p := range packages {
		for _, rule := range layers {
			if !rule.covers(p.path) {
				continue
			}
			for _, imported := range p.imports {
				if rule.refuses(imported) {
					found[rule.instead] = append(found[rule.instead],
						strings.TrimPrefix(p.path, module+"/")+" imports "+strings.TrimPrefix(imported, module+"/"))
				}
			}
		}
	}
	for instead, imports := range found {
		slices.Sort(imports)
		t.Errorf("%s\n  %s", instead, strings.Join(imports, "\n  "))
	}
}

// testSupport answers, for each command, the import chain that links test support into it: the testing package,
// which every test helper of the module (apitest, the *test packages, the browser fixture) imports.
func testSupport(packages map[string]goPackage) map[string][]string {
	found := map[string][]string{}
	for _, command := range packages {
		if !under(command.path, module+"/cmd") {
			continue
		}
		from := map[string]string{command.path: ""}
		queue := []string{command.path}
		for len(queue) > 0 && found[command.path] == nil {
			current := queue[0]
			queue = queue[1:]
			for _, imported := range packages[current].imports {
				if under(imported, "testing") {
					chain := []string{imported}
					for at := current; at != ""; at = from[at] {
						chain = append(chain, strings.TrimPrefix(at, module+"/"))
					}
					slices.Reverse(chain)
					found[command.path] = chain
					break
				}
				if _, seen := from[imported]; !seen && packages[imported].path != "" {
					from[imported] = current
					queue = append(queue, imported)
				}
			}
		}
	}
	return found
}

func TestCommandsLinkNoTestSupport(t *testing.T) {
	t.Parallel()
	packages := goPackages(t, moduleRoot(t))
	found := testSupport(packages)
	for _, command := range slices.Sorted(maps.Keys(found)) {
		chain := found[command]
		t.Errorf("%s links test support: %s. Test doubles and fixtures never reach a product command; move what "+
			"the command needs out of the package that imports testing.", chain[0], strings.Join(chain, " → "))
	}
	// The check reads the commands; an empty set would pass by checking nothing.
	if _, ok := packages[module+"/cmd/api"]; !ok {
		t.Fatal("cmd/api is not among the packages read")
	}
	chain := testSupport(map[string]goPackage{
		module + "/cmd/api":              {module + "/cmd/api", []string{"fmt", module + "/internal/api/server"}},
		module + "/internal/api/server":  {module + "/internal/api/server", []string{module + "/internal/api/apitest"}},
		module + "/internal/api/apitest": {module + "/internal/api/apitest", []string{"testing"}},
	})[module+"/cmd/api"]
	if !slices.Equal(chain, []string{"cmd/api", "internal/api/server", "internal/api/apitest", "testing"}) {
		t.Fatalf("testSupport = %q", chain)
	}
}
