use base::Result;
use cstore::{FastLaneAllowedEffect, MaxImportance, TierRubric};
use domain::{Code, ensure};
use jsjson::Value;

use crate::FIXED_CATEGORIES;

/// The effects a fast lane may allow. State, concurrency and storage changes never merge without a person, so no lane
/// can allow them.
const LANE_EFFECTS: [FastLaneAllowedEffect; 3] =
    [FastLaneAllowedEffect::Documentation, FastLaneAllowedEffect::Interface, FastLaneAllowedEffect::Runtime];

/// The largest integer JavaScript keeps exactly.
const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

/// Reads a rubric an administrator states, as JSON. A rubric names its complexity bounds, a location list for every
/// fixed category, its extra escalations and at most 20 fast lanes, each of which states its size, paths, purpose,
/// change type and allowed effects, its maximum importance low. It holds nothing else, so it can add escalations but
/// never relax the fixed categories, the weakening rule or the human floor. Nothing is coerced: any other value is
/// invalid input.
pub fn parse_tier_rubric(value: &Value) -> Result<TierRubric> {
    ensure(is_rubric(value), Code::InvalidInput)?;
    jsjson::from_value(value.clone()).map_err(|_| Code::InvalidInput.error())
}

fn is_rubric(value: &Value) -> bool {
    object(
        value,
        &[
            ("business", &|value| {
                object(
                    value,
                    &[("coreContexts", &|value| ids(value, 200)), ("coreRules", &|value| ids(value, 500))],
                )
            }),
            ("complexity", &|value| object(value, &[("low", &is_bound), ("medium", &is_bound)])),
            ("fixedPaths", &|value| {
                object(value, &FIXED_CATEGORIES.map(|category| (category.as_str(), &optional_globs as Rule)))
            }),
            ("extraHigh", &|value| list(value, 0, 50, is_escalation)),
            ("fastLanes", &|value| list(value, 0, 20, is_fast_lane)),
        ],
    )
}

fn is_bound(value: &Value) -> bool {
    let count = |value: &Value| integer(value, 0.0);
    object(value, &[("maxLines", &count), ("maxFiles", &count), ("maxContexts", &count)])
}

fn is_escalation(value: &Value) -> bool {
    object(value, &[("name", &|value| text(value, 200)), ("paths", &required_globs)])
}

fn is_fast_lane(value: &Value) -> bool {
    object(
        value,
        &[
            ("name", &|value| text(value, 200)),
            ("maxLines", &|value| integer(value, 1.0)),
            ("maxFiles", &|value| integer(value, 1.0)),
            ("allowedPaths", &required_globs),
            ("excludedPaths", &optional_globs),
            ("purpose", &|value| text(value, 4000)),
            ("maxImportance", &|value| value.as_js().is_some_and(|text| *text == *MaxImportance::Low.as_str())),
            ("requiresOntology", &|value| value.as_bool().is_some()),
            ("changeType", &|value| text(value, 500)),
            ("allowedEffects", &|value| list(value, 0, LANE_EFFECTS.len(), is_lane_effect)),
        ],
    )
}

fn is_lane_effect(value: &Value) -> bool {
    value.as_js().is_some_and(|text| LANE_EFFECTS.iter().any(|effect| *text == *effect.as_str()))
}

fn ids(value: &Value, most: usize) -> bool {
    list(value, 0, most, |id| text(id, 200))
}

fn required_globs(value: &Value) -> bool {
    list(value, 1, 100, is_glob)
}

fn optional_globs(value: &Value) -> bool {
    list(value, 0, 100, is_glob)
}

fn is_glob(value: &Value) -> bool {
    text(value, 1000)
}

type Rule<'a> = &'a dyn Fn(&Value) -> bool;

/// An object of exactly the fields, all of them required.
fn object(value: &Value, fields: &[(&str, Rule)]) -> bool {
    value.as_object().is_some_and(|members| {
        members.len() == fields.len() && fields.iter().all(|(name, rule)| members.get(*name).is_some_and(rule))
    })
}

fn list(value: &Value, least: usize, most: usize, item: impl Fn(&Value) -> bool) -> bool {
    value.as_array().is_some_and(|items| (least..=most).contains(&items.len()) && items.iter().all(item))
}

/// A text that is not empty and has at most `most` code points.
fn text(value: &Value, most: usize) -> bool {
    value.as_js().is_some_and(|text| (1..=most).contains(&text.code_point_count()))
}

/// A safe integer of at least `least`.
fn integer(value: &Value, least: f64) -> bool {
    value
        .as_number()
        .is_some_and(|number| number.fract() == 0.0 && number.abs() <= MAX_SAFE_INTEGER && number >= least)
}
