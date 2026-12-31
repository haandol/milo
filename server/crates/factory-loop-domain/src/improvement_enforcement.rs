use std::collections::HashMap;
use std::ops::Range;

use cstore::{BenchmarkArmResultStatus, Evolution, EvolutionStatus, ImprovementPoint, Run, RunKind, RunStatus};
use cstore::{ImprovementPointEnforcement as Enforcement, RunImprovement};
use jsjson::JsStr;

use crate::loop_metrics::is_product_run;
use crate::{ChangeEnforcement, LoopRecords, improvement_of, needs_check};

/// The words people read for an enforcement kind.
pub fn enforcement_label(enforcement: Enforcement) -> &'static str {
    match enforcement {
        Enforcement::Registered => "등록 검사",
        Enforcement::HarnessCheck => "하네스 검사",
        Enforcement::Guidance => "지침 문장",
    }
}

/// The enforcement a proposal plans: a registered check when it describes one it adds, guidance otherwise.
pub fn proposed_enforcement(registered_check: Option<&str>) -> Enforcement {
    let describes_check = registered_check.is_some_and(|check| !JsStr::new(check).trim().is_empty());
    if describes_check { Enforcement::Registered } else { Enforcement::Guidance }
}

/// How a point is enforced: the kind it records, or, for a point recorded before points had one, the kind its proposal
/// plans.
pub fn enforcement_of(point: &ImprovementPoint) -> Enforcement {
    point.enforcement.unwrap_or_else(|| proposed_enforcement(point.proposal.registered_check.as_deref()))
}

fn guidance_only(points: &[ImprovementPoint]) -> usize {
    points.iter().filter(|point| enforcement_of(point) == Enforcement::Guidance).count()
}

/// How a point is enforced once a build's changes are known: a point that plans a check is a registered check when the
/// changes register a new one, a harness check when they change one that exists, and guidance when they do neither,
/// whatever its proposal says; a point that plans guidance and needs no check stays guidance.
pub fn enforced_point(point: &ImprovementPoint, changes: &ChangeEnforcement) -> Enforcement {
    let plans_check = proposed_enforcement(point.proposal.registered_check.as_deref()) == Enforcement::Registered;
    if !plans_check && !needs_check(point) {
        Enforcement::Guidance
    } else if !changes.added.is_empty() {
        Enforcement::Registered
    } else if !changes.harness.is_empty() {
        Enforcement::HarnessCheck
    } else {
        Enforcement::Guidance
    }
}

/// The problems of a build that enforces a point needing a check only by guidance, one per such point in order: such a
/// build is built again.
pub fn unenforced_points(points: &[ImprovementPoint], changes: &ChangeEnforcement) -> Vec<String> {
    points
        .iter()
        .filter(|point| needs_check(point) && enforced_point(point, changes) == Enforcement::Guidance)
        .map(|point| {
            format!(
                "개선점 {}의 원인은 지침 문장으로 고친 뒤 다시 나와 등록 검사나 하네스 검사로 막아야 합니다.",
                point.id
            )
        })
        .collect()
}

/// The lines a pull request body shows for the points: each with its cause, evidence requests and enforcement, then how
/// many are enforced only by guidance.
pub fn enforcement_lines(points: &[ImprovementPoint]) -> Vec<String> {
    let point_line = |point: &ImprovementPoint| {
        format!(
            "- {} ({}): 근거 요청 {} · 강제 방식: {}",
            point.id,
            point.cause.as_str(),
            point.request_ids.join(", "),
            enforcement_label(enforcement_of(point)),
        )
    };
    let count = format!("지침 문장만으로 고친 개선점: {}개", guidance_only(points));
    points.iter().map(point_line).chain([count]).collect()
}

/// How the factory loop's improvements were enforced over a window, an observation that gates nothing.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct EnforcementMeasure {
    /// The points of the batches activated in the window.
    pub points: usize,
    /// How many of them only guidance enforces.
    pub guidance: usize,
    /// That share; none without points.
    pub guidance_share: Option<f64>,
    /// The product change runs that failed in the window on a check an activated batch answers for, after that batch's
    /// activation: checks that block work needlessly show here.
    pub check_failures: usize,
}

/// When an adopted bundle was activated: its adoption time, or for a bundle recorded without one, its last update.
pub fn activated_at(evolution: &Evolution) -> f64 {
    evolution.adopted_at.unwrap_or(evolution.updated_at)
}

/// The measure of a window from the records and the project's bundles: a batch is activated when its bundle was adopted
/// (see [`activated_at`]); a run failed in the window when its latest record there is a failure.
pub fn enforcement_measure<'a>(
    records: &LoopRecords<'_>,
    evolutions: impl IntoIterator<Item = &'a Evolution>,
    window: &Range<f64>,
) -> EnforcementMeasure {
    let activations: HashMap<&str, f64> = evolutions
        .into_iter()
        .filter(|evolution| evolution.status == EvolutionStatus::Adopted)
        .map(|evolution| (evolution.id.as_str(), activated_at(evolution)))
        .collect();
    let activated: Vec<(f64, &RunImprovement)> = records
        .runs
        .iter()
        .filter_map(|run| improvement_of(run))
        .filter_map(|batch| Some((*activations.get(batch.evolution_id.as_deref()?)?, batch)))
        .collect();
    let within = activated.iter().filter(|(at, _)| window.contains(at));
    let (points, guidance) = within.fold((0, 0), |(points, guidance), (_, batch)| {
        (points + batch.points.len(), guidance + guidance_only(&batch.points))
    });
    EnforcementMeasure {
        points,
        guidance,
        guidance_share: (points > 0).then_some(guidance as f64 / points as f64),
        check_failures: records
            .runs
            .iter()
            .filter(|run| is_failed_product_change(run) && window.contains(&run.updated_at))
            .filter(|run| activated.iter().any(|(at, batch)| run.created_at >= *at && fails_check_of(run, batch)))
            .count(),
    }
}

fn is_failed_product_change(run: &Run) -> bool {
    is_product_run(run) && run.kind == RunKind::Change && run.status == RunStatus::Failed
}

fn fails_check_of(run: &Run, batch: &RunImprovement) -> bool {
    let answered = batch.enforcing_checks.as_deref().unwrap_or_default();
    run.checks
        .iter()
        .any(|check| check.status == BenchmarkArmResultStatus::Failed && answered.contains(&check.name))
}
