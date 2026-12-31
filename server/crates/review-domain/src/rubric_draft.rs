//! A tier rubric drafted from examples people marked with a tier.

use base::Result;
use cstore::{Example, FastLane, FastLaneAllowedEffect, MaxImportance, PullTierLabel, TierBound, TierRubric};
use cstore::{TierRubricComplexity, TierRubricFixedPaths};
use domain::{Code, FACTORY_PATH};
use indexmap::IndexSet;
use jsjson::format_number;

use crate::boundaries::Boundaries;
use crate::pull_rules::changed_lines;

/// A drafted rubric, and where each of its numeric conditions comes from.
#[derive(Clone, Debug, PartialEq)]
pub struct DerivedRubric {
    pub rubric: TierRubric,
    pub rationale: String,
}

/// An example with what its change measures.
struct Measured<'a> {
    example: &'a Example,
    lines: f64,
    files: f64,
    boundaries: Boundaries,
}

impl Measured<'_> {
    fn is(&self, tier: PullTierLabel) -> bool {
        self.example.tier == Some(tier)
    }

    fn is_mapped(&self) -> bool {
        self.boundaries.unmapped.is_empty()
    }

    fn summary(&self) -> String {
        let Boundaries { contexts, unmapped } = &self.boundaries;
        let touched = if !self.is_mapped() {
            format!("업무 경계 미확인 ({})", unmapped.join(", "))
        } else if contexts.is_empty() {
            "업무 경계 0개".to_owned()
        } else {
            format!("업무 경계 {}개 ({})", contexts.len(), contexts.join(", "))
        };
        format!(
            "#{} {}: {}행 · {}개 파일 · {touched}",
            self.example.remote.remote_id,
            self.example.tier.map_or("", |tier| tier.as_str()),
            format_number(self.lines),
            format_number(self.files),
        )
    }
}

/// The complexity of a group of examples: the most of each measure, and none for an empty group.
struct Complexity {
    lines: f64,
    files: f64,
    /// The most boundaries one example touches; None when the adopted model leaves an example unmapped.
    contexts: Option<f64>,
}

impl Complexity {
    fn of(group: &[&Measured<'_>]) -> Complexity {
        let most = |measure: fn(&Measured<'_>) -> f64| group.iter().map(|item| measure(item)).fold(0.0, f64::max);
        Complexity {
            lines: most(|item| item.lines),
            files: most(|item| item.files),
            contexts: group
                .iter()
                .all(|item| item.is_mapped())
                .then(|| most(|item| item.boundaries.contexts.len() as f64)),
        }
    }
}

/// Drafts a rubric from tier-marked examples: the complexity bounds of the low and medium examples, a fast lane covering
/// the low examples' paths, and the fixed-category locations every rubric names. The business boundary counts are the
/// examples' own when the adopted model maps every file of them, else defaults. The rationale shows every numeric
/// condition with the examples' actual values and says which are defaults. A draft the rubric rules refuse (such as a lane
/// whose change type is empty) is `InvalidInput`.
pub fn derive_rubric(
    examples: &[Example],
    ontology_enabled: bool,
    boundaries_of: impl Fn(&Example) -> Boundaries,
) -> Result<DerivedRubric> {
    let examples: Vec<Measured<'_>> = examples
        .iter()
        .map(|example| Measured {
            example,
            lines: changed_lines(&example.remote),
            files: example.remote.files.len() as f64,
            boundaries: boundaries_of(example),
        })
        .collect();
    let low: Vec<_> = examples.iter().filter(|item| item.is(PullTierLabel::Low)).collect();
    let up_to_medium: Vec<_> = examples.iter().filter(|item| !item.is(PullTierLabel::High)).collect();
    let (easiest, easier) = (Complexity::of(&low), Complexity::of(&up_to_medium));
    let low_contexts = easiest.contexts.unwrap_or(1.0);
    let complexity = TierRubricComplexity {
        low: TierBound { max_lines: easiest.lines, max_files: easiest.files, max_contexts: low_contexts },
        medium: TierBound {
            max_lines: easier.lines,
            max_files: easier.files,
            max_contexts: easier.contexts.unwrap_or(2.0).max(low_contexts),
        },
    };
    let rubric = TierRubric {
        fast_lanes: low_lane(&low, &complexity.low, ontology_enabled).into_iter().collect(),
        complexity,
        fixed_paths: fixed_paths(),
        ..TierRubric::default()
    };
    let value = jsjson::to_value(&rubric).map_err(|_| Code::InvalidInput.error())?;
    reviewtier::parse_tier_rubric(&value)?;

    let mut rationale = vec![
        format!("마킹 예시 {}에서 만들었습니다.", tier_counts(&examples)),
        format!("예시별 실제 수치: {}.", examples.iter().map(Measured::summary).collect::<Vec<_>>().join("; ")),
        format!("복잡도 low: {} — low 예시의 최댓값.", bound(&rubric.complexity.low)),
        format!("복잡도 medium: {} — low·medium 예시의 최댓값.", bound(&rubric.complexity.medium)),
    ];
    let mut defaults = Vec::new();
    if easiest.contexts.is_none() {
        defaults.push(format!("low {}", format_number(rubric.complexity.low.max_contexts)));
    }
    if easier.contexts.is_none() {
        defaults.push(format!("medium {}", format_number(rubric.complexity.medium.max_contexts)));
    }
    if !defaults.is_empty() {
        let unmapped = up_to_medium.iter().filter(|item| !item.is_mapped());
        let unmapped: Vec<_> = unmapped.map(|item| format!("#{}", item.example.remote.remote_id)).collect();
        rationale.push(format!(
            "업무 경계 수는 예시의 파일을 업무 경계에 대응시키지 못해 기본값({})입니다: {}.",
            defaults.join(", "),
            unmapped.join(", "),
        ));
    }
    rationale.push(lane_rationale(rubric.fast_lanes.first(), &rubric.complexity.low));
    rationale.push("고정 상향 위치는 기본값이므로 검토해야 합니다.".to_owned());
    Ok(DerivedRubric { rubric, rationale: rationale.join(" ") })
}

/// The locations every drafted rubric names for its fixed categories; built-in locations always apply. The factory
/// definition holds the work prompt template, the checks and the required CI.
fn fixed_paths() -> TierRubricFixedPaths {
    let paths = |paths: &[&str]| paths.iter().map(|path| path.to_string()).collect();
    TierRubricFixedPaths {
        instructions: paths(&["AGENTS.md", "**/AGENTS.md", "DESIGN.md", FACTORY_PATH]),
        ci: paths(&[".github/**", FACTORY_PATH]),
        contracts: paths(&["docs/adr/**"]),
        ..TierRubricFixedPaths::default()
    }
}

/// The paths a drafted fast lane leaves out.
const EXCLUDED_PATHS: [&str; 5] = [".github/**", "docs/adr/**", "AGENTS.md", "DESIGN.md", FACTORY_PATH];

/// The longest change type a lane states, in UTF-16 units.
const MAX_CHANGE_TYPE: usize = 500;

/// The fast lane of the low examples; None without one.
fn low_lane(low: &[&Measured<'_>], complexity: &TierBound, ontology_enabled: bool) -> Option<FastLane> {
    let first = low.first()?;
    let explanations: Vec<&str> = low.iter().map(|item| item.example.explanation.as_str()).collect();
    let change_type = js::prefix_utf16(explanations.join(" / "), MAX_CHANGE_TYPE);
    let paths: IndexSet<&String> =
        low.iter().flat_map(|item| &item.example.remote.files).map(|file| &file.path).collect();
    Some(FastLane {
        name: "low-examples".to_owned(),
        max_lines: complexity.max_lines.max(1.0),
        max_files: complexity.max_files.max(1.0),
        allowed_paths: paths.into_iter().cloned().collect(),
        excluded_paths: EXCLUDED_PATHS.map(str::to_owned).to_vec(),
        purpose: first.example.explanation.clone(),
        max_importance: MaxImportance::Low,
        requires_ontology: ontology_enabled,
        // A pair the cut splits becomes one replacement character.
        change_type: change_type.well_formed().into_owned(),
        allowed_effects: vec![FastLaneAllowedEffect::Documentation],
    })
}

fn tier_counts(examples: &[Measured<'_>]) -> String {
    let tiers = [PullTierLabel::Low, PullTierLabel::Medium, PullTierLabel::High];
    let count = |tier: PullTierLabel| examples.iter().filter(|item| item.is(tier)).count();
    tiers.map(|tier| format!("{} {}개", tier.as_str(), count(tier))).join(", ")
}

fn size(lines: f64, files: f64) -> String {
    format!("{}행 · {}개 파일", format_number(lines), format_number(files))
}

fn bound(bound: &TierBound) -> String {
    let size = size(bound.max_lines, bound.max_files);
    format!("최대 {size} · 업무 경계 {}개", format_number(bound.max_contexts))
}

fn lane_rationale(lane: Option<&FastLane>, complexity: &TierBound) -> String {
    let Some(lane) = lane else {
        return "low 예시가 없어 바로 머지 범주가 없으며 low를 판정하지 않습니다.".to_owned();
    };
    let raised = if (lane.max_lines, lane.max_files) == (complexity.max_lines, complexity.max_files) {
        ".".to_owned()
    } else {
        format!("은 {}이며 범주 조건은 1 이상입니다.", size(complexity.max_lines, complexity.max_files))
    };
    format!(
        "바로 머지 범주 low-examples: 최대 {} — low 예시의 최댓값{raised} 경로는 low 예시가 바꾼 파일이며, 허용 영향은 기본값(documentation)이므로 검토해야 합니다.",
        size(lane.max_lines, lane.max_files),
    )
}
