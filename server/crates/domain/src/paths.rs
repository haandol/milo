//! Classes of repository paths. A rule that ignores case folds ASCII letters only: its expression is written in lowercase
//! and matched against the path with its ASCII letters lowered.

use std::sync::LazyLock;

use regex::Regex;

static PROTECTED_SEGMENTS: LazyLock<Regex> = LazyLock::new(|| {
    js::ascii_pattern(
        r"(^|/)(agents\.md|design\.md|\.github|\.gitlab-ci\.yml|\.codex|\.milo|auth|authorization|permissions?|polic(?:y|ies)|security)(/|$)",
    )
});

static CI_DIRECTORY: LazyLock<Regex> =
    LazyLock::new(|| js::ascii_pattern(r"(^|/)(\.github|\.gitlab|\.circleci|\.buildkite)(/|$)"));

/// The file names of the external CI pipelines.
const CI_PIPELINE_NAMES: &str = r"\.gitlab-ci\.ya?ml|Jenkinsfile[^/]*|buildspec[^/]*\.ya?ml|azure-pipelines[^/]*\.ya?ml|\.travis\.ya?ml|bitbucket-pipelines\.ya?ml";

/// The build, package and test-runner settings that also decide which checks run.
const CHECK_SETTINGS_NAMES: &str = r"Makefile|package\.json|(?:build|settings)\.gradle(?:\.kts)?|gradle\.properties|pom\.xml|pyproject\.toml|setup\.cfg|tox\.ini|noxfile\.py|pytest\.ini|conftest\.py|Rakefile|\.rspec|\.mocharc[^/]*|karma\.conf[^/]*|(?:jest|vitest|playwright|cypress)\.(?:config|setup|workspace)[^/]*|tsconfig[^/]*\.json|eslint\.config[^/]*|\.eslintrc[^/]*";

static CI_PIPELINE_FILE: LazyLock<Regex> =
    LazyLock::new(|| js::ascii_pattern(&format!("(?:^|/)(?:{CI_PIPELINE_NAMES})$")));

static CHECK_SETTINGS_FILE: LazyLock<Regex> =
    LazyLock::new(|| js::ascii_pattern(&format!("(?:^|/)(?:{CHECK_SETTINGS_NAMES})$")));

static TEST_DIRECTORY: LazyLock<Regex> = LazyLock::new(|| {
    js::ascii_pattern(
        r"(^|/)(tests?|Tests?|__tests__|specs?|Specs?|e2e|androidTest|integrationTest|testFixtures|__snapshots__|__Snapshots__|testdata)/",
    )
});

static TEST_FILE: LazyLock<Regex> = LazyLock::new(|| {
    js::ascii_pattern(
        r"[._](test|spec)\.[^/.]+$|\.(snap|ambr)$|\.approved\.[^/.]+$|(^|/)test_[^/]+\.(py|rb)$|(^|/)tests\.(py|rs)$|(Tests?|Specs?)\.(java|kts?|groovy|scala|cs|fs|vb|swift|m|mm|php|cc|cpp|cxx)$|[a-z0-9]IT\.(java|kt)$",
    )
});

/// Prose: Markdown, reStructuredText, AsciiDoc and plain-text files, and anything under `docs/`, whatever the case.
static DOCUMENTATION: LazyLock<Regex> =
    LazyLock::new(|| js::ascii_pattern(r"(?:^|/)docs/|\.(?:md|mdx|markdown|rst|adoc|asciidoc|txt)$"));

static CREDENTIALS: LazyLock<Regex> = LazyLock::new(|| credential_names("(?s:.)"));

static SENSITIVE: LazyLock<Regex> = LazyLock::new(|| credential_names(r"[^\x{2028}\x{2029}]"));

/// The names of credential files, whose free part holds the given characters.
fn credential_names(any: &str) -> Regex {
    js::ascii_pattern(&format!(
        r"(^|/)(\.env(?:\.{any}*)?|auth\.json|credentials(?:\.json)?|id_rsa|id_ed25519|{any}*\.pem|{any}*\.key)$"
    ))
}

/// Whether a file defines which checks run, on what and how strictly: CI pipelines (GitHub, GitLab including its
/// included files, CircleCI, Buildkite, CodeBuild, Jenkins, Azure, Travis, Bitbucket), package scripts and Makefiles,
/// Gradle and Maven builds, Python project and test-runner settings (pyproject, setup.cfg, tox, nox, pytest, conftest),
/// Ruby Rake and RSpec settings, JavaScript test-runner settings (Jest, Vitest, Mocha, Karma, Playwright, Cypress) and
/// TypeScript and lint configuration. Adding such a file changes the checks as much as editing one does.
pub fn is_check_configuration_path(path: &str) -> bool {
    is_ci_pipeline_path(path) || CHECK_SETTINGS_FILE.is_match(path)
}

/// Whether a file defines an external CI pipeline (GitHub, GitLab, CircleCI, Buildkite, CodeBuild, Jenkins, Azure,
/// Travis or Bitbucket), as opposed to build, package or test-runner settings.
pub fn is_ci_pipeline_path(path: &str) -> bool {
    CI_DIRECTORY.is_match(path) || CI_PIPELINE_FILE.is_match(path)
}

/// Whether a file is a test by the common conventions of JavaScript, TypeScript, Go, Python, Ruby, Elixir, Dart, Java,
/// Kotlin, Scala, Groovy, C#, F#, Swift, Objective-C, PHP and C/C++: a test directory (`test/`, `tests/`, `Tests/`,
/// `spec/`, `__tests__/`, `e2e/`, Gradle's `androidTest/`, `integrationTest/` and `testFixtures/`) or a test file name
/// (`*.test.*`, `*.spec.*`, `*_test.*`, `*_spec.*`, `test_*.py`, Django's `tests.py`, Rust's out-of-line `tests.rs`
/// module, `*Test`, `*Tests`, `*Spec` and `*IT` classes). The expectations tests compare with are tests too: Jest,
/// Vitest and insta snapshots (`__snapshots__/`, `*.snap`), syrupy (`*.ambr`), Swift SnapshotTesting
/// (`__Snapshots__/`), ApprovalTests (`*.approved.*`) and Go's `testdata/` golden files. A test of a convention none of
/// these name is not recognised by its path alone.
pub fn is_test_path(path: &str) -> bool {
    TEST_DIRECTORY.is_match(path) || TEST_FILE.is_match(path)
}

/// Whether a path is prose documentation, which no program executes. A test file is a test even when its name reads as
/// documentation (`guide.test.md`).
pub fn is_documentation_path(path: &str) -> bool {
    DOCUMENTATION.is_match(&path.to_ascii_lowercase()) && !is_test_path(path)
}

/// Whether changes to the path affect authority, execution instructions, policies or the checks themselves: the harness
/// instructions, decision documents, authorization and security code, and every CI, build and test-runner configuration
/// file (see [`is_check_configuration_path`]).
pub fn is_protected_path(path: &str) -> bool {
    PROTECTED_SEGMENTS.is_match(&path.to_ascii_lowercase())
        || path.starts_with("docs/adr/")
        || is_check_configuration_path(path)
}

/// Whether a path names a file that holds credentials or keys, whose content no snapshot carries:
/// environment files, auth and credential files, SSH private keys, and `.pem` and `.key` files. The rest of a name may
/// hold any character, a line terminator included.
pub fn names_credentials(path: &str) -> bool {
    CREDENTIALS.is_match(path)
}

/// Whether a review tier counts a path as a credential file (see [`names_credentials`]). The recorded classification
/// leaves out a `.pem` or `.key` file, or an `.env` variant, whose name holds U+2028 or U+2029.
pub fn is_sensitive_path(path: &str) -> bool {
    SENSITIVE.is_match(path)
}

/// Whether a repository path matches a glob of the rubric: `**` matches any run of characters but line terminators, `/`
/// included, and `*` any run within one path segment; every other character matches itself.
pub fn matches_path(path: &str, pattern: &str) -> bool {
    matches(path, pattern, |character| !matches!(character, '\n' | '\r' | '\u{2028}' | '\u{2029}'))
}

/// Whether a path is at a location that a glob singles out for more care: as [`matches_path`] says, but with `**` over
/// every character, because no name may hide a file from such a rule.
pub fn is_at_location(path: &str, pattern: &str) -> bool {
    matches(path, pattern, |_| true)
}

/// Whether the path matches the glob, whose `**` matches any run of these characters.
fn matches(path: &str, pattern: &str, any: fn(char) -> bool) -> bool {
    let text: Vec<char> = path.chars().collect();
    // reached[at]: whether the tokens read so far match exactly the first `at` characters.
    let mut reached = vec![false; text.len() + 1];
    reached[0] = true;
    for token in glob(pattern, any) {
        match token {
            Token::Literal(literal) => {
                for at in (0..text.len()).rev() {
                    reached[at + 1] = reached[at] && text[at] == literal;
                }
                reached[0] = false;
            }
            Token::Run { crosses } => {
                for (at, character) in text.iter().enumerate() {
                    reached[at + 1] |= reached[at] && crosses(*character);
                }
            }
        }
    }
    reached[text.len()]
}

enum Token {
    Literal(char),
    /// Any run, also an empty one, of the characters it crosses.
    Run {
        crosses: fn(char) -> bool,
    },
}

fn glob(pattern: &str, any: fn(char) -> bool) -> Vec<Token> {
    let segment = |character| character != '/';
    let mut tokens = Vec::new();
    for (index, part) in pattern.split("**").enumerate() {
        if index > 0 {
            tokens.push(Token::Run { crosses: any });
        }
        for (index, literal) in part.split('*').enumerate() {
            if index > 0 {
                tokens.push(Token::Run { crosses: segment });
            }
            tokens.extend(literal.chars().map(Token::Literal));
        }
    }
    tokens
}
