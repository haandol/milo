//! What a rubric may state.

use base::Result;
use cstore::TierRubric;
use domain::{Code, code_of};
use jsjson::{JsString, Object, Value, from_utf16};
use reviewtier::*;

use crate::support::{review, rubric};

fn rubric_value() -> Object {
    jsjson::to_value(&rubric()).unwrap().as_object().unwrap().clone()
}

fn rubric_with(change: impl FnOnce(&mut Object)) -> Result<TierRubric> {
    let mut value = rubric_value();
    change(&mut value);
    parse_tier_rubric(&value.into())
}

fn rubric_with_lane(change: impl FnOnce(&mut Object)) -> Result<TierRubric> {
    rubric_with(|rubric| {
        let lanes = rubric.get_mut("fastLanes").and_then(Value::as_array_mut).unwrap();
        change(lanes[0].as_object_mut().unwrap());
    })
}

#[track_caller]
fn assert_refused(read: Result<TierRubric>) {
    assert_eq!(read.map_err(|error| code_of(&error)), Err(Code::InvalidInput));
}

#[test]
fn a_complete_rubric_is_read() {
    assert_eq!(rubric_with(|_| {}).unwrap(), rubric());
}

#[test]
fn a_rubric_that_omits_a_fixed_category_is_refused() {
    for category in FIXED_CATEGORIES {
        assert_refused(rubric_with(|rubric| {
            assert!(rubric.object_mut("fixedPaths").unwrap().delete(category.as_str()).is_some());
        }));
    }
}

#[test]
fn a_fast_lane_states_every_condition() {
    for key in ["maxLines", "maxFiles", "allowedPaths", "excludedPaths", "purpose", "changeType", "allowedEffects"]
    {
        assert_refused(rubric_with_lane(|lane| assert!(lane.delete(key).is_some())));
    }
}

#[test]
fn an_escalation_can_be_added_but_no_exception_to_the_fixed_rules() {
    let exceptions = [
        ("exceptions", Object::new().with("ci", vec![".github/**"]).into()),
        ("weakening", Value::Bool(false)),
        ("requiredApprovals", Object::new().with("high", 0).into()),
    ];
    for (key, value) in exceptions {
        assert_refused(rubric_with(|rubric| {
            rubric.set(key, value);
        }));
    }
    assert_refused(rubric_with_lane(|lane| {
        lane.set("maxImportance", "medium");
    }));
    let escalation = Object::new().with("name", "billing").with("paths", vec!["src/billing/**"]);
    let read = rubric_with(|rubric| {
        rubric.set("extraHigh", vec![escalation]);
    });
    assert_eq!(read.unwrap().extra_high[0].name, "billing");
}

/// Only the conditions of complexity are the rubric's: those of the other perspectives are fixed rules.
#[test]
fn a_rubric_holds_no_low_or_medium_condition_of_another_perspective() {
    let conditions = || rubric_value().object("complexity").unwrap().clone();
    for perspective in ["novelty", "verification"] {
        assert_refused(rubric_with(|rubric| {
            rubric.set(perspective, conditions());
        }));
    }
    for tier in ["low", "medium"] {
        assert_refused(rubric_with(|rubric| {
            rubric.object_mut("business").unwrap().set(tier, conditions().member(tier).clone());
        }));
    }
}

#[test]
fn no_lane_allows_a_state_concurrency_or_storage_change() {
    for effect in ["state", "concurrency", "storage"] {
        assert_refused(rubric_with_lane(|lane| {
            lane.set("allowedEffects", vec!["documentation", effect]);
        }));
    }
}

#[test]
fn a_text_is_bounded_in_code_points_and_a_lone_surrogate_is_one() {
    let read = |context: JsString| {
        rubric_with(|rubric| {
            rubric.object_mut("business").unwrap().set("coreContexts", vec![context]);
        })
    };
    let lone = |letters: usize| {
        let mut text = JsString::from("a".repeat(letters));
        text.push_str(from_utf16(&[0xDC00]));
        text
    };
    assert_eq!(read(lone(199)).unwrap().business.core_contexts, [format!("{}\u{fffd}", "a".repeat(199))]);
    assert!(read("😀".repeat(200).into()).is_ok());
    assert_refused(read(lone(200)));
    assert_refused(read("".into()));
}

#[test]
fn review_output_that_claims_an_approval_is_refused() {
    let mut output = jsjson::to_value(&review()).unwrap();
    assert!(cruntime::check("pullReview", &output).is_ok());
    output.as_object_mut().unwrap().set("approve", true);
    assert!(cruntime::check("pullReview", &output).is_err());
}
