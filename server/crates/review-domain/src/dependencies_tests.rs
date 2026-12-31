//! Declaration formats, what they declare, what they include and the external code other files bring in.

use std::collections::BTreeSet;
use std::sync::LazyLock;

use cruntime::RuntimeSnapshot;
use cstore::DiffFile;
use serde::Deserialize;

use crate::code_dependencies::brings_external_code;
use crate::declarations::*;
use crate::fixtures::{read, snapshot_of_paths};
use crate::formats::*;
use crate::inline_declarations::INLINE_DECLARATIONS;
use crate::source::Source;

#[derive(Deserialize)]
struct Recorded {
    paths: Vec<PathCase>,
    declared: Vec<DeclaredCase>,
    included: Vec<IncludedCase>,
    units: Units,
    references: References,
    inline: Vec<InlineCase>,
    brings: Vec<BringsCase>,
    texts: Vec<TextCase>,
    manifests: Vec<[String; 3]>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PathCase {
    path: String,
    project_manifest: bool,
    lockfile: bool,
    submodule: bool,
    compared: bool,
    other: bool,
    named: bool,
    requirements: bool,
    manifest: bool,
}

#[derive(Deserialize)]
struct DeclaredCase {
    name: String,
    path: String,
    content: String,
    requirements: bool,
    declared: Option<NamesAndSources>,
}

#[derive(Debug, PartialEq, Deserialize)]
struct NamesAndSources {
    names: BTreeSet<String>,
    sources: BTreeSet<String>,
}

#[derive(Deserialize)]
struct IncludedCase {
    name: String,
    snapshots: Vec<RuntimeSnapshot>,
    included: Vec<[String; 2]>,
}

#[derive(Deserialize)]
struct Units {
    complete: Vec<UnitCase>,
    incomplete: bool,
}

#[derive(Deserialize)]
struct UnitCase {
    path: String,
    unit: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct References {
    resolve: Vec<ResolveCase>,
    requirement_references: Vec<RequirementCase>,
    gradle: Vec<GradleCase>,
}

#[derive(Deserialize)]
struct ResolveCase {
    from: String,
    reference: String,
    resolved: Option<String>,
}

#[derive(Deserialize)]
struct RequirementCase {
    content: String,
    references: Vec<String>,
}

#[derive(Deserialize)]
struct GradleCase {
    path: String,
    content: String,
    references: Vec<GradleTarget>,
}

#[derive(Deserialize)]
struct GradleTarget {
    path: String,
    script: bool,
}

#[derive(Deserialize)]
struct InlineCase {
    name: String,
    path: String,
    content: String,
    /// The references each registered form finds; None for a form that does not apply to the path.
    forms: Vec<Option<Vec<String>>>,
}

#[derive(Deserialize)]
struct BringsCase {
    name: String,
    file: DiffFile,
    base: RuntimeSnapshot,
    head: RuntimeSnapshot,
    brings: bool,
}

#[derive(Deserialize)]
struct TextCase {
    path: String,
    snapshot: RuntimeSnapshot,
    text: Option<String>,
}

static RECORDED: LazyLock<Recorded> = LazyLock::new(|| read(include_str!("../testdata/dependencies.json")));

fn included(snapshots: &[RuntimeSnapshot]) -> Included {
    let sources: Vec<Source<'_>> = snapshots.iter().map(Source::new).collect();
    included_declarations(&sources.iter().collect::<Vec<_>>())
}

#[test]
fn every_registered_format_reads_each_recorded_path_as_recorded() {
    let none = Included::default();
    for case in &RECORDED.paths {
        let path = case.path.as_str();
        assert_eq!(is_project_manifest(path), case.project_manifest, "{path} as a project manifest");
        assert_eq!(is_lockfile(path), case.lockfile, "{path} as a lockfile");
        assert_eq!(is_submodule_declaration(path), case.submodule, "{path} as a submodule declaration");
        assert_eq!(is_compared_manifest(path), case.compared, "{path} as a compared manifest");
        assert_eq!(is_other_declaration(path), case.other, "{path} as another declaration");
        assert_eq!(is_named_declaration(path), case.named, "{path} as a declaration by name");
        assert_eq!(is_requirements(path, &none), case.requirements, "{path} as a requirements list");
        assert_eq!(is_manifest(path, &none), case.manifest, "{path} as a manifest");
    }
}

#[test]
fn a_registered_manifest_without_a_comparison_is_an_uncompared_declaration() {
    let none = Included::default();
    for [path, _, _] in &RECORDED.manifests {
        assert!(is_manifest(path, &none) && !is_compared(path, &none), "{path}");
    }
}

#[test]
fn every_compared_manifest_declares_the_recorded_names_and_sources() {
    for case in &RECORDED.declared {
        let declared = declared_in(&case.path, &case.content, case.requirements).map(|declared| NamesAndSources {
            names: declared.names.into_iter().collect(),
            sources: declared.sources.into_iter().collect(),
        });
        assert_eq!(declared, case.declared, "{}", case.name);
    }
}

#[test]
fn a_requirements_list_declares_the_name_pip_compares() {
    let cases = [
        ("dev-requirements.txt", "pytest\n", "requests\n", "requests"),
        ("test-requirements.txt", "pytest\n", "Flask_Login>=0.6\n", "flask-login"),
        ("requirements/base.txt", "flask\n", "requests==2.32 ; python_version >= \"3.9\"\n", "requests"),
        ("requirements/ci/lint.txt", "flake8\n", "ruff\n", "ruff"),
        ("constraints-ci.txt", "flask<4\n", "urllib3<3\n", "urllib3"),
    ];
    for (path, old, added, name) in cases {
        assert!(is_requirements(path, &Included::default()), "{path}");
        let before = declared_in(path, old, true).unwrap();
        let after = declared_in(path, &format!("{old}{added}"), true).unwrap();
        assert!(!before.names.contains(name) && after.names.contains(name), "{path}: {after:?}");
        assert!(after.sources.is_empty(), "{path}: {after:?}");
    }
}

#[test]
fn declarations_other_declarations_include_are_found_through_every_level() {
    for case in &RECORDED.included {
        let recorded: Included = case
            .included
            .iter()
            .map(|[path, inclusion]| {
                let inclusion = match inclusion.as_str() {
                    "requirements" => Inclusion::Requirements,
                    "opaque" => Inclusion::Opaque,
                    other => panic!("{other} is no inclusion"),
                };
                (path.clone(), inclusion)
            })
            .collect();
        assert_eq!(included(&case.snapshots), recorded, "{}", case.name);
    }
}

#[test]
fn an_included_pip_list_is_compared_and_a_gradle_declaration_is_not() {
    let [pip, nested, gradle, copied, ..] = RECORDED.included.as_slice() else { panic!("too few cases") };
    for (case, path) in [(pip, "common.txt"), (pip, "pins/prod.pins"), (nested, "deps/shared/core.list")] {
        assert!(is_compared(path, &included(&case.snapshots)), "{path}");
    }
    let gradle = included(&gradle.snapshots);
    for path in [
        "gradle/dependencies.gradle",
        "gradle/extra.deps",
        "catalogs/app.toml",
        "gradle/tools.versions.toml",
        "buildSrc/src/main/kotlin/Deps.kt",
    ] {
        assert!(is_manifest(path, &gradle) && !is_compared(path, &gradle), "{path}");
    }
    let copied = included(&copied.snapshots);
    assert!(!is_manifest("app/config/app.properties", &copied), "a file a copy task reads is no declaration");
}

#[test]
fn a_path_belongs_to_the_nearest_package_or_service_unit() {
    let mut snapshot = snapshot_of_paths([
        "package.json",
        "packages/a/package.json",
        "packages/a/src/deep/Cargo.toml",
        "services/b/main.go",
        "tools/x/go.mod",
    ]);
    for UnitCase { path, unit } in &RECORDED.units.complete {
        let recorded = unit.as_deref().map_or(Unit::Outside, Unit::Package);
        assert_eq!(PackageUnits::new(&snapshot).of(path), recorded, "{path}");
    }
    snapshot.complete = false;
    assert!(RECORDED.units.incomplete);
    assert_eq!(PackageUnits::new(&snapshot).of("packages/a/index.ts"), Unit::Undetermined);
}

#[test]
fn references_between_declarations_resolve_as_recorded() {
    let References { resolve: resolved, requirement_references: lists, gradle } = &RECORDED.references;
    for case in resolved {
        assert_eq!(resolve(&case.from, &case.reference), case.resolved, "{} from {}", case.reference, case.from);
    }
    for case in lists {
        assert_eq!(requirement_references(&case.content), case.references);
    }
    let build = RECORDED.included[2].snapshots[0].files.iter().map(|file| file.path.as_str());
    let snapshot = snapshot_of_paths(build.chain(["a/settings.gradle"]));
    for case in gradle {
        let found = gradle_references(&case.path, &case.content, &[&Source::new(&snapshot)]);
        let found: Vec<_> = found.iter().map(|found| (found.path.as_str(), found.script)).collect();
        let recorded: Vec<_> = case.references.iter().map(|target| (target.path.as_str(), target.script)).collect();
        assert_eq!(found, recorded, "{}", case.path);
    }
}

#[test]
fn every_inline_form_finds_the_recorded_references_in_the_files_it_applies_to() {
    for case in &RECORDED.inline {
        let found: Vec<Option<Vec<&str>>> = INLINE_DECLARATIONS
            .iter()
            .map(|form| form.applies(&case.path).then(|| form.references(&case.content)))
            .collect();
        let recorded: Vec<Option<Vec<&str>>> = case
            .forms
            .iter()
            .map(|form| form.as_ref().map(|references| references.iter().map(String::as_str).collect()))
            .collect();
        assert_eq!(found, recorded, "{} in {}", case.name, case.path);
    }
}

#[test]
fn a_changed_file_brings_in_external_code_as_recorded() {
    for case in &RECORDED.brings {
        let brings = brings_external_code(&case.file, &Source::new(&case.base), &Source::new(&case.head));
        assert_eq!(brings, case.brings, "{}", case.name);
    }
}

#[test]
fn a_file_has_its_decoded_text_or_none() {
    for case in &RECORDED.texts {
        let source = Source::new(&case.snapshot);
        assert_eq!(source.text(&case.path).as_deref(), case.text.as_deref(), "{:?}", case.snapshot);
    }
}
