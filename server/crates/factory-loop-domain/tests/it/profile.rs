use cstore::Profile;
use factory_loop_domain::{DEFAULT_INSTRUCTIONS, loop_profile, loop_settings};
use jsjson::{Object, Value};

use crate::support::*;

fn object(json: &str) -> Object {
    jsjson::parse(json).unwrap().as_object().expect("an object").clone()
}

fn default_settings() -> Object {
    object(&jsjson::encode(&loop_settings(None)).unwrap())
}

/// The profile as a run reads it from its record.
fn read(product: &Object, settings: &Object) -> Profile {
    decode(&jsjson::parse(loop_profile(product, settings).to_json()).unwrap())
}

#[test]
fn the_loop_works_under_the_products_profile_with_its_own_settings() {
    for case in cases(&LOOP, "profiles") {
        let [product, settings] =
            ["product", "settings"].map(|key| case.member(key).as_object().expect("a record"));
        let profile = Value::from(loop_profile(product, settings));
        assert_eq!(content_of(&profile), content_of(case.member("profile")), "{}", text(case.member("name")));
    }
}

#[test]
fn without_an_active_definition_the_loop_works_under_the_default_instructions() {
    let product = cases(&LOOP, "profiles")[0].member("product").as_object().expect("a profile");
    let profile = read(product, &default_settings());
    assert_eq!(profile.harness_instructions, DEFAULT_INSTRUCTIONS);
    assert_eq!(profile.checks.len(), 1);
}

#[test]
fn improvement_work_is_prepared_as_the_products_work_unless_the_loop_states_otherwise() {
    let product = object(
        r#"{"checks":[{"name":"unit","command":["npm","test"]}],"factory":{
            "hooks":{"afterCreate":"pnpm install","timeoutMs":600000},"tools":{"node":"26"}}}"#,
    );
    for (hooks, script, timeout) in [
        ("{}", "pnpm install", 600_000.0),
        (r#"{"timeoutMs":60000}"#, "pnpm install", 600_000.0),
        (r#"{"timeoutMs":120000}"#, "pnpm install", 120_000.0),
        (r#"{"afterCreate":"npm ci","timeoutMs":60000}"#, "npm ci", 600_000.0),
    ] {
        // A check of the product's name stays the product's; the loop only adds.
        let settings = object(
            r#"{"limits":{"rounds":6,"activeMs":60000},"checks":[{"name":"unit","command":["true"]},
                {"name":"guide","command":["npm","run","lint"],"kind":"lint","timeoutMs":300000}]}"#,
        );
        let profile = read(&product, &settings.with("hooks", object(hooks)));
        let factory = profile.factory.expect("factory settings");
        let prepared = factory.hooks.expect("hooks");
        assert_eq!(
            (prepared.after_create.as_deref(), prepared.timeout_ms),
            (Some(script), Some(timeout)),
            "{hooks}"
        );
        assert_eq!(content(&factory.tools), r#"{"node":"26"}"#);
        assert_eq!(
            content(&profile.checks),
            r#"[{"command":["npm","test"],"name":"unit"},{"command":["npm","run","lint"],"kind":"lint","name":"guide","timeoutMs":300000}]"#
        );
    }
}

#[test]
fn a_products_hooks_without_a_limit_run_under_the_default_one() {
    let product = object(r#"{"checks":[],"factory":{"hooks":{"beforeRun":"true"}}}"#);
    let hooks = read(&product, &default_settings()).factory.and_then(|factory| factory.hooks).expect("hooks");
    assert_eq!((hooks.before_run.as_deref(), hooks.timeout_ms), (Some("true"), Some(60_000.0)));
}

#[test]
fn neither_side_stating_hooks_and_tools_leaves_none() {
    let profile = loop_profile(&object(r#"{"checks":[]}"#), &object(r#"{"limits":{},"checks":[]}"#));
    assert_eq!(profile.object("factory").map(Object::to_json).as_deref(), Some("{}"));
}
