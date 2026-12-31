use std::sync::LazyLock;

use cstore::FactoryGoal;
use definition_check::{Check, Status, adopted_content, check_definition};
use factory::LOOP_PATH;
use jsjson::Value;
use profile_domain::UNREADABLE_DEFINITION;

const PRODUCT_PATH: &str = "MILO.md";
const SECRET: &str = "정의에 비밀처럼 보이는 값이 있습니다.";

/// The least polling interval; the recordings were made when it was 10 seconds.
const POLL_FLOOR: f64 = 60_000.0;

/// How definition files were judged.
static RECORDED: LazyLock<Value> = LazyLock::new(|| {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/testdata/typescript-definition-check.json");
    #[expect(clippy::disallowed_methods, reason = "a test reads its recording")]
    let bytes = std::fs::read(path).expect(path);
    jsjson::parse_bytes(&bytes).expect(path)
});

fn cases(name: &str) -> &'static [Value] {
    let cases = RECORDED.member(name).as_array().unwrap_or_default();
    assert!(!cases.is_empty(), "no recorded {name}");
    cases
}

fn text(value: &Value) -> &str {
    value.as_js().and_then(|text| text.to_str()).unwrap_or_else(|| panic!("no text: {}", value.to_json()))
}

fn assert_as_recorded(check: &Check, recorded: &Value, case: &str) {
    let mut recorded = recorded.clone();
    let adjusted = recorded.as_object_mut().and_then(|check| check.get_mut("adjusted")?.as_array_mut());
    for entry in adjusted.into_iter().flatten().filter_map(Value::as_object_mut) {
        if *entry.member("key") == Value::from("polling.interval_ms") {
            let value = entry.number("value").expect("a number").max(POLL_FLOOR);
            entry.set("value", value);
        }
    }
    assert_eq!(jsjson::encode(check).unwrap(), recorded.to_json(), "{case}");
}

#[test]
fn both_definition_files_are_judged_as_recorded() {
    for case in cases("cases") {
        let (path, content) = (text(case.member("path")), text(case.member("text")));
        let check = check_definition(path, Some(content.as_bytes()));
        assert_as_recorded(&check, case.member("check"), text(case.member("label")));
    }
}

/// Another order could put a key header's end before its beginning.
#[test]
fn the_secret_check_reads_the_candidate_in_the_order_it_is_written_in() {
    let mut read = 0;
    for case in cases("cases").iter().filter(|case| !case.member("content").is_nullish()) {
        let goal = if text(case.member("path")) == LOOP_PATH { FactoryGoal::Factory } else { FactoryGoal::Product };
        let parsed = profile_domain::parse_definition(text(case.member("text")), goal).expect("a valid definition");
        let content = adopted_content(goal, &parsed.definition, &parsed.body);
        assert_eq!(Value::from(content.to_json()), *case.member("content"), "{}", text(case.member("label")));
        read += 1;
    }
    assert!(read > 0);
}

/// Every section written in an order of its own.
const SHUFFLED: &str = r#"---
metrics: { window_days: 3, tension: cost, goal: completion_rate }
tools: { zig: "1", bun: "2" }
hooks: { timeout_ms: 5000, before_remove: d, after_run: c, before_run: b, after_create: a }
uiTest:
  login:
    success: { route: /orders, kind: path }
    submit: { by: role, role: button, name: Sign in }
    password: { by: name, name: Password }
    username: { by: name, name: Email }
    route: /login
  accounts:
    zoe: { password: p, username: u }
    ann: { username: u, password: p }
  seedSeconds: 30
  seed: [node, seed.mjs]
preview: { readySeconds: 9, routes: [/login], port: 4100, command: [node, app.mjs] }
landing: { ciRetries: 1, enabled: true }
tracker:
  required_labels: [agent]
  terminal_states: [Closed]
  active_states: [Todo]
  states: { done: Closed, review: Review, started: Doing, ticketReviewed: Reviewed }
  writeBack: true
limits: { tokens: 50000000, activeMinutes: 60, rounds: 5 }
requiredCi: [build]
checks:
  - { timeoutMs: 60000, kind: test, command: [node, --test], name: unit }
agent: { max_retry_backoff_ms: 60000, max_turns: 5, max_concurrent_agents: 2 }
codex: { stall_timeout_ms: 60000 }
polling: { interval_ms: 60000 }
name: Orders
---
Work.
"#;

#[test]
fn every_section_is_read_in_the_schemas_order_whatever_the_order_of_its_file() {
    let adopted = |goal| {
        let parsed = profile_domain::parse_definition(SHUFFLED, goal).expect("a valid definition");
        adopted_content(goal, &parsed.definition, &parsed.body).to_json()
    };
    let product = r#"{"name":"Orders",
"checks":[{"name":"unit","command":["node","--test"],"kind":"test","timeoutMs":60000}],
"requiredCi":["build"],
"limits":{"rounds":5,"activeMinutes":60,"tokens":50000000},
"tracker":{"writeBack":true,"states":{"ticketReviewed":"Reviewed","started":"Doing","review":"Review","done":"Closed"},"active_states":["Todo"],"terminal_states":["Closed"],"required_labels":["agent"]},
"landing":{"enabled":true,"ciRetries":1},
"preview":{"command":["node","app.mjs"],"port":4100,"routes":["/login"],"readySeconds":9},
"uiTest":{"seed":["node","seed.mjs"],"seedSeconds":30,"accounts":{"zoe":{"password":"p","username":"u"},"ann":{"password":"p","username":"u"}},"login":{"route":"/login","username":{"by":"name","name":"Email"},"password":{"by":"name","name":"Password"},"submit":{"by":"role","name":"Sign in","role":"button"},"success":{"kind":"path","route":"/orders"}}},
"hooks":{"after_create":"a","before_run":"b","after_run":"c","before_remove":"d","timeout_ms":5000},
"tools":{"zig":"1","bun":"2"},
"metrics":{"goal":"completion_rate","tension":"cost","window_days":3},
"agent":{"max_turns":5,"max_retry_backoff_ms":60000},
"codex":{},
"body":"Work."}"#;
    assert_eq!(adopted(FactoryGoal::Product), product.replace('\n', ""));
    let factory = r#"{"name":"Orders",
"schedule":null,
"limits":{"rounds":5,"activeMs":3600000,"tokens":50000000},
"checks":[{"name":"unit","command":["node","--test"],"kind":"test","timeoutMs":60000}],
"agent":{"maxTurns":5,"retryBackoffMaxMs":60000},
"hooks":{"afterCreate":"a","beforeRun":"b","afterRun":"c","beforeRemove":"d","timeoutMs":5000},
"tools":{"zig":"1","bun":"2"},
"metrics":{"goal":"completion_rate","tension":"cost","windowDays":3},
"instructions":"Work.",
"source":{"path":".milo/factory/MILO.md","commit":"0000000000000000000000000000000000000000","digest":""},
"parentId":null}"#;
    assert_eq!(adopted(FactoryGoal::Factory), factory.replace('\n', ""));
}

#[test]
fn a_file_that_is_no_utf8_text_or_not_there_is_judged_as_the_snapshot_keeps_it() {
    for case in cases("files") {
        let bytes = case
            .member("bytes")
            .as_array()
            .map(|bytes| bytes.iter().map(|byte| byte.as_number().expect("a byte") as u8).collect::<Vec<u8>>());
        let check = check_definition(text(case.member("path")), bytes.as_deref());
        assert_as_recorded(&check, case.member("check"), text(case.member("label")));
    }
    let empty = check_definition(LOOP_PATH, Some(b""));
    assert_eq!((empty.status, empty.problems), (Status::Valid, Vec::new()));
    let binary = check_definition(PRODUCT_PATH, Some(b"-\0-"));
    assert_eq!((binary.status, binary.problems), (Status::Invalid, vec![UNREADABLE_DEFINITION.to_owned()]));
}

#[test]
fn a_file_over_the_snapshots_size_is_kept_as_no_text() {
    for case in cases("sizes") {
        let size = case.member("size").as_number().expect("a size") as usize;
        let check = check_definition(PRODUCT_PATH, Some("x".repeat(size).as_bytes()));
        assert_as_recorded(&check, case.member("check"), &format!("{size} bytes"));
    }
}

/// A product definition whose UI test account has this password.
fn ui_test_definition(password: &str) -> String {
    format!(
        "---
preview:
  command: [node, app.mjs]
  port: 4100
  routes: [/login]
uiTest:
  seed: [node, seed.mjs]
  accounts:
    member:
      username: member@example.test
      password: {password}
  login:
    route: /login
    username: {{ by: name, name: Email }}
    password: {{ by: name, name: Password }}
    submit: {{ by: role, role: button, name: Sign in }}
---
Work on {{{{ issue.title }}}}.
"
    )
}

/// The accounts of a UI test are local fixture values, judged like every other value the candidate holds.
#[test]
fn a_ui_test_account_shaped_like_a_credential_is_refused_and_a_local_one_passes() {
    let valid = check_definition(PRODUCT_PATH, Some(ui_test_definition("local-only-pass").as_bytes()));
    assert_eq!(valid.status, Status::Valid);
    assert!(valid.problems.is_empty() && valid.ignored.is_empty(), "{valid:?}");
    for password in ["sk-ant-local", "SK-LOCAL", "ghp_local", "'-----BEGIN RSA PRIVATE KEY-----'"] {
        let check = check_definition(PRODUCT_PATH, Some(ui_test_definition(password).as_bytes()));
        assert_eq!((check.status, check.problems), (Status::Invalid, vec![SECRET.to_owned()]), "{password}");
    }
}

#[test]
fn a_value_of_a_key_the_factory_loop_ignores_is_not_judged() {
    let check = check_definition(LOOP_PATH, Some(ui_test_definition("sk-ant-local").as_bytes()));
    assert_eq!(check.status, Status::Valid);
    assert!(check.ignored.contains(&"uiTest".to_owned()));
}
