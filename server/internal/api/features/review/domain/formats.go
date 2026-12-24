package reviewdomain

import (
	"regexp"
	"strings"
	"unicode/utf8"

	"github.com/haandol/milo/server/internal/js"
	"github.com/haandol/milo/server/internal/jsjson"
)

// The registered dependency declaration formats: the one list of formats in which the control service finds
// a pull request's new external dependencies in its actual diff, whatever the review says. An entry added to
// a compared format is a new dependency by name; a line added to any other registered format is an
// unconfirmed dependency, since its entries are not compared one by one. A new dependency in a format this
// list does not register counts only when the review reports it. Register a format here, and only here;
// `docs/operations.md` describes the rule for operators.
//
// File patterns match the trailing segments of a repository path: `*` stands for one or more characters
// within one segment, a `**` segment for any number of directories, and a trailing `**` for any path below.

// ProjectManifests are the project manifests of the common ecosystems: npm, Deno and JSR, Bower, Elm,
// Composer, Go, Cargo, Python, Ruby, Maven, Gradle, sbt, Leiningen and the Clojure CLI, .NET and MSBuild C++,
// Swift Package Manager, CocoaPods and Carthage, Dart and Flutter, Mix, rebar3, Cabal, Julia, Shards, DUB,
// Nimble, Zig, Gleam, CPAN, CMake, Meson, Conan, vcpkg, Bazel and Buck, Helm charts, and R packages. A
// directory holding any of them is a package or service unit, and each declares that project's external
// dependencies, so the two readings never disagree about an ecosystem.
var ProjectManifests = []string{
	"package.json", "deno.json", "deno.jsonc", "jsr.json", "bower.json", "elm.json", "composer.json", "go.mod",
	"Cargo.toml", "pyproject.toml", "setup.py", "setup.cfg", "Pipfile", "requirements.txt", "Gemfile", "gems.rb",
	"*.gemspec", "pom.xml", "build.gradle", "build.gradle.kts", "build.sbt", "project.clj", "deps.edn", "*.csproj",
	"*.fsproj", "*.vbproj", "*.vcxproj", "Package.swift", "*.podspec", "Podfile", "Cartfile", "pubspec.yaml",
	"mix.exs", "rebar.config", "*.cabal", "Project.toml", "shard.yml", "dub.json", "dub.sdl", "*.nimble",
	"build.zig", "build.zig.zon", "gleam.toml", "cpanfile", "CMakeLists.txt", "meson.build", "conanfile.txt",
	"conanfile.py", "vcpkg.json", "BUILD", "BUILD.bazel", "BUCK", "Chart.yaml", "DESCRIPTION",
}

// ComparedManifests are the project manifests whose dependency entries are compared one by one; see also
// requirementLists.
var ComparedManifests = []string{"package.json", "composer.json", "go.mod"}

// requirementLists are pip requirement and constraint lists, compared requirement by requirement: any `.txt`
// file whose name holds `requirements` or `constraints` (`dev-requirements.txt`, `constraints-ci.txt`) and
// every `.txt` file under a `requirements/` directory, in any letter case. A list another pip list includes by
// path is one too.
var requirementLists = js.MustRegexp(`(^|\/)[^/]*(requirements|constraints)[^/]*\.txt$|(^|\/)requirements\/(.+\/)?[^/]+\.txt$`, "i")

// OtherDeclarations are dependency declarations that belong to no single project, or that a build reads
// besides its manifest.
var OtherDeclarations = []string{
	// Every pip-tools input list, whatever its name, and Conda environments.
	"*.in", "environment.yml", "environment.yaml",
	// Every Gradle script (script plugins such as `gradle/dependencies.gradle` included), version catalog and
	// the `buildSrc` build logic, where coordinates are commonly declared in code.
	"*.gradle", "*.gradle.kts", "*.versions.toml", "buildSrc/**",
	// sbt build definitions and the meta-build sources of `project/`, such as `project/plugins.sbt` and
	// `project/Dependencies.scala`.
	"*.sbt", "project/**/*.scala",
	// MSBuild property and target files a project imports (`Directory.Build.props`, `Directory.Build.targets`
	// and the central package versions of `Directory.Packages.props` included), legacy NuGet package lists and
	// .NET local tools.
	"*.props", "*.targets", "packages.config", ".config/dotnet-tools.json",
	// CMake modules and scripts, which fetch packages with `CPMAddPackage`, `FetchContent` or
	// `ExternalProject`.
	"*.cmake",
	// Workspace and multi-project files: Haskell Stack, Go workspaces and dep, Bazel modules and workspaces,
	// pnpm workspaces.
	"stack.yaml", "go.work", "Gopkg.toml", "MODULE.bazel", "WORKSPACE", "WORKSPACE.bazel", "pnpm-workspace.yaml",
	// Import maps, Meson wraps and Unity package manifests.
	"import-map.json", "import_map.json", "importmap.json", "importmap.rb", "subprojects/*.wrap",
	"Packages/manifest.json",
}

// Lockfiles record how declarations resolved; one that changes without its manifest is unconfirmed.
var Lockfiles = []string{
	"package-lock.json", "npm-shrinkwrap.json", "pnpm-lock.yaml", "yarn.lock", "bun.lock", "bun.lockb",
	"composer.lock", "go.sum", "Cargo.lock", "poetry.lock", "Pipfile.lock", "uv.lock", "Gemfile.lock",
	"pubspec.lock", "mix.lock", "Podfile.lock", "Package.resolved", "Cartfile.resolved", "deno.lock",
	"packages.lock.json", "gradle.lockfile", "renv.lock", "Packages/packages-lock.json",
}

// SubmoduleDeclarations are Git's submodule declarations: an added line may bring in another repository's code.
var SubmoduleDeclarations = []string{".gitmodules"}

// externalSpecifier is a module specifier or URL naming code outside the repository that no declaration file
// records: npm and JSR registry specifiers, which Deno and Bun fetch by themselves, and absolute and
// protocol-relative URLs. Relative paths, bare names a manifest resolves and built-in modules (`node:`, `bun:`)
// are not.
var externalSpecifier = js.MustRegexp(`^(npm:|jsr:|https?:\/\/|\/\/)`, "i")

// externalURL is an absolute or protocol-relative URL, the only way a tag or a stylesheet loads code from
// elsewhere.
var externalURL = js.MustRegexp(`^(https?:)?\/\/`, "i")

// InlineDeclaration is one way code declares or brings in external code by itself, for the files whose names
// Files matches.
type InlineDeclaration struct {
	files *js.Regexp
	// References are the external references content makes in this form, each as the text it is written with.
	References func(content string) []string
}

// Applies reports whether the form applies to a file of path.
func (d InlineDeclaration) Applies(path string) bool { return d.files.Test(path) }

// matches are the non-empty texts of the first group of `groups` that took part in each match, in order.
func matches(content string, pattern *js.Regexp, groups ...int) []string {
	var found []string
	for _, m := range pattern.All(content) {
		for _, n := range groups {
			if text, ok := group(content, m, n); ok {
				if text != "" {
					found = append(found, text)
				}
				break
			}
		}
	}
	return found
}

func filter(values []string, keep func(string) bool) []string {
	var kept []string
	for _, value := range values {
		if keep(value) {
			kept = append(kept, value)
		}
	}
	return kept
}

var (
	gemfileStart   = js.MustRegexp(`^gemfile\b.*(\bdo\b(\s*\|[^|]*\|)?$|\{)`, "")
	gemfileOpensDo = js.MustRegexp(`\bdo\b(\s*\|[^|]*\|)?$`, "")
	gemfileOpens   = js.MustRegexp(`^(if|unless|case|while|until|begin)\b`, "")
	gemfileEnds    = js.MustRegexp(`^end\b`, "")
)

// withoutRubyComment drops a line's comment as `replace(/(^|\s)#(?!\{).*$/, ”)` does: from the first `#` at
// the line start or after white space that opens no interpolation and is followed by nothing that ends a line,
// together with that white space.
func withoutRubyComment(line string) string {
	for i := 0; i < len(line); {
		r, size := utf8.DecodeRuneInString(line[i:])
		hash := -1
		if i == 0 && r == '#' {
			hash = 0
		} else if jsjson.IsSpace(r) && strings.HasPrefix(line[i+size:], "#") {
			hash = i + size
		}
		if hash >= 0 {
			rest := line[hash+1:]
			if !strings.HasPrefix(rest, "{") && !strings.ContainsFunc(rest, isLineTerminator) {
				return line[:i]
			}
		}
		i += size
	}
	return line
}

// inlineGemfiles are every line of each Ruby `bundler/inline` block, `gemfile do … end` or `gemfile { … }`,
// whose gems Bundler installs when the script runs. A block runs to the line that closes it, nested `do`
// blocks, conditionals and braces included, or to the end of the file when nothing closes it; comments are
// left out.
func inlineGemfiles(content string) []string {
	split := lines(content)
	trimmed := make([]string, len(split))
	for i, line := range split {
		trimmed[i] = jsjson.Trim(withoutRubyComment(line))
	}
	var found []string
	for start := 0; start < len(trimmed); start++ {
		if !gemfileStart.Test(trimmed[start]) {
			continue
		}
		depth := 0
		at := start
		for ; at < len(trimmed); at++ {
			line := trimmed[at]
			if line != "" {
				found = append(found, line)
			}
			if gemfileOpensDo.Test(line) {
				depth++
			}
			if gemfileOpens.Test(line) {
				depth++
			}
			if gemfileEnds.Test(line) {
				depth--
			}
			depth += strings.Count(line, "{") - strings.Count(line, "}")
			if depth <= 0 {
				break
			}
		}
		start = at
	}
	return found
}

// pythonScriptBlocks are the contents of the inline script metadata blocks of a Python script, as
// /^# \/\/\/ script[ \t]*\r?\n((?:^#(?:[ \t].*)?\r?\n)*?)^# \/\/\/[ \t]*$/gm captures them: a block opens on a
// line start with `# /// script`, holds lines that are `#` alone or `#` followed by a space or tab, and closes
// at the first line that is `# ///` with nothing but spaces and tabs after it before a line end.
func pythonScriptBlocks(content string) []string {
	var found []string
	for p := 0; p < len(content); {
		if p > 0 {
			r, _ := utf8.DecodeLastRuneInString(content[:p])
			if !isLineTerminator(r) {
				_, size := utf8.DecodeRuneInString(content[p:])
				p += size
				continue
			}
		}
		end, block, ok := pythonScriptBlock(content, p)
		if !ok {
			_, size := utf8.DecodeRuneInString(content[p:])
			p += size
			continue
		}
		found = append(found, block)
		p = end
		if p == len(content) {
			break
		}
	}
	return found
}

// pythonScriptBlock matches one block at p: where the match ends, and its content.
func pythonScriptBlock(content string, p int) (int, string, bool) {
	at, ok := lineBreak(content, skipBlanks(content, prefixAt(content, p, "# /// script")))
	if !ok {
		return 0, "", false
	}
	begin := at
	for {
		if close := prefixAt(content, at, "# ///"); close >= 0 {
			after := skipBlanks(content, close)
			if after == len(content) {
				return after, content[begin:at], true
			}
			if r, _ := utf8.DecodeRuneInString(content[after:]); isLineTerminator(r) {
				return after, content[begin:at], true
			}
		}
		next := prefixAt(content, at, "#")
		if next < 0 {
			return 0, "", false
		}
		if next < len(content) && (content[next] == ' ' || content[next] == '\t') {
			for next < len(content) {
				r, size := utf8.DecodeRuneInString(content[next:])
				if isLineTerminator(r) {
					break
				}
				next += size
			}
		}
		if at, ok = lineBreak(content, next); !ok {
			return 0, "", false
		}
	}
}

// prefixAt is the offset after prefix when content holds it at p, else -1.
func prefixAt(content string, p int, prefix string) int {
	if p < 0 || !strings.HasPrefix(content[p:], prefix) {
		return -1
	}
	return p + len(prefix)
}

// skipBlanks is the offset after the spaces and tabs at p; -1 stays -1.
func skipBlanks(content string, p int) int {
	if p < 0 {
		return p
	}
	for p < len(content) && (content[p] == ' ' || content[p] == '\t') {
		p++
	}
	return p
}

// lineBreak is the offset after `\r?\n` at p.
func lineBreak(content string, p int) (int, bool) {
	if p < 0 {
		return 0, false
	}
	if strings.HasPrefix(content[p:], "\r\n") {
		return p + 2, true
	}
	if strings.HasPrefix(content[p:], "\n") {
		return p + 1, true
	}
	return 0, false
}

// scalaDirective is a Scala CLI directive on one line: lines end at every JavaScript line terminator, as `^`
// and `$` of the multiline expression they come from do.
var scalaDirective = js.MustRegexp(`^[ \t]*(\/\/>[ \t]*using[ \t]+\S*(?:dep|lib|repo|repositor|plugin)\S*[ \t]+.*?)[ \t]*$`, "i")

func scalaDirectives(content string) []string {
	var found []string
	start := 0
	for i := 0; i <= len(content); {
		if i < len(content) {
			r, size := utf8.DecodeRuneInString(content[i:])
			if !isLineTerminator(r) {
				i += size
				continue
			}
			found = append(found, matches(content[start:i], scalaDirective, 1)...)
			i += size
			start = i
			continue
		}
		found = append(found, matches(content[start:], scalaDirective, 1)...)
		break
	}
	return found
}

var (
	jsSpecifier = js.MustRegexp(
		`(?:\bfrom|\bimport|\brequire|\bimportScripts|\bnew\s+(?:Shared)?Worker|\bimport\.meta\.resolve)\s*\(?\s*`+
			`(?:'([^'"`+"`"+`\s]+)'|"([^'"`+"`"+`\s]+)"|`+"`"+`([^'"`+"`"+`\s]+)`+"`"+`)`, "")
	jsReference     = js.MustRegexp(`\/\/\/\s*<reference\s+(?:types|path|lib)\s*=\s*(?:'([^'"]+)'|"([^'"]+)")`, "")
	jsxImportSource = js.MustRegexp(`@jsxImportSource\s+(\S+)`, "")
	markupTag       = js.MustRegexp(`<(script|link)\b[^>]*?\s(src|href)\s*=\s*\{?\s*`+
		`(?:'(.*?)'|"(.*?)"|`+"`(.*?)`"+`|([^\s>]+))`, "is")
	importMap       = js.MustRegexp(`<script\b[^>]*\btype\s*=\s*['"]?importmap\b[^>]*>([\s\S]*?)<\/script>`, "i")
	quotedSpecifier = js.MustRegexp(`'([^'"\s]+)'|"([^'"\s]+)"`, "")
	stylesheet      = js.MustRegexp(`@import\s+(?:url\(\s*)?(?:'([^'")\s;]+)'|"([^'")\s;]+)"|([^'")\s;]+))`, "")
	kotlinScript    = js.MustRegexp(`(@file\s*:\s*(?:DependsOn|Repository)\s*\([^)]*\))`, "")
	groovyGrape     = js.MustRegexp(`(@Grab(?:Resolver|Config)?\s*\([^)]*\))`, "")
	ammonite        = js.MustRegexp(`(\bimport\s+\$(?:ivy|dep)\.\S+)`, "")
	notebookInstall = js.MustRegexp(`([%!]\s*(?:pip3?|conda|mamba|micromamba|uv\s+pip|poetry|npm|yarn|pnpm)\s+(?:install|add)\b[^"\\\n]*)`, "")
	goGenerate      = js.MustRegexp(`\/\/go:generate\s+go\s+run\s+(\S+@\S+)`, "")
)

// InlineDeclarations are the ways code declares or brings in external code by itself, by the file names each
// applies to. Each pattern quoted by its JavaScript form takes the quote it opened with as its own alternative,
// as the backreference of that form does.
var InlineDeclarations = []InlineDeclaration{
	{
		// JavaScript and TypeScript module specifiers, also inside components, MDX and HTML module scripts:
		// static and dynamic imports, re-exports, `require`, worker scripts, triple-slash references and the
		// JSX import source pragma.
		files: js.MustRegexp(`\.(m?[jt]sx?|c[jt]s|vue|svelte|astro|mdx|html?)$`, "i"),
		References: func(content string) []string {
			found := matches(content, jsSpecifier, 1, 2, 3)
			found = append(found, matches(content, jsReference, 1, 2)...)
			found = append(found, matches(content, jsxImportSource, 1)...)
			return filter(found, externalSpecifier.Test)
		},
	},
	{
		// Script and stylesheet tags of markup, components and server templates, attributes on any line, and
		// the URLs an import map maps modules to.
		files: js.MustRegexp(`\.(html?|xhtml|vue|svelte|astro|[jt]sx|mdx|php|erb|ejs|hbs|handlebars|mustache|njk|liquid|jinja2?|j2|twig|cshtml|razor|jsp|gohtml|tmpl)$`, "i"),
		References: func(content string) []string {
			var found []string
			for _, m := range markupTag.All(content) {
				tag, _ := group(content, m, 1)
				attribute, _ := group(content, m, 2)
				if (js.LowerASCII(tag) == "script") != (js.LowerASCII(attribute) == "src") {
					continue
				}
				var url string
				for n := 3; n <= 6; n++ {
					if text, ok := group(content, m, n); ok {
						url = text
						break
					}
				}
				if externalURL.Test(url) {
					found = append(found, url)
				}
			}
			for _, m := range importMap.All(content) {
				body, _ := group(content, m, 1)
				found = append(found, filter(matches(body, quotedSpecifier, 1, 2), externalSpecifier.Test)...)
			}
			return found
		},
	},
	{
		// Stylesheet imports of CSS and its preprocessors, also inside components and HTML.
		files: js.MustRegexp(`\.(css|scss|sass|less|styl|pcss|postcss|vue|svelte|astro|html?)$`, "i"),
		References: func(content string) []string {
			return filter(matches(content, stylesheet, 1, 2, 3), externalURL.Test)
		},
	},
	{
		// A Python script's inline metadata block, whose dependencies a script runner installs: every line of it.
		files: js.MustRegexp(`\.pyw?$`, "i"),
		References: func(content string) []string {
			var found []string
			for _, block := range pythonScriptBlocks(content) {
				for _, line := range lines(block) {
					if line = jsjson.Trim(line); line != "" && line != "#" {
						found = append(found, line)
					}
				}
			}
			return found
		},
	},
	{
		// Ruby scripts' bundler/inline Gemfile blocks.
		files:      js.MustRegexp(`\.(rb|rake)$`, "i"),
		References: inlineGemfiles,
	},
	{
		// Kotlin script dependency and repository annotations.
		files:      js.MustRegexp(`\.kts$`, "i"),
		References: func(content string) []string { return matches(content, kotlinScript, 1) },
	},
	{
		// Groovy Grape annotations.
		files:      js.MustRegexp(`\.(groovy|gvy|gy|gsh)$`, "i"),
		References: func(content string) []string { return matches(content, groovyGrape, 1) },
	},
	{
		// Scala CLI directives of Scala and Java sources, and Ammonite `$ivy` imports.
		files: js.MustRegexp(`\.(scala|sc|java)$`, "i"),
		References: func(content string) []string {
			return append(scalaDirectives(content), matches(content, ammonite, 1)...)
		},
	},
	{
		// Package installs a notebook cell runs.
		files:      js.MustRegexp(`\.ipynb$`, "i"),
		References: func(content string) []string { return matches(content, notebookInstall, 1) },
	},
	{
		// A Go generator run at a module version no go.mod records.
		files:      js.MustRegexp(`\.go$`, ""),
		References: func(content string) []string { return matches(content, goGenerate, 1) },
	},
}

// patternSource is the Go expression of one file pattern, matched against a path's trailing segments.
func patternSource(pattern string) string {
	parts := strings.Split(pattern, "/")
	var b strings.Builder
	for index, part := range parts {
		last := index == len(parts)-1
		if part == "**" {
			if last {
				b.WriteString(js.Dot + "+")
			} else {
				b.WriteString(`(?:[^/]+/)*`)
			}
			continue
		}
		literals := strings.Split(part, "*")
		for i, literal := range literals {
			if i > 0 {
				b.WriteString(`[^/]+`)
			}
			b.WriteString(regexp.QuoteMeta(literal))
		}
		if !last {
			b.WriteByte('/')
		}
	}
	return b.String()
}

// PathMatcher reports whether a repository path matches any of patterns, each at a segment boundary of the
// path's end.
func PathMatcher(patterns []string) func(path string) bool {
	sources := make([]string, len(patterns))
	for i, pattern := range patterns {
		sources[i] = patternSource(pattern)
	}
	expression := regexp.MustCompile(`(^|/)(?:` + strings.Join(sources, "|") + `)$`)
	return expression.MatchString
}
