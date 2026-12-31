//! The registered dependency declaration formats: the one list of formats in which the control service finds a pull
//! request's new external dependencies in its actual diff, whatever the review says. An entry added to a compared format
//! is a new dependency by name; a line added to any other registered format is an unconfirmed dependency, since its
//! entries are not compared one by one. A new dependency in a format this list does not register counts only when the
//! review reports it. Register a format here, and only here; `docs/operations.md` describes the rule for operators.
//!
//! File patterns match the trailing segments of a repository path: `*` stands for one or more characters within one
//! segment, a `**` segment for any number of directories, and a trailing `**` for any path below.

use std::sync::LazyLock;

use js::Regexp;
use regex::Regex;

/// The project manifests of the common ecosystems: npm, Deno and JSR, Bower, Elm, Composer, Go, Cargo, Python, Ruby,
/// Maven, Gradle, sbt, Leiningen and the Clojure CLI, .NET and MSBuild C++, Swift Package Manager, CocoaPods and
/// Carthage, Dart and Flutter, Mix, rebar3, Cabal, Julia, Shards, DUB, Nimble, Zig, Gleam, CPAN, CMake, Meson, Conan,
/// vcpkg, Bazel and Buck, Helm charts, and R packages. A directory holding any of them is a package or service unit, and
/// each declares that project's external dependencies, so the two readings never disagree about an ecosystem.
const PROJECT_MANIFESTS: &[&str] = &[
    "package.json",
    "deno.json",
    "deno.jsonc",
    "jsr.json",
    "bower.json",
    "elm.json",
    "composer.json",
    "go.mod",
    "Cargo.toml",
    "pyproject.toml",
    "setup.py",
    "setup.cfg",
    "Pipfile",
    "requirements.txt",
    "Gemfile",
    "gems.rb",
    "*.gemspec",
    "pom.xml",
    "build.gradle",
    "build.gradle.kts",
    "build.sbt",
    "project.clj",
    "deps.edn",
    "*.csproj",
    "*.fsproj",
    "*.vbproj",
    "*.vcxproj",
    "Package.swift",
    "*.podspec",
    "Podfile",
    "Cartfile",
    "pubspec.yaml",
    "mix.exs",
    "rebar.config",
    "*.cabal",
    "Project.toml",
    "shard.yml",
    "dub.json",
    "dub.sdl",
    "*.nimble",
    "build.zig",
    "build.zig.zon",
    "gleam.toml",
    "cpanfile",
    "CMakeLists.txt",
    "meson.build",
    "conanfile.txt",
    "conanfile.py",
    "vcpkg.json",
    "BUILD",
    "BUILD.bazel",
    "BUCK",
    "Chart.yaml",
    "DESCRIPTION",
];

/// The project manifests whose dependency entries are compared one by one; see also [`REQUIREMENT_LISTS`].
const COMPARED_MANIFESTS: &[&str] = &["package.json", "composer.json", "go.mod"];

/// Dependency declarations that belong to no single project, or that a build reads besides its manifest.
const OTHER_DECLARATIONS: &[&str] = &[
    // Every pip-tools input list, whatever its name, and Conda environments.
    "*.in",
    "environment.yml",
    "environment.yaml",
    // Every Gradle script (script plugins such as `gradle/dependencies.gradle` included), version catalog and the
    // `buildSrc` build logic, where coordinates are commonly declared in code.
    "*.gradle",
    "*.gradle.kts",
    "*.versions.toml",
    "buildSrc/**",
    // sbt build definitions and the meta-build sources of `project/`, such as `project/plugins.sbt` and
    // `project/Dependencies.scala`.
    "*.sbt",
    "project/**/*.scala",
    // MSBuild property and target files a project imports (`Directory.Build.props`, `Directory.Build.targets` and the
    // central package versions of `Directory.Packages.props` included), legacy NuGet package lists and .NET local tools.
    "*.props",
    "*.targets",
    "packages.config",
    ".config/dotnet-tools.json",
    // CMake modules and scripts, which fetch packages with `CPMAddPackage`, `FetchContent` or `ExternalProject`.
    "*.cmake",
    // Workspace and multi-project files: Haskell Stack, Go workspaces and dep, Bazel modules and workspaces, pnpm
    // workspaces.
    "stack.yaml",
    "go.work",
    "Gopkg.toml",
    "MODULE.bazel",
    "WORKSPACE",
    "WORKSPACE.bazel",
    "pnpm-workspace.yaml",
    // Import maps, Meson wraps and Unity package manifests.
    "import-map.json",
    "import_map.json",
    "importmap.json",
    "importmap.rb",
    "subprojects/*.wrap",
    "Packages/manifest.json",
];

/// The records of how declarations resolved; one that changes without its manifest is unconfirmed.
const LOCKFILES: &[&str] = &[
    "package-lock.json",
    "npm-shrinkwrap.json",
    "pnpm-lock.yaml",
    "yarn.lock",
    "bun.lock",
    "bun.lockb",
    "composer.lock",
    "go.sum",
    "Cargo.lock",
    "poetry.lock",
    "Pipfile.lock",
    "uv.lock",
    "Gemfile.lock",
    "pubspec.lock",
    "mix.lock",
    "Podfile.lock",
    "Package.resolved",
    "Cartfile.resolved",
    "deno.lock",
    "packages.lock.json",
    "gradle.lockfile",
    "renv.lock",
    "Packages/packages-lock.json",
];

/// Git's submodule declarations: an added line may bring in another repository's code.
const SUBMODULE_DECLARATIONS: &[&str] = &[".gitmodules"];

/// pip requirement and constraint lists, compared requirement by requirement: any `.txt` file whose name holds
/// `requirements` or `constraints` (`dev-requirements.txt`, `constraints-ci.txt`) and every `.txt` file under a
/// `requirements/` directory, in any letter case. A list another pip list includes by path is one too.
static REQUIREMENT_LISTS: LazyLock<Regexp> = LazyLock::new(|| {
    Regexp::new(r"(^|\/)[^/]*(requirements|constraints)[^/]*\.txt$|(^|\/)requirements\/(.+\/)?[^/]+\.txt$", "i")
});

/// Whether a path is a project manifest of any registered ecosystem: a declaration and the root of a package unit.
pub(crate) fn is_project_manifest(path: &str) -> bool {
    static PATHS: LazyLock<Regex> = LazyLock::new(|| paths_matching(PROJECT_MANIFESTS));
    PATHS.is_match(path)
}

pub(crate) fn is_lockfile(path: &str) -> bool {
    static PATHS: LazyLock<Regex> = LazyLock::new(|| paths_matching(LOCKFILES));
    PATHS.is_match(path)
}

pub(crate) fn is_submodule_declaration(path: &str) -> bool {
    static PATHS: LazyLock<Regex> = LazyLock::new(|| paths_matching(SUBMODULE_DECLARATIONS));
    PATHS.is_match(path)
}

/// Whether a path is a manifest compared declaration by declaration by its name alone.
pub(crate) fn is_compared_manifest(path: &str) -> bool {
    static PATHS: LazyLock<Regex> = LazyLock::new(|| paths_matching(COMPARED_MANIFESTS));
    PATHS.is_match(path)
}

/// Whether a path is a declaration that belongs to no single project.
pub(crate) fn is_other_declaration(path: &str) -> bool {
    static PATHS: LazyLock<Regex> = LazyLock::new(|| paths_matching(OTHER_DECLARATIONS));
    PATHS.is_match(path)
}

/// Whether a path is a pip list by its name.
pub(crate) fn is_requirement_list(path: &str) -> bool {
    REQUIREMENT_LISTS.test(path)
}

/// Whether a path declares dependencies by its registered name: a project manifest or another declaration.
pub(crate) fn is_named_declaration(path: &str) -> bool {
    is_project_manifest(path) || is_other_declaration(path)
}

/// What matches a repository path that ends in any of the patterns, each from a segment boundary on.
fn paths_matching(patterns: &[&str]) -> Regex {
    let sources: Vec<String> = patterns.iter().map(|pattern| pattern_source(pattern)).collect();
    js::ascii_pattern(&format!("(^|/)(?:{})$", sources.join("|")))
}

fn pattern_source(pattern: &str) -> String {
    let segments: Vec<&str> = pattern.split('/').collect();
    let mut source = String::new();
    for (index, segment) in segments.iter().enumerate() {
        let last = index + 1 == segments.len();
        match *segment {
            "**" if last => source.extend([js::DOT, "+"]),
            "**" => source.push_str("(?:[^/]+/)*"),
            segment => {
                let literals: Vec<String> = segment.split('*').map(regex::escape).collect();
                source.push_str(&literals.join("[^/]+"));
                if !last {
                    source.push('/');
                }
            }
        }
    }
    source
}
