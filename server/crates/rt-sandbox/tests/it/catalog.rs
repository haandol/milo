use std::fs;

use jsjson::{Object, Value, arr, obj};
use rt_sandbox::sandbox::{model_catalog, write_model_catalog};

use crate::directory;

/// A catalog as `codex debug models --bundled` prints it, with the members the runtime changes and some it keeps.
const BUNDLED: &str = r#"{"models":[
	{"slug":"fixture-1-small","context_window":128000,"max_context_window":128000,"model_messages":null,"base_instructions":"Older instructions."},
	{"slug":"fixture-1","display_name":"Fixture 1","context_window":500000,"max_context_window":872000,
	 "apply_patch_tool_type":"freeform","truncation_policy":{"mode":"tokens","limit":10000},
	 "model_messages":{"instructions_template":"Use rg.\n- Batch reads in one functions.exec call.\nKeep edits small.\n","approvals":{"never":"x"}},
	 "base_instructions":"Use rg.","use_responses_lite":true,"tool_mode":"code_mode_only","multi_agent_version":"v2",
	 "supports_search_tool":true,"experimental_supported_tools":["clock"],"web_search_tool_type":"text_and_image",
	 "additional_speed_tiers":["fast"],"service_tiers":[{"id":"priority"}],"default_service_tier":"priority",
	 "availability_nux":{"message":"New."},"upgrade":{"model":"fixture-2"}}
]}"#;

fn entry(model: &str) -> Object {
    let catalog = model_catalog(BUNDLED.as_bytes(), model).unwrap().expect("Codex bundles the model");
    let mut catalog = jsjson::parse(&catalog).unwrap();
    let models = catalog.as_object_mut().unwrap().get_mut("models").and_then(Value::as_array_mut).unwrap();
    assert_eq!(models.len(), 1);
    match models.remove(0) {
        Value::Object(entry) => entry,
        other => panic!("{other:?}"),
    }
}

/// The object with its members in one order.
fn sorted(object: &Object) -> Vec<(String, Value)> {
    let mut members: Vec<_> = object.iter().map(|(key, value)| (key.to_string(), value.clone())).collect();
    members.sort_by(|a, b| a.0.cmp(&b.0));
    members
}

#[test]
fn the_catalog_knows_an_inference_profile_by_its_model() {
    let want = obj! {
        "slug" => "eu.openai.fixture-1", "display_name" => "Fixture 1", "apply_patch_tool_type" => "freeform",
        "truncation_policy" => obj! { "mode" => "tokens", "limit" => 10_000.0 },
        // The window stays below the input length that costs a multiple of the price.
        "context_window" => 272_000.0, "max_context_window" => 272_000.0,
        // No instruction names a tool the runtime does not offer.
        "model_messages" => obj! {
            "approvals" => obj! { "never" => "x" }, "instructions_template" => "Use rg.\nKeep edits small.\n",
        },
        // One agent, whose tools are all in the request's own list and act only through Codex.
        "use_responses_lite" => false, "tool_mode" => "direct", "multi_agent_version" => "disabled",
        "supports_search_tool" => false, "experimental_supported_tools" => arr![], "web_search_tool_type" => "text",
        "additional_speed_tiers" => arr![], "service_tiers" => arr![], "default_service_tier" => Value::Null,
        "availability_nux" => Value::Null, "upgrade" => Value::Null,
    };
    assert_eq!(sorted(&entry("eu.openai.fixture-1")), sorted(&want));
    // The model's own name, as at its provider's endpoint, gets the same entry.
    assert_eq!(sorted(&entry("fixture-1")), sorted(&want.with("slug", "fixture-1")));
    // A smaller window of the model's own stays, and so do instructions without a template and messages it has none of.
    let small = entry("us-gov.openai.fixture-1-small");
    assert_eq!(small.number("context_window"), Some(128_000.0));
    assert_eq!(small.text("base_instructions"), "Older instructions.");
    assert_eq!(small.get("model_messages"), Some(&Value::Null));
}

#[test]
fn a_model_codex_does_not_bundle_gets_no_catalog() {
    for model in ["global.openai.fixture-2", "global.openai.fixture-1-large", "fixture", "probe"] {
        assert_eq!(model_catalog(BUNDLED.as_bytes(), model).unwrap(), None, "{model}");
    }
}

#[test]
fn a_catalog_that_cannot_be_read_is_refused() {
    let wide = r#"{"models":[{"slug":"fixture-1","context_window":"wide"}]}"#;
    for broken in ["", "[]", r#"{"models":[]}"#, wide] {
        assert!(model_catalog(broken.as_bytes(), "global.openai.fixture-1").is_err(), "{broken}");
    }
}

#[test]
fn the_catalog_is_written_again_at_a_restart() {
    let root = directory();
    let (bundled, state) = (root.path().join("bundled.json"), root.path().join("state"));
    fs::write(&bundled, BUNDLED).unwrap();
    let model = "global.openai.fixture-1";
    for _ in 0..2 {
        let path = write_model_catalog(&bundled, &state, model).unwrap().unwrap();
        assert_eq!(Some(fs::read_to_string(path).unwrap()), model_catalog(BUNDLED.as_bytes(), model).unwrap());
    }
    assert_eq!(write_model_catalog(&bundled, &state, "global.openai.fixture-2").unwrap(), None);
    assert!(write_model_catalog(&root.path().join("missing.json"), &state, model).is_err());
}
