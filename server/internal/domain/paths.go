package domain

import (
	"regexp"
	"strings"

	"github.com/haandol/milo/server/internal/js"
)

// The path rules below match as JavaScript regular expressions do. A case-insensitive rule folds ASCII letters
// only, as a JavaScript expression without the unicode flag does for ASCII patterns, so its Go expression is
// written in lowercase and matched against the path with its ASCII letters lowered (js.LowerASCII).
// JavaScript's `.` matches no line terminator (\n, \r, U+2028, U+2029); js.Dot stands for it.

var (
	protectedSegments = regexp.MustCompile(`(^|/)(agents\.md|design\.md|\.github|\.gitlab-ci\.yml|\.codex|\.milo|auth|authorization|permissions?|polic(?:y|ies)|security)(/|$)`)
	ciDirectory       = regexp.MustCompile(`(^|/)(\.github|\.gitlab|\.circleci|\.buildkite)(/|$)`)
)

// ciPipelineNames are the file names of the external CI pipelines, shared by both file patterns below.
const ciPipelineNames = `\.gitlab-ci\.ya?ml|Jenkinsfile[^/]*|buildspec[^/]*\.ya?ml|azure-pipelines[^/]*\.ya?ml|\.travis\.ya?ml|bitbucket-pipelines\.ya?ml`

// checkSettingsNames are build, package and test-runner settings that also decide which checks run.
const checkSettingsNames = `Makefile|package\.json|(?:build|settings)\.gradle(?:\.kts)?|gradle\.properties|pom\.xml|pyproject\.toml|setup\.cfg|tox\.ini|noxfile\.py|pytest\.ini|conftest\.py|Rakefile|\.rspec|\.mocharc[^/]*|karma\.conf[^/]*|(?:jest|vitest|playwright|cypress)\.(?:config|setup|workspace)[^/]*|tsconfig[^/]*\.json|eslint\.config[^/]*|\.eslintrc[^/]*`

var (
	checkConfigurationFile = regexp.MustCompile(`(?:^|/)(?:` + ciPipelineNames + `|` + checkSettingsNames + `)$`)
	ciPipelineFile         = regexp.MustCompile(`(?:^|/)(?:` + ciPipelineNames + `)$`)
	testDirectory          = regexp.MustCompile(`(^|/)(tests?|Tests?|__tests__|specs?|Specs?|e2e|androidTest|integrationTest|testFixtures|__snapshots__|__Snapshots__|testdata)/`)
	testFile               = regexp.MustCompile(`[._](test|spec)\.[^/.]+$|\.(snap|ambr)$|\.approved\.[^/.]+$|(^|/)test_[^/]+\.(py|rb)$|(^|/)tests\.(py|rs)$|(Tests?|Specs?)\.(java|kts?|groovy|scala|cs|fs|vb|swift|m|mm|php|cc|cpp|cxx)$|[a-z0-9]IT\.(java|kt)$`)
	// documentation is prose: Markdown, reStructuredText, AsciiDoc and plain-text files, and anything under
	// `docs/` (case-insensitive).
	documentation = regexp.MustCompile(`(?:^|/)docs/|\.(?:md|mdx|markdown|rst|adoc|asciidoc|txt)$`)
	sensitivePath = regexp.MustCompile(`(^|/)(\.env(?:\.` + js.Dot + `*)?|auth\.json|credentials(?:\.json)?|id_rsa|id_ed25519|` + js.Dot + `*\.pem|` + js.Dot + `*\.key)$`)
)

// IsCheckConfigurationPath reports whether a file defines which checks run, on what and how strictly: CI
// pipelines (GitHub, GitLab including its included files, CircleCI, Buildkite, CodeBuild, Jenkins, Azure,
// Travis, Bitbucket), package scripts and Makefiles, Gradle and Maven builds, Python project and test-runner
// settings (pyproject, setup.cfg, tox, nox, pytest, conftest), Ruby Rake and RSpec settings, JavaScript
// test-runner settings (Jest, Vitest, Mocha, Karma, Playwright, Cypress) and TypeScript and lint
// configuration. Adding such a file changes the checks as much as editing one does.
func IsCheckConfigurationPath(path string) bool {
	return ciDirectory.MatchString(path) || checkConfigurationFile.MatchString(path)
}

// IsCiPipelinePath reports whether a file defines an external CI pipeline (GitHub, GitLab, CircleCI,
// Buildkite, CodeBuild, Jenkins, Azure, Travis or Bitbucket), as opposed to build, package or test-runner
// settings.
func IsCiPipelinePath(path string) bool {
	return ciDirectory.MatchString(path) || ciPipelineFile.MatchString(path)
}

// IsTestPath reports whether a file is a test by the common conventions of JavaScript, TypeScript, Go,
// Python, Ruby, Elixir, Dart, Java, Kotlin, Scala, Groovy, C#, F#, Swift, Objective-C, PHP and C/C++: a test
// directory (`test/`, `tests/`, `Tests/`, `spec/`, `__tests__/`, `e2e/`, Gradle's `androidTest/`,
// `integrationTest/` and `testFixtures/`) or a test file name (`*.test.*`, `*.spec.*`, `*_test.*`,
// `*_spec.*`, `test_*.py`, Django's `tests.py`, Rust's out-of-line `tests.rs` module, `*Test`, `*Tests`,
// `*Spec` and `*IT` classes). The expectations tests compare with are tests too: Jest, Vitest and insta
// snapshots (`__snapshots__/`, `*.snap`), syrupy (`*.ambr`), Swift SnapshotTesting (`__Snapshots__/`),
// ApprovalTests (`*.approved.*`) and Go's `testdata/` golden files. A test of a convention none of these name
// is not recognised by its path alone.
func IsTestPath(path string) bool {
	return testDirectory.MatchString(path) || testFile.MatchString(path)
}

// IsDocumentationPath reports whether a path is prose documentation, which no program executes. A test file
// is a test even when its name reads as documentation (`guide.test.md`).
func IsDocumentationPath(path string) bool {
	return documentation.MatchString(js.LowerASCII(path)) && !IsTestPath(path)
}

// IsProtectedPath reports whether changes to the path affect authority, execution instructions, policies or
// the checks themselves: the harness instructions, decision documents, authorization and security code, and
// every CI, build and test-runner configuration file (see IsCheckConfigurationPath).
func IsProtectedPath(path string) bool {
	return protectedSegments.MatchString(js.LowerASCII(path)) || strings.HasPrefix(path, "docs/adr/") ||
		IsCheckConfigurationPath(path)
}

// IsSensitivePath reports whether a path names a file that holds credentials or keys: environment files,
// auth and credential files, SSH private keys, and `.pem` and `.key` files.
func IsSensitivePath(path string) bool {
	return sensitivePath.MatchString(path)
}

// MatchesPath reports whether a repository path matches a glob of the rubric: `**` matches any run of
// characters, `/` included, and `*` any run within one path segment; every other character matches itself.
// As in JavaScript, `**` matches no line terminator.
func MatchesPath(path, pattern string) bool {
	var tokens []globToken
	for i, part := range strings.Split(pattern, "**") {
		if i > 0 {
			tokens = append(tokens, globToken{kind: anyRun})
		}
		for j, literal := range strings.Split(part, "*") {
			if j > 0 {
				tokens = append(tokens, globToken{kind: segmentRun})
			}
			for _, r := range literal {
				tokens = append(tokens, globToken{kind: literalRune, r: r})
			}
		}
	}
	text := []rune(path)
	// matched[i][j] memoizes whether tokens[i:] match text[j:]: 0 unknown, 1 yes, 2 no.
	matched := make([][]byte, len(tokens)+1)
	for i := range matched {
		matched[i] = make([]byte, len(text)+1)
	}
	var match func(i, j int) bool
	match = func(i, j int) bool {
		if i == len(tokens) {
			return j == len(text)
		}
		if state := matched[i][j]; state != 0 {
			return state == 1
		}
		ok := false
		switch token := tokens[i]; token.kind {
		case literalRune:
			ok = j < len(text) && text[j] == token.r && match(i+1, j+1)
		default:
			for k := j; ; k++ {
				if match(i+1, k) {
					ok = true
					break
				}
				if k == len(text) || !token.consumes(text[k]) {
					break
				}
			}
		}
		if ok {
			matched[i][j] = 1
		} else {
			matched[i][j] = 2
		}
		return ok
	}
	return match(0, 0)
}

type globKind int

const (
	literalRune globKind = iota
	segmentRun
	anyRun
)

type globToken struct {
	kind globKind
	r    rune
}

// consumes reports whether a run token may take the character: `*` stops at `/`, `**` at a line terminator,
// as JavaScript's `[^/]*` and `.*` do.
func (t globToken) consumes(r rune) bool {
	if t.kind == segmentRun {
		return r != '/'
	}
	return r != '\n' && r != '\r' && r != 0x2028 && r != 0x2029
}
