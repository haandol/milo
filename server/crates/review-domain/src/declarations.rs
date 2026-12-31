//! The dependency declaration files of a repository: which files are one, the files they include, what a compared one
//! declares, and the package or service units they root.

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use cruntime::RuntimeSnapshot;
use indexmap::IndexSet;
use js::Regexp;
use jsjson::{JsStr, Value};

use crate::formats::{is_compared_manifest, is_named_declaration, is_project_manifest, is_requirement_list};
use crate::source::Source;
use crate::text::{SPACES, is_space, lines, trim};

/// How a declaration another declaration includes by path is read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Inclusion {
    /// A pip list, compared requirement by requirement.
    Requirements,
    /// A declaration that is never compared.
    Opaque,
}

/// The declaration files other declarations include by path, and how each is read (see [`included_declarations`]).
pub(crate) type Included = HashMap<String, Inclusion>;

/// Whether a pip list is read at the path: by its name, or because another pip list includes it.
pub(crate) fn is_requirements(path: &str, included: &Included) -> bool {
    is_requirement_list(path) || included.get(path) == Some(&Inclusion::Requirements)
}

/// Whether the control service compares the manifest at the path declaration by declaration.
pub(crate) fn is_compared(path: &str, included: &Included) -> bool {
    is_compared_manifest(path) || is_requirements(path, included)
}

/// Whether the path is a file of a registered declaration format; lockfiles only record their resolution. A changed
/// declaration file of a format the control service cannot compare is never read as declaring nothing new: a line added
/// to one is an unconfirmed dependency. Neither is one another declaration includes by path, whatever its name.
pub(crate) fn is_manifest(path: &str, included: &Included) -> bool {
    is_compared(path, included) || is_named_declaration(path) || included.contains_key(path)
}

/// The directory of a repository path; the root is "".
pub(crate) fn directory(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(directory, _)| directory)
}

/// The reference resolved against the repository directory `from`; None when it leaves the repository.
pub(crate) fn resolve(from: &str, reference: &str) -> Option<String> {
    if reference.starts_with('/') || reference.contains("://") {
        return None;
    }
    let mut parts: Vec<&str> = if from.is_empty() { Vec::new() } else { from.split('/').collect() };
    for part in reference.split('/') {
        match part {
            "" | "." => {}
            // An empty segment is no directory to leave.
            ".." => drop(parts.pop().filter(|left| !left.is_empty())?),
            _ => parts.push(part),
        }
    }
    (!parts.is_empty()).then(|| parts.join("/"))
}

/// The `-r`/`--requirement` and `-c`/`--constraint` references of a pip list, as written.
pub(crate) fn requirement_references(content: &str) -> Vec<&str> {
    static REFERENCE: LazyLock<Regexp> =
        LazyLock::new(|| Regexp::new(r"^\s*(?:-r|--requirement|-c|--constraint)(?:\s*=\s*|\s+)?([^\s#]+)", ""));
    lines(content).into_iter().filter_map(|line| REFERENCE.exec(line)?.get(1)).collect()
}

/// A declaration a Gradle script reads by path.
#[derive(Debug, PartialEq)]
pub(crate) struct GradleReference {
    pub path: String,
    /// Whether it is a script the script applies, not a version catalog.
    pub script: bool,
}

/// The scripts a Gradle script applies with `apply from` and the TOML version catalogs it reads with `from(files(…))`, as
/// repository paths. `$rootDir`, `$rootProject.projectDir` and `rootProject.file` name the build root, which is the
/// nearest directory at or above the script that holds a settings script, else the repository root; any other path is
/// relative to the script's directory. A path built from other variables is not followed, and a `from` of anything but a
/// catalog (a copy task's source) is no declaration.
pub(crate) fn gradle_references(path: &str, content: &str, sources: &[&Source<'_>]) -> Vec<GradleReference> {
    static REFERENCE: LazyLock<Regexp> = LazyLock::new(|| {
        Regexp::new(
            r#"\bapply\s*\(?\s*from\s*[:=]\s*((?:rootProject\.)?file\s*\(\s*)?['"]([^'"]+)['"]|\bfrom\s*\(?\s*files?\s*\(\s*['"]([^'"]+)['"]"#,
            "",
        )
    });
    static FROM_ROOT: LazyLock<Regexp> =
        LazyLock::new(|| Regexp::new(r"^\$\{?(rootDir|rootProject\.(projectDir|rootDir))\}?\/", ""));

    let root = build_root(path, sources);
    let mut found = Vec::new();
    for reference in REFERENCE.all(content) {
        let applied = reference.get(2);
        let written = applied.or(reference.get(3)).unwrap_or_default();
        let below_root = FROM_ROOT.exec(written).map(|variable| &written[variable.end()..]);
        let rooted = below_root.is_some() || reference.text(1).starts_with("rootProject");
        let from = if rooted { root } else { directory(path) };
        let Some(target) = resolve(from, below_root.unwrap_or(written)) else { continue };
        let script = applied.is_some();
        if !target.contains('$') && (script || target.ends_with(".toml")) {
            found.push(GradleReference { path: target, script });
        }
    }
    found
}

/// The nearest directory at or above the script that holds a Gradle settings script in any of the sources; the
/// repository root when none does.
fn build_root<'p>(script: &'p str, sources: &[&Source<'_>]) -> &'p str {
    let settles = |directory: &str| {
        let settings = ["settings.gradle", "settings.gradle.kts"].map(|name| format!("{directory}/{name}"));
        settings.iter().any(|path| sources.iter().any(|source| source.has(path)))
    };
    let mut root = directory(script);
    while !root.is_empty() && !settles(root) {
        root = directory(root);
    }
    root
}

/// What a declaration that may include others is read as.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Includer {
    PipList,
    GradleScript,
}

impl Includer {
    fn of(path: &str) -> Option<Includer> {
        /// Gradle scripts, which may apply further scripts and read further version catalogs by path.
        static GRADLE_SCRIPT: LazyLock<Regexp> = LazyLock::new(|| Regexp::new(r"(^|\/)[^/]+\.gradle(\.kts)?$", ""));
        if is_pip_list(path) {
            Some(Includer::PipList)
        } else {
            GRADLE_SCRIPT.test(path).then_some(Includer::GradleScript)
        }
    }
}

/// Whether the path is a pip list by its name: a requirement list, or a pip-tools input list, which may include further
/// lists by path like one.
fn is_pip_list(path: &str) -> bool {
    static INPUT_LIST: LazyLock<Regexp> = LazyLock::new(|| Regexp::new(r"(^|\/)[^/]+\.in$", ""));
    is_requirement_list(path) || INPUT_LIST.test(path)
}

/// The declaration files that other declarations of the sources include by path, transitively and whatever their names:
/// the pip lists a pip list names by `-r`/`--requirement` or `-c`/`--constraint`, which are compared as requirement lists,
/// and the scripts a Gradle script applies by `apply from` and the version catalogs it reads by `from(files(…))`, which
/// are never compared.
pub(crate) fn included_declarations(sources: &[&Source<'_>]) -> Included {
    let mut included = Included::new();
    let mut pending: Vec<(String, Includer)> = sources
        .iter()
        .flat_map(|source| source.paths())
        .filter_map(|path| Some((path.to_owned(), Includer::of(path)?)))
        .collect();
    let mut seen = HashSet::new();
    while let Some(next) = pending.pop() {
        if !seen.insert(next.clone()) {
            continue;
        }
        let (path, includer) = next;
        for content in sources.iter().filter_map(|source| source.text(&path)) {
            match includer {
                Includer::PipList => {
                    for reference in requirement_references(&content) {
                        let Some(target) = resolve(directory(&path), reference) else { continue };
                        if !is_pip_list(&target) && !is_named_declaration(&target) {
                            included.entry(target.clone()).or_insert(Inclusion::Requirements);
                        }
                        pending.push((target, Includer::PipList));
                    }
                }
                Includer::GradleScript => {
                    for reference in gradle_references(&path, &content, sources) {
                        if !is_named_declaration(&reference.path) {
                            included.insert(reference.path.clone(), Inclusion::Opaque);
                        }
                        if reference.script {
                            pending.push((reference.path, Includer::GradleScript));
                        }
                    }
                }
            }
        }
    }
    included
}

/// What a compared manifest declares.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Declared {
    /// The registry dependency names, in the order the manifest first declares them.
    pub names: IndexSet<String>,
    /// The sources it takes packages from other than by name: editable, URL, path and VCS requirements, included lists and
    /// index options of a pip list; overrides, resolutions, non-registry specifiers and custom repositories of a package
    /// manifest; and `replace` directives of a Go module. A source added there may bring in any package, so it cannot be
    /// compared by name.
    pub sources: HashSet<String>,
}

/// What the compared manifest at the path declares, `requirements` saying that it is a pip list. None when it cannot be
/// read as its format, which includes a dependency section that is not a name-to-specifier map.
pub(crate) fn declared_in(path: &str, content: &str, requirements: bool) -> Option<Declared> {
    static PACKAGE_MANIFEST: LazyLock<Regexp> =
        LazyLock::new(|| Regexp::new(r"(^|\/)(package|composer)\.json$", ""));
    static GO_MODULE: LazyLock<Regexp> = LazyLock::new(|| Regexp::new(r"(^|\/)go\.mod$", ""));

    if PACKAGE_MANIFEST.test(path) {
        package_manifest(content)
    } else if requirements {
        Some(requirement_list(content))
    } else if GO_MODULE.test(path) {
        Some(go_module(content))
    } else {
        None
    }
}

/// The dependency sections of a package manifest.
const PACKAGE_SECTIONS: [&str; 6] =
    ["dependencies", "devDependencies", "peerDependencies", "optionalDependencies", "require", "require-dev"];

fn package_manifest(content: &str) -> Option<Declared> {
    /// A version range, dist-tag or workspace reference, which resolves a dependency by its name.
    static REGISTRY_SPECIFIER: LazyLock<Regexp> =
        LazyLock::new(|| Regexp::new(r"^(workspace:|catalog:)?[\w.^~<>=|*+\s-]*$", ""));

    let Ok(Value::Object(manifest)) = jsjson::parse(content) else { return None };
    let mut declared = Declared::default();
    let source = |section: &str, name: &JsStr, value: &Value| {
        format!("{section}.{}={}", name.well_formed(), value.to_json())
    };
    for section in PACKAGE_SECTIONS {
        let Some(dependencies) = manifest.get(section) else { continue };
        for (name, specifier) in dependencies.as_object()?.iter() {
            declared.names.insert(name.well_formed().into_owned());
            if !specifier.as_js().is_some_and(|text| REGISTRY_SPECIFIER.test_js(text.trim())) {
                declared.sources.insert(source(section, name, specifier));
            }
        }
    }
    let pnpm_overrides = manifest.object("pnpm").and_then(|pnpm| pnpm.get("overrides"));
    let elsewhere = [
        ("overrides", manifest.get("overrides")),
        ("resolutions", manifest.get("resolutions")),
        ("pnpm.overrides", pnpm_overrides),
        ("repositories", manifest.get("repositories")),
    ];
    for (section, value) in elsewhere {
        match value {
            None => {}
            Some(Value::Object(members)) => {
                declared.sources.extend(members.iter().map(|(name, value)| source(section, name, value)));
            }
            Some(Value::Array(items)) => {
                let named = items.iter().enumerate().map(|(index, item)| (index.to_string(), item));
                declared.sources.extend(named.map(|(name, item)| source(section, JsStr::new(&name), item)));
            }
            Some(value) => {
                declared.sources.insert(source(section, JsStr::new(""), value));
            }
        }
    }
    Some(declared)
}

fn requirement_list(content: &str) -> Declared {
    static CONTINUED_LINE: LazyLock<Regexp> = LazyLock::new(|| Regexp::new(r"\\\r?\n", ""));
    /// `#` starts a comment only at a line start or after white space.
    static COMMENT: LazyLock<Regexp> = LazyLock::new(|| Regexp::new(r"(^|\s)#.*$", ""));
    /// A line that takes a package from elsewhere than the index by name: options, URLs and paths.
    static SOURCE: LazyLock<Regexp> = LazyLock::new(|| Regexp::new(r"^[-.~]|\/|^(git|hg|svn|bzr)\+|^file:", "i"));
    static NAME_SEPARATORS: LazyLock<Regexp> = LazyLock::new(|| Regexp::new(r"[-_.]+", ""));

    let mut declared = Declared::default();
    for line in lines(&CONTINUED_LINE.replace_all(content, " ")) {
        let code = COMMENT.replace_first(line, "");
        let requirement = trim(&code);
        if requirement.is_empty() {
            continue;
        }
        if SOURCE.test(requirement) {
            declared.sources.insert(SPACES.replace_all(requirement, " "));
            continue;
        }
        let ends_name = |character: char| "<>=!~;[@".contains(character) || is_space(character);
        let name = requirement.split(ends_name).next().unwrap_or_default();
        let name = NAME_SEPARATORS.replace_all(&domain::normalize_name(name), "-");
        if !name.is_empty() {
            declared.names.insert(name);
        }
    }
    declared
}

fn go_module(content: &str) -> Declared {
    static COMMENT: LazyLock<Regexp> = LazyLock::new(|| Regexp::new(r"\/\/.*", ""));
    static BLOCK: LazyLock<Regexp> = LazyLock::new(|| Regexp::new(r"^(require|replace)\s*\($", ""));

    let module = |requirement: &str| SPACES.split(requirement)[0].to_owned();
    let directive = |replacement: &str| SPACES.replace_all(replacement, " ");
    let mut declared = Declared::default();
    let mut block = String::new();
    for line in content.split('\n') {
        let code = COMMENT.replace_first(line, "");
        let line = trim(&code);
        if let Some(opened) = BLOCK.exec(line) {
            block = opened.text(1).to_owned();
        } else if !block.is_empty() && line == ")" {
            block.clear();
        } else if block == "require" && !line.is_empty() {
            declared.names.insert(module(line));
        } else if block == "replace" && !line.is_empty() {
            declared.sources.insert(directive(line));
        } else if let Some(requirement) = line.strip_prefix("require ") {
            declared.names.insert(module(trim(requirement)));
        } else if let Some(replacement) = line.strip_prefix("replace ") {
            declared.sources.insert(directive(replacement));
        }
    }
    declared
}

/// The package or service unit a path belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Unit<'p> {
    /// The unit's directory.
    Package(&'p str),
    /// Outside every unit.
    Outside,
    /// A snapshot read incompletely may lack the manifest nearest to the path.
    Undetermined,
}

/// The package and service units of a snapshot: the nearest directory below the repository root that holds a project
/// manifest of any ecosystem, else a unit under a conventional monorepo root. Files of a single-package repository belong
/// to no unit, so the repository root never proves that two locations are in the same package.
pub(crate) struct PackageUnits<'a> {
    complete: bool,
    projects: HashSet<&'a str>,
}

impl<'a> PackageUnits<'a> {
    pub fn new(snapshot: &'a RuntimeSnapshot) -> PackageUnits<'a> {
        let manifests =
            snapshot.files.iter().map(|file| file.path.as_str()).filter(|path| is_project_manifest(path));
        PackageUnits { complete: snapshot.complete, projects: manifests.map(directory).collect() }
    }

    pub fn of<'p>(&self, path: &'p str) -> Unit<'p> {
        /// A unit under a conventional monorepo root.
        static CONVENTIONAL: LazyLock<Regexp> = LazyLock::new(|| {
            Regexp::new(r"^(packages|services|apps|libs|modules|cmd|functions|lambdas)\/[^/]+\/", "")
        });
        if !self.complete {
            return Unit::Undetermined;
        }
        let mut parent = directory(path);
        while !parent.is_empty() {
            if self.projects.contains(parent) {
                return Unit::Package(parent);
            }
            parent = directory(parent);
        }
        CONVENTIONAL.exec(path).map_or(Unit::Outside, |unit| Unit::Package(&path[..unit.end() - 1]))
    }
}
