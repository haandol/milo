//! What the control service itself establishes about a pull request, from its actual diff and the fixed base and head.

use std::collections::HashSet;
use std::sync::LazyLock;

use cruntime::{RuntimeSnapshot, RuntimeSnapshotFileKind};
use cstore::{
    DevelopmentCheck, DiffFile, Evidence, FileChange, FileKind, FixedCategory, Importance, Ontology, RemotePull,
    ReviewDefect, SimilarLocation, SourceVerdict, TierFacts, TierFactsAddedTests, TierFactsBehaviors,
    TierFactsBoundaries, TierFactsBoundariesSource, TierFactsDependencies, TierFactsExtraHigh, TierFactsFixed,
    TierFactsSpecial, TierRubric, TierRubricFixedPaths, WorkScope,
};
use domain::{is_at_location, is_check_configuration_path, is_test_path, names_credentials};
use indexmap::{IndexMap, IndexSet};
use js::Regexp;
use workscope::scope::valid_evidence;

use crate::boundaries::BoundaryIndex;
use crate::check_changes::Readers;
use crate::code_dependencies::brings_external_code;
use crate::declarations::{
    Declared, Included, PackageUnits, Unit, declared_in, directory, included_declarations, is_compared,
    is_manifest, is_requirements,
};
use crate::formats::{is_lockfile, is_submodule_declaration};
use crate::similar::similar_citations;
use crate::source::{Source, previous_path};
use crate::weakening::weakening;

/// What the control service fixed for one judgment. Every value comes from canonical state or the provider.
#[derive(Clone, Copy)]
pub struct FactInput<'a> {
    pub remote: &'a RemotePull,
    /// The fixed base commit the pull request targets.
    pub base: &'a RuntimeSnapshot,
    /// The pull request's head commit.
    pub head: &'a RuntimeSnapshot,
    pub rubric: Option<&'a TierRubric>,
    /// The harness files the adopted baseline prepared; they are execution instructions.
    pub harness_paths: &'a [String],
    /// The adopted business model of the base; None when the ontology is off or nothing is adopted for it.
    pub ontology: Option<&'a Ontology>,
    /// The request's fixed analysis scope, mapping paths to the boundaries the approved revision changes.
    pub work_scope: Option<&'a WorkScope>,
    pub behaviors: &'a TierFactsBehaviors,
    pub checks: &'a [DevelopmentCheck],
    /// The required external CI check names.
    pub required_ci: &'a [String],
    /// The locations the review cited as the existing code the change follows.
    pub similar: &'a [SimilarLocation],
    /// The evidence the review cites that the change does not weaken; it counts only where base or head holds it.
    pub weakening_evidence: &'a [Evidence],
    /// The review's suspected defects, whose pre-existing claims the facts confirm or not.
    pub defects: &'a [ReviewDefect],
    pub ontology_ready: bool,
    /// What the request's own run changed, as the pull request was opened with.
    pub delivered: &'a [FileChange],
    /// What the CI repair rounds of the pull request changed, each in the commit it added.
    pub repaired: &'a [FileChange],
    /// Why the base or head snapshot could not be read; the facts then treat the diff as incomplete.
    pub unread: Option<&'a str>,
}

/// The control service's own findings for one pull request, established from the actual diff against the fixed base and
/// head: fixed-category and rubric locations, new external dependencies (declared, or brought in by code without a
/// declaration), new package or service paths, business boundaries and their importance, the verification of locations the
/// review cited, the request's changed behaviors, deterministic and presumed weakening signals, and whether the review's
/// evidence that nothing weakens is at the fixed base or head. A review claim never adds to or removes from these
/// findings; it is combined with them only in the tier synthesis. `readers` parse the pipelines and factory definitions
/// the change touches.
pub fn review_facts(input: &FactInput<'_>, readers: Readers<'_>) -> TierFacts {
    let FactInput { remote, rubric, .. } = *input;
    let files = &remote.files;
    let (base, head) = (Source::new(input.base), Source::new(input.head));
    let unread = input.unread.filter(|reason| !reason.is_empty());
    let changed: IndexSet<&str> =
        files.iter().flat_map(|file| std::iter::once(file.path.as_str()).chain(previous_path(file))).collect();
    let index = BoundaryIndex::new(input.ontology, input.work_scope);
    let boundaries = touched_boundaries(input, &changed, &index);

    TierFacts {
        complete: unread.is_none() && read_completely(remote, input.base, input.head),
        lines: files.iter().fold(0.0, |lines, file| lines + file.additions + file.deletions),
        files: files.len() as f64,
        paths: owned(changed.iter().copied()),
        added_tests: Some(added_tests(files, &base)),
        special: files.iter().filter_map(special).collect(),
        fixed: fixed_categories(&changed, rubric, input.harness_paths),
        extra_high: escalations(&changed, rubric),
        dependencies: new_dependencies(files, &base, &head),
        new_paths: owned(new_units(files, &base, &head)),
        similar: similar_citations(files, input.similar, &base, &head, &index),
        behaviors: input.behaviors.clone(),
        weakening: weakening(input, &base, &head, readers),
        ontology_ready: input.ontology_ready && boundaries.unconfirmed != Some(true),
        unread: unread.map(str::to_owned),
        pre_existing_defects: pre_existing_defects(input.defects, &base, &head),
        ..TierFacts::new(boundaries)
    }
}

fn owned<'a>(values: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    values.into_iter().map(str::to_owned).collect()
}

/// Whether the diff and both snapshots are those of the pull request and hold every file, each of a known kind.
fn read_completely(remote: &RemotePull, base: &RuntimeSnapshot, head: &RuntimeSnapshot) -> bool {
    remote.complete
        && base.complete
        && head.complete
        && base.sha == remote.base_sha
        && head.sha == remote.head_sha
        && !remote.files.is_empty()
        && remote.files.iter().all(|file| file.kind != FileKind::Unknown)
}

/// The changed paths of each fixed category: Milo's own locations, the rubric's and the prepared harness files.
fn fixed_categories(
    changed: &IndexSet<&str>,
    rubric: Option<&TierRubric>,
    harness_paths: &[String],
) -> Vec<TierFactsFixed> {
    let mut fixed: IndexMap<FixedCategory, IndexSet<&str>> = IndexMap::new();
    for path in changed {
        let mut categories = reviewtier::built_in_fixed_categories(path);
        if let Some(rubric) = rubric {
            let stated = |category: &FixedCategory| is_at_any(path, fixed_paths(&rubric.fixed_paths, *category));
            categories.extend(reviewtier::FIXED_CATEGORIES.into_iter().filter(stated));
        }
        // Also one whose name the built-in locations do not take for credentials (see `is_sensitive_path`).
        if names_credentials(path) {
            categories.push(FixedCategory::Permissions);
        }
        if harness_paths.iter().any(|prepared| prepared == path) {
            categories.push(FixedCategory::Instructions);
        }
        for category in categories {
            fixed.entry(category).or_default().insert(path);
        }
    }
    fixed.into_iter().map(|(category, paths)| TierFactsFixed { category, paths: owned(paths) }).collect()
}

fn is_at_any(path: &str, locations: &[String]) -> bool {
    locations.iter().any(|location| is_at_location(path, location))
}

fn fixed_paths(paths: &TierRubricFixedPaths, category: FixedCategory) -> &[String] {
    match category {
        FixedCategory::Permissions => &paths.permissions,
        FixedCategory::Instructions => &paths.instructions,
        FixedCategory::Ci => &paths.ci,
        FixedCategory::Policy => &paths.policy,
        FixedCategory::Contracts => &paths.contracts,
        FixedCategory::Infrastructure => &paths.infrastructure,
        FixedCategory::Storage => &paths.storage,
    }
}

/// The rubric's additional high locations the change touches.
fn escalations(changed: &IndexSet<&str>, rubric: Option<&TierRubric>) -> Vec<TierFactsExtraHigh> {
    let touched = |paths: &[String]| owned(changed.iter().copied().filter(|path| is_at_any(path, paths)));
    rubric
        .iter()
        .flat_map(|rubric| &rubric.extra_high)
        .map(|item| TierFactsExtraHigh { name: item.name.clone(), paths: touched(&item.paths) })
        .filter(|item| !item.paths.is_empty())
        .collect()
}

/// The external dependencies the change adds, and the files that may add some.
fn new_dependencies(files: &[DiffFile], base: &Source<'_>, head: &Source<'_>) -> TierFactsDependencies {
    let included = included_declarations(&[base, head]);
    let mut added = IndexSet::new();
    let mut unknown: IndexSet<&str> = IndexSet::new();
    let mut manifest_directories = HashSet::new();
    for file in files {
        let path = file.path.as_str();
        let unconfirmed = if is_submodule_declaration(path) {
            // A line added to the submodule declarations may bring in any repository's code.
            file.additions > 0.0 || is_unreadable(head, path)
        } else if adds_submodule(file, base, head) {
            true
        } else if is_manifest(path, &included) {
            manifest_directories.insert(directory(path));
            let NewDeclarations { names, complete } = new_declarations(file, base, head, &included);
            added.extend(names);
            !complete
        } else {
            // Code that brings in external code by itself declares a dependency no manifest records.
            brings_external_code(file, base, head)
        };
        if unconfirmed {
            unknown.insert(path);
        }
    }
    let lockfiles = files.iter().map(|file| file.path.as_str()).filter(|path| is_lockfile(path));
    unknown.extend(lockfiles.filter(|path| !manifest_directories.contains(directory(path))));
    TierFactsDependencies { added: added.into_iter().collect(), unknown: owned(unknown) }
}

/// Whether the snapshot holds a file that cannot be read as text.
fn is_unreadable(source: &Source<'_>, path: &str) -> bool {
    source.has(path) && source.text(path).is_none()
}

/// The dependencies a changed declaration file adds.
#[derive(Default)]
struct NewDeclarations {
    names: Vec<String>,
    /// The file adds nothing else. Otherwise it may add dependencies the control service cannot name.
    complete: bool,
}

fn new_declarations(file: &DiffFile, base: &Source<'_>, head: &Source<'_>, included: &Included) -> NewDeclarations {
    let path = file.path.as_str();
    // A declaration file the base or head holds but that cannot be read never declares nothing new.
    if is_unreadable(base, path) || is_unreadable(head, path) {
        return NewDeclarations::default();
    }
    // These formats are not compared declaration by declaration: an added line may be a dependency.
    if !is_compared(path, included) {
        return NewDeclarations { names: Vec::new(), complete: file.additions <= 0.0 };
    }
    let requirements = is_requirements(path, included);
    let declared = |source: &Source<'_>| match source.text(path) {
        Some(content) => declared_in(path, &content, requirements),
        None => Some(Declared::default()),
    };
    let Some((previous, next)) = declared(base).zip(declared(head)) else { return NewDeclarations::default() };
    NewDeclarations {
        names: next.names.into_iter().filter(|name| !previous.names.contains(name)).collect(),
        // A source other than a registry name may bring in any package.
        complete: next.sources.is_subset(&previous.sources),
    }
}

/// Whether the change adds a submodule, by the head's entry or the diff's pinned commit. A submodule moved to another
/// commit is not new.
fn adds_submodule(file: &DiffFile, base: &Source<'_>, head: &Source<'_>) -> bool {
    static ADDED_PIN: LazyLock<Regexp> =
        LazyLock::new(|| Regexp::new(r"^\+Subproject commit [0-9a-f]{40,64}(-dirty)?$", ""));
    static REMOVED_PIN: LazyLock<Regexp> =
        LazyLock::new(|| Regexp::new(r"^\-Subproject commit [0-9a-f]{40,64}(-dirty)?$", ""));
    let is_submodule = |source: &Source<'_>| {
        source.file(&file.path).is_some_and(|held| held.kind == RuntimeSnapshotFileKind::Submodule)
    };
    let pins = |pin: &Regexp| file.patch.iter().any(|patch| patch.split('\n').any(|line| pin.test(line)));
    (is_submodule(head) || pins(&ADDED_PIN)) && !is_submodule(base) && !pins(&REMOVED_PIN)
}

/// The package or service units the change creates that the base does not have.
fn new_units<'a>(files: &'a [DiffFile], base: &Source<'_>, head: &Source<'_>) -> IndexSet<&'a str> {
    let units = PackageUnits::new(head.snapshot);
    let created =
        |unit: &str| !base.paths().any(|path| path.strip_prefix(unit).is_some_and(|below| below.starts_with('/')));
    let added = files.iter().map(|file| file.path.as_str()).filter(|path| !base.has(path) && head.has(path));
    added
        .filter_map(|path| match units.of(path) {
            Unit::Package(unit) => Some(unit),
            Unit::Outside | Unit::Undetermined => None,
        })
        .filter(|unit| created(unit))
        .collect()
}

/// An adopted or scoped business term as the boundary facts read it.
struct Term<'a> {
    context: &'a str,
    evidence: &'a [Evidence],
    importance: Importance,
    source_verdict: SourceVerdict,
}

/// The boundaries and rules the changed files map to, and how important the terms the change touches are.
fn touched_boundaries(
    input: &FactInput<'_>,
    changed: &IndexSet<&str>,
    index: &BoundaryIndex<'_>,
) -> TierFactsBoundaries {
    let (mut contexts, mut rules, mut unmapped) = (IndexSet::new(), IndexSet::new(), Vec::new());
    for file in &input.remote.files {
        let found = index.of(&file.path);
        if found.contexts.is_empty() {
            unmapped.push(file.path.clone());
        }
        contexts.extend(found.contexts);
        rules.extend(found.rules);
    }
    // The touched terms are those of every touched boundary and those citing a changed file.
    let touched = |term: &Term<'_>| {
        (!term.context.is_empty() && contexts.contains(term.context))
            || term.evidence.iter().any(|item| changed.contains(item.path.as_str()))
    };
    let adopted = input.ontology.iter().flat_map(|ontology| &ontology.concepts).map(|concept| Term {
        context: concept.context_id.as_deref().unwrap_or_default(),
        evidence: &concept.evidence,
        importance: concept.importance,
        source_verdict: concept.source_verdict,
    });
    let scoped = input.work_scope.iter().flat_map(|scope| &scope.concepts).map(|concept| Term {
        context: &concept.context_id,
        evidence: &concept.evidence,
        importance: concept.importance,
        source_verdict: concept.source_verdict,
    });
    let adopted: Vec<Term<'_>> = adopted.filter(touched).collect();
    // An adopted term that states no importance, or whose source is conflicting or unconfirmed, leaves the meaning
    // unconfirmed whatever file it cites: no review claim establishes it.
    let unconfirmed = adopted.iter().any(|term| {
        term.importance == Importance::Unknown
            || matches!(term.source_verdict, SourceVerdict::Conflicting | SourceVerdict::Unconfirmed)
    });
    let importance = highest_importance(
        adopted.iter().map(|term| term.importance).chain(scoped.filter(touched).map(|term| term.importance)),
    );
    let source = if input.ontology.is_some() {
        Some(TierFactsBoundariesSource::Ontology)
    } else {
        input.work_scope.map(|_| TierFactsBoundariesSource::Source)
    };
    TierFactsBoundaries {
        importance: if unconfirmed { Importance::Unknown } else { importance },
        unmapped,
        unconfirmed: Some(unconfirmed),
        source,
        contexts: owned(contexts),
        rules: owned(rules),
    }
}

/// The highest of the importances; unknown when there is none or one of them is.
fn highest_importance(importances: impl Iterator<Item = Importance>) -> Importance {
    let highest = importances.max_by_key(|importance| match importance {
        Importance::Low => 0,
        Importance::Medium => 1,
        Importance::High => 2,
        Importance::Unknown => 3,
    });
    highest.unwrap_or(Importance::Unknown)
}

/// The test files the change adds that the base lacks, with their lines: a code change must add one, so size bounds skip
/// them.
fn added_tests(files: &[DiffFile], base: &Source<'_>) -> TierFactsAddedTests {
    let added = files.iter().filter(|file| {
        file.kind == FileKind::Text
            && file.previous_path.is_none()
            && file.deletions == 0.0
            && is_test_path(&file.path)
            && !is_check_configuration_path(&file.path)
            && !base.has(&file.path)
    });
    let mut tests = TierFactsAddedTests::default();
    for file in added {
        tests.paths.push(file.path.clone());
        tests.lines += file.additions;
    }
    tests
}

/// The file as one whose diff does not show its whole change.
fn special(file: &DiffFile) -> Option<TierFactsSpecial> {
    let shown = file.kind == FileKind::Text;
    (!shown).then(|| TierFactsSpecial { path: file.path.clone(), kind: file.kind })
}

/// The positions, in the review's defects, of the ones it claims are pre-existing whose claim the control service
/// confirms: the defect quotes code, and every quote is in the head's file with the cited digest and in the fixed base
/// commit's file of the same path. A claim it cannot confirm, a snapshot it could not read included, stays the change's
/// own defect. None when none is confirmed.
fn pre_existing_defects(defects: &[ReviewDefect], base: &Source<'_>, head: &Source<'_>) -> Option<Vec<f64>> {
    let in_base = |item: &Evidence| base.text(&item.path).is_some_and(|content| content.contains(&item.quote));
    let confirmed: Vec<f64> = defects
        .iter()
        .enumerate()
        .filter(|(_, defect)| {
            defect.pre_existing == Some(true)
                && valid_evidence(&defect.evidence, head.snapshot)
                && defect.evidence.iter().all(in_base)
        })
        .map(|(position, _)| position as f64)
        .collect();
    (!confirmed.is_empty()).then_some(confirmed)
}
