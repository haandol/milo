//! What a project's UI test lane adds to the prompts.

use cruntime::{FactorySettings, Record};
use rt_prompts::{UI_TEST_LIMITS, UiAccount, UiLane, UiViewport, probe_writer_prompt};
use serde_json::{Value, json};

use crate::evaluation::{ENVIRONMENT, assert_carries_the_plan, assert_hides_the_repository, document};
use crate::fixture::{
    PLAN_INPUT, assert_excludes, assert_includes, assert_matches, data, plan_text, planning, typed,
};

/// The values of the test account and of the declared sign-in that the prompts must never carry.
const SECRETS: &[&str] = &[
    "member@example.test",
    "LOCAL-SEED-PASSWORD",
    "/login-route-marker",
    "USERNAME-FIELD-MARKER",
    "PASSWORD-FIELD-MARKER",
    "SUBMIT-BUTTON-MARKER",
];

/// A definition's uiTest with an account and a declared sign-in.
fn ui_test() -> Value {
    json!({
        "seed": ["node", "scripts/seed.js"],
        "accounts": {"member": {"username": SECRETS[0], "password": SECRETS[1]}},
        "login": {
            "route": SECRETS[2],
            "username": {"by": "name", "name": SECRETS[3]},
            "password": {"by": "name", "name": SECRETS[4]},
            "submit": {"by": "role", "role": "button", "name": SECRETS[5]},
        },
    })
}

fn preview() -> Value {
    json!({"command": ["node", "server.js"], "port": 3000, "routes": ["/accounts"]})
}

/// What a prompt says that another one does not, when it only adds one passage to it.
#[track_caller]
fn added<'a>(with: &'a str, without: &str) -> &'a str {
    let common = |mut pairs: Box<dyn Iterator<Item = (u8, u8)> + '_>| pairs.position(|(a, b)| a != b).unwrap();
    let start = common(Box::new(with.bytes().zip(without.bytes())));
    let length = with.len() - without.len();
    assert_eq!(with[start + length..], without[start..], "the lane changed more than its own passage");
    &with[start..start + length]
}

// With the lane on, the writer also learns to write UI tests and, as data, the lane's routes, account names with their
// fields, whether a sign-in is declared, the viewport and the limits; never an account's values or the sign-in's route
// and targets. Everything else of the prompt is the prompt without the lane.
#[test]
fn a_probe_writer_prompt_describes_an_active_ui_lane_by_names_only() {
    let tools: Record<String> = typed(json!({"fakepy": "3.13"}));
    let lane = UiLane {
        routes: vec!["/accounts".into(), "/settings".into()],
        accounts: vec![UiAccount { name: "member".into(), fields: vec!["username".into(), "password".into()] }],
        login: true,
        viewport: UiViewport { width: 1280, height: 800 },
        limits: UI_TEST_LIMITS,
    };
    let with = probe_writer_prompt(&document(), Some(&tools), Some(&lane)).unwrap();
    let without = probe_writer_prompt(&document(), Some(&tools), None).unwrap();
    assert_hides_the_repository(&with);
    assert_excludes(&with, SECRETS);
    let want = json!({
        "languageTools": {"fakepy": "3.13"},
        "ui": {
            "routes": ["/accounts", "/settings"],
            "accounts": [{"name": "member", "fields": ["username", "password"]}],
            "login": true,
            "viewport": {"width": 1280, "height": 800},
            "limits": {"tests": 5, "steps": 30, "screenshots": 3},
        },
    });
    assert_eq!(data(&with, ENVIRONMENT), want);
    assert_carries_the_plan(&data(&with, "PLAN.json (data):\n"));
    let instructions = |prompt: &str| prompt.split_once(ENVIRONMENT).unwrap().0.to_owned();
    let (with_lane, without_lane) = (instructions(&with), instructions(&without));
    let passage = added(&with_lane, &without_lane);
    assert_includes(passage, &["UI test", ".milo-evaluation/ui/"]);

    // Without the lane the writer learns nothing of UI tests.
    assert_excludes(&without, &["UI test", ".milo-evaluation/ui"]);
    assert_eq!(data(&without, ENVIRONMENT).get("ui"), None);

    // A lane without routes or accounts still names them, as empty lists.
    let bare = UiLane { routes: Vec::new(), accounts: Vec::new(), login: false, ..lane };
    let bare = probe_writer_prompt(&document(), None, Some(&bare)).unwrap();
    assert_matches(&data(&bare, ENVIRONMENT), &json!({"ui": {"routes": [], "accounts": [], "login": false}}));
}

// The plan's data never carries the test accounts or the sign-in, and a profile with only a preview or only UI tests
// plans as one with neither.
#[test]
fn a_plan_prompt_asks_for_screen_routes_and_elements_only_with_the_ui_lane() {
    let plan_with = |factory: Option<Value>| {
        let mut input = planning();
        input.run.profile.factory = factory.map(typed::<FactorySettings>);
        plan_text(&input)
    };
    let neither = plan_with(None);
    for factory in [json!({}), json!({"preview": preview()}), json!({"uiTest": ui_test()})] {
        assert_eq!(plan_with(Some(factory)), neither);
    }
    let lane = plan_with(Some(json!({"preview": preview(), "uiTest": ui_test()})));
    assert_excludes(&lane, SECRETS);
    assert_eq!(data(&lane, PLAN_INPUT), data(&neither, PLAN_INPUT));
    assert_includes(added(&lane, &neither), &["route (path only)", "data-testid"]);
}
