//! Whether the review compared the change with existing code of the units it touches.

use cstore::{
    SimilarLocation, TierFactsSimilar, TierFactsSimilarRejected, TierFactsSimilarUnchecked, TierFactsSimilarUnit,
    TierFactsSimilarUnitStatus,
};
use indexmap::{IndexMap, IndexSet};

use crate::boundaries::BoundaryIndex;
use crate::declarations::{PackageUnits, Unit};
use crate::source::{Source, previous_path};

/// One unit the change touches.
#[derive(PartialEq, Eq, Hash)]
enum ChangeUnit<'a> {
    /// A package or service unit, by its directory.
    Package(&'a str),
    /// A business boundary that files outside every package map to.
    Context(&'a str),
    /// A file outside every package that maps to no boundary.
    File(&'a str),
    /// A changed file whose unit the control service could not determine; no citation verifies it.
    Undetermined(&'a str),
}

impl ChangeUnit<'_> {
    fn label(&self) -> String {
        match self {
            ChangeUnit::Context(id) => format!("업무 경계 {id}"),
            ChangeUnit::Package(name) | ChangeUnit::File(name) | ChangeUnit::Undetermined(name) => name.to_string(),
        }
    }
}

/// What the citations established for one unit.
#[derive(Default)]
struct Compared<'a> {
    /// The business boundaries the unit's changed files map to.
    contexts: IndexSet<&'a str>,
    verified: bool,
    /// Citations that could cover the unit could not be read.
    unchecked: bool,
}

type Units<'a> = IndexMap<ChangeUnit<'a>, Compared<'a>>;

const ELSEWHERE: &str = "변경 파일과 다른 업무 경계·패키지의 위치입니다.";

/// Verifies the review's similar-implementation citations at the fixed base, unit by unit.
///
/// Each changed path (a renamed file's earlier path included) touches its package or service unit (the nearest project
/// manifest directory or a conventional monorepo unit) or, outside every package, each business boundary it maps to, or
/// itself when it maps to none. A changed path whose unit cannot be determined, because neither snapshot holds it or the
/// one that does was read incompletely, is an undetermined unit no citation verifies.
///
/// A package or service unit is verified only by a citation that lies in that same unit at the base, so one citation
/// never covers two packages, whatever boundary they share; a boundary unit of files outside every package is verified by
/// a citation the boundary maps to. Either needs the base to hold the cited lines. A citation of a file the base holds
/// but could not read, or that a base read incompletely may hold or place in another unit, leaves its units unchecked
/// instead of refused.
pub(crate) fn similar_citations<'a>(
    files: &'a [cstore::DiffFile],
    citations: &[SimilarLocation],
    base: &Source<'_>,
    head: &Source<'_>,
    boundaries: &BoundaryIndex<'a>,
) -> TierFactsSimilar {
    let base_units = PackageUnits::new(base.snapshot);
    let mut units = touched_units(files, base, head, &base_units, boundaries);
    let mut similar = TierFactsSimilar::default();
    for cited in citations {
        match compare(cited, &mut units, base, &base_units, boundaries) {
            Citation::Verified => similar.verified.push(cited.clone()),
            Citation::Rejected(reason) => similar
                .rejected
                .push(TierFactsSimilarRejected { path: cited.path.clone(), reason: reason.to_owned() }),
            Citation::Unchecked(reason) => similar
                .unchecked
                .push(TierFactsSimilarUnchecked { path: cited.path.clone(), reason: reason.to_owned() }),
        }
    }
    similar.units = units
        .iter()
        .map(|(unit, compared)| TierFactsSimilarUnit { unit: unit.label(), status: status(unit, compared) })
        .collect();
    similar
}

fn status(unit: &ChangeUnit<'_>, compared: &Compared<'_>) -> TierFactsSimilarUnitStatus {
    if matches!(unit, ChangeUnit::Undetermined(_)) {
        TierFactsSimilarUnitStatus::Undetermined
    } else if compared.verified {
        TierFactsSimilarUnitStatus::Verified
    } else if compared.unchecked {
        TierFactsSimilarUnitStatus::Unchecked
    } else {
        TierFactsSimilarUnitStatus::Missing
    }
}

fn touched_units<'a>(
    files: &'a [cstore::DiffFile],
    base: &Source<'_>,
    head: &Source<'_>,
    base_units: &PackageUnits<'_>,
    boundaries: &BoundaryIndex<'a>,
) -> Units<'a> {
    let head_units = PackageUnits::new(head.snapshot);
    let mut units = Units::new();
    for file in files {
        for path in std::iter::once(file.path.as_str()).chain(previous_path(file)) {
            // The head places a path it holds; the base places a deleted file and a renamed file's earlier path.
            let unit = if path == file.path && head.has(path) {
                head_units.of(path)
            } else if base.has(path) {
                base_units.of(path)
            } else {
                Unit::Undetermined
            };
            let contexts = boundaries.of(path).contexts;
            match unit {
                Unit::Undetermined => {
                    units.entry(ChangeUnit::Undetermined(path)).or_default();
                }
                Unit::Package(package) => {
                    units.entry(ChangeUnit::Package(package)).or_default().contexts.extend(contexts);
                }
                Unit::Outside if contexts.is_empty() => {
                    units.entry(ChangeUnit::File(path)).or_default();
                }
                Unit::Outside => {
                    for id in contexts {
                        units.entry(ChangeUnit::Context(id)).or_default().contexts.insert(id);
                    }
                }
            }
        }
    }
    units
}

/// What became of one citation.
enum Citation {
    Verified,
    Rejected(&'static str),
    Unchecked(&'static str),
}

/// Judges a citation and records on the units it covers what it established.
fn compare<'a>(
    cited: &SimilarLocation,
    units: &mut Units<'a>,
    base: &Source<'_>,
    base_units: &PackageUnits<'_>,
    boundaries: &BoundaryIndex<'a>,
) -> Citation {
    if base.complete() && !base.has(&cited.path) {
        return Citation::Rejected("기준 커밋에 없는 위치입니다.");
    }
    let cited_unit = base_units.of(&cited.path);
    let cited_contexts = boundaries.of(&cited.path).contexts;
    let covered = |unit: &ChangeUnit<'_>, compared: &Compared<'_>| match unit {
        // A base read incompletely cannot place the cited file in a unit: it may lie in any.
        ChangeUnit::Package(package) => match cited_unit {
            Unit::Package(cited) => cited == *package,
            Unit::Outside => false,
            Unit::Undetermined => true,
        },
        _ => cited_contexts.iter().any(|id| compared.contexts.contains(id)),
    };
    let mut covered: Vec<&mut Compared<'_>> =
        units.iter_mut().filter(|(unit, compared)| covered(unit, compared)).map(|(_, compared)| compared).collect();
    if covered.is_empty() {
        return Citation::Rejected(ELSEWHERE);
    }
    let content = base.text(&cited.path);
    let unread = if cited_unit == Unit::Undetermined {
        Some("기준 커밋을 모두 읽지 못했습니다.")
    } else {
        content.is_none().then_some("기준 커밋의 내용을 읽지 못했습니다.")
    };
    if let Some(reason) = unread {
        covered.iter_mut().for_each(|compared| compared.unchecked = true);
        return Citation::Unchecked(reason);
    }
    let lines = content.map_or(0, |content| content.matches('\n').count() + 1);
    if cited.start_line > cited.end_line || cited.end_line > lines as f64 {
        return Citation::Rejected("기준 커밋의 파일에 없는 행 범위입니다.");
    }
    covered.iter_mut().for_each(|compared| compared.verified = true);
    Citation::Verified
}
