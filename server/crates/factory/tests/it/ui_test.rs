//! The key of a UI test: the local accounts its seed makes, the seed command, and the administrator's sign-in.

use cruntime::{
    By, FactoryDefinition, FactoryDefinitionUiTest, FactoryDefinitionUiTestAccountsValue,
    FactoryDefinitionUiTestLogin, Nullable, UiAssert, UiAssertKind, UiTarget,
};
use cstore::{FactoryGoal, FactoryOperations, ProfileFactory};
use factory::definition_parts;
use jsjson::Object;

use crate::{parsed, parsed_for, refused};

const PREVIEW: &str = "preview:\n  command: [node, app/server.mjs]\n  port: 4100\n  routes: [/login]\n";

const SCHEDULE: &str = "schedule:\n  unit: day\n  time: '09:00'\n  timezone: UTC\n";

/// A UI test with every part.
const UI_TEST: &str = "uiTest:
  seed: [node, scripts/seed-ui-accounts.mjs]
  seedSeconds: 90
  accounts:
    member:
      username: member@example.test
      password: local-only-pass
  login:
    route: /login
    username: { by: name, name: Email }
    password: { by: testId, testId: password-field }
    submit: { by: role, role: button, name: Sign in }
    success: { kind: path, route: /dashboard }
";

fn front(parts: &[&str]) -> String {
    format!("---\n{}---\n", parts.concat())
}

/// A definition with a preview and a UI test of these parts, each indented under its key.
fn with_ui_test(parts: &[&str]) -> String {
    front(&[PREVIEW, "uiTest:\n", &parts.concat()])
}

fn account(name: &str, username: &str, password: &str) -> String {
    format!("    {name}:\n      username: {username}\n      password: {password}\n")
}

fn with_seed(words: &[&str]) -> String {
    with_ui_test(&["  seed: [", &words.join(", "), "]\n"])
}

fn with_accounts(accounts: &[String]) -> String {
    with_ui_test(&["  accounts:\n", &accounts.concat()])
}

fn login(route: &str, username: &str, success: &str) -> String {
    let rest = "    password: { by: name, name: Password }\n    submit: { by: name, name: Go }\n";
    with_ui_test(&["  login:\n", route, username, rest, success])
}

fn target(by: By) -> UiTarget {
    UiTarget { by, name: None, role: None, test_id: None }
}

#[test]
fn a_ui_test_is_read_with_every_part() {
    let parsed_definition = parsed(&front(&[PREVIEW, UI_TEST]));
    let member = FactoryDefinitionUiTestAccountsValue {
        password: "local-only-pass".into(),
        username: "member@example.test".into(),
    };
    let expected = FactoryDefinitionUiTest {
        accounts: Some([("member", member)].into_iter().collect()),
        login: Some(FactoryDefinitionUiTestLogin {
            password: UiTarget { test_id: Some("password-field".into()), ..target(By::TestId) },
            route: "/login".into(),
            submit: UiTarget { role: Some("button".into()), name: Some("Sign in".into()), ..target(By::Role) },
            success: Some(UiAssert {
                kind: UiAssertKind::Path,
                route: Some("/dashboard".into()),
                target: None,
                text: None,
            }),
            username: UiTarget { name: Some("Email".into()), ..target(By::Name) },
        }),
        seed: Some(vec!["node".into(), "scripts/seed-ui-accounts.mjs".into()]),
        seed_seconds: Some(90),
    };
    assert_eq!(parsed_definition.definition.ui_test, Nullable::Value(expected));
    assert!(parsed_definition.ignored.is_empty());
    let seed_only = parsed(&with_ui_test(&["  seed: [node, seed.mjs]\n"])).definition.ui_test;
    let expected = FactoryDefinitionUiTest {
        seed: Some(vec!["node".into(), "seed.mjs".into()]),
        ..FactoryDefinitionUiTest::default()
    };
    assert_eq!(seed_only, Nullable::Value(expected));
}

#[test]
fn a_ui_test_is_one_value_that_replaces_keeps_or_clears_the_inherited_one() {
    let definition = parsed(&front(&[PREVIEW, UI_TEST])).definition;
    // It is no operational setting: it travels with the adopted profile only.
    let (operations, settings) = definition_parts(&definition, &ProfileFactory::default());
    assert_eq!(operations, FactoryOperations::default());
    let recorded = jsjson::to_value(&definition.ui_test).expect("JSON");
    assert_eq!(jsjson::to_value(&settings.ui_test).expect("JSON").to_json(), recorded.to_json());
    let admin = Object::new().with("username", "admin").with("password", "admin-pass");
    let inherited =
        Object::new().with("seed", vec!["make", "seed"]).with("accounts", Object::new().with("admin", admin));
    let inherited = ProfileFactory {
        ui_test: Some(jsjson::from_value(inherited.into()).expect("a UI test")),
        ..ProfileFactory::default()
    };
    // An account that the declared UI test leaves out is gone.
    assert_eq!(definition_parts(&definition, &inherited).1.ui_test, settings.ui_test);
    assert_eq!(definition_parts(&FactoryDefinition::default(), &inherited).1, inherited);
    for empty in ["uiTest: {}\n", "uiTest: null\n", "uiTest:\n"] {
        let cleared = parsed(&front(&[empty])).definition;
        assert_eq!(cleared.ui_test, Nullable::Null, "{empty}");
        assert_eq!(definition_parts(&cleared, &inherited).1.ui_test, None, "{empty}");
    }
}

#[test]
fn a_ui_test_within_its_bounds_is_taken() {
    let accounts: Vec<_> = (0..5).map(|index| account(&format!("user-{index}"), "u", "p")).collect();
    let route = "    route: /sign-in?next=/orders\n";
    let username = "    username: { by: testId, testId: 'user:name' }\n";
    let element = "    success: { kind: visible, target: { by: role, role: heading, name: Orders } }\n";
    for text in [
        with_accounts(&accounts),
        // A name that only begins as a member of every JavaScript object does.
        with_accounts(&[account("constructors", "u", "p")]),
        with_accounts(&[account("member", &"a".repeat(200), "p")]),
        // 200 code points that are 400 UTF-16 code units.
        with_accounts(&[account("member", &"😀".repeat(200), "p")]),
        with_seed(&["w"; 100]),
        with_seed(&["node", &"w".repeat(4_000)]),
        with_ui_test(&["  seedSeconds: 1\n"]),
        with_ui_test(&["  seedSeconds: 300\n"]),
        login(route, username, ""),
        login(route, username, element),
        login(route, username, "    success: { kind: text, text: Welcome }\n"),
    ] {
        assert!(parsed(&text).definition.ui_test.is_value(), "{text}");
    }
}

#[test]
fn a_ui_test_outside_its_bounds_is_refused_with_a_problem_that_names_it() {
    let six: Vec<_> = (0..6).map(|index| account(&format!("user-{index}"), "u", "p")).collect();
    let (route, username) = ("    route: /login\n", "    username: { by: name, name: Email }\n");
    for (text, problem) in [
        (with_accounts(&six), "uiTest.accounts: at most 5 accounts"),
        (with_accounts(&[account("Member", "u", "p")]), "uiTest.accounts.Member"),
        (with_accounts(&[account("constructor", "u", "p")]), "uiTest.accounts.constructor"),
        (with_accounts(&[account("'1st'", "u", "p")]), "uiTest.accounts.1st"),
        (with_ui_test(&["  seedSeconds: 0\n"]), "uiTest.seedSeconds"),
        (with_ui_test(&["  seedSeconds: 301\n"]), "uiTest.seedSeconds"),
        (with_ui_test(&["  seedSeconds: 1.5\n"]), "uiTest.seedSeconds"),
        (with_seed(&[]), "uiTest.seed"),
        (with_seed(&["w"; 101]), "uiTest.seed"),
        (with_seed(&["node", "''"]), "uiTest.seed.1"),
        (with_seed(&["node", &"w".repeat(4_001)]), "uiTest.seed.1"),
        (
            with_accounts(&[account("member", "u", r#""pass\aword""#)]),
            "uiTest.accounts.member.password: a value holds no control characters",
        ),
        (with_accounts(&[account("member", "''", "p")]), "uiTest.accounts.member.username"),
        (with_accounts(&[account("member", &"a".repeat(201), "p")]), "uiTest.accounts.member.username"),
        (with_accounts(&[account("member", &"😀".repeat(201), "p")]), "uiTest.accounts.member.username"),
        (with_accounts(&["    member:\n      username: u\n".to_owned()]), "uiTest.accounts.member.password"),
        (login(route, "    username: { by: css, css: '#email' }\n", ""), "uiTest.login.username.by"),
        (login("    route: 'http://evil.test/login'\n", username, ""), "uiTest.login.route"),
        (login("", username, ""), "uiTest.login.route"),
        (
            login(route, "    username: { by: role, role: Text-Box, name: Email }\n", ""),
            "uiTest.login.username.role",
        ),
        (login(route, username, "    success: { kind: title, text: Home }\n"), "uiTest.login.success.kind"),
        (front(&[PREVIEW, "uiTest: [seed]\n"]), "uiTest"),
    ] {
        let problems = refused(&text).join(" | ");
        assert!(problems.contains(problem), "{problems} do not name {problem}");
    }
}

#[test]
fn a_ui_test_with_an_unknown_key_is_kept() {
    let member = account("member", "u", "p") + "      role: owner\n";
    let parsed = parsed(&with_ui_test(&["  accounts:\n", &member, "  retries: 2\n"]));
    assert_eq!(parsed.ignored, ["uiTest.accounts.member.role", "uiTest.retries"]);
    let member = FactoryDefinitionUiTestAccountsValue { password: "p".into(), username: "u".into() };
    let accounts = parsed.definition.ui_test.into_option().and_then(|ui_test| ui_test.accounts);
    assert_eq!(accounts, Some([("member", member)].into_iter().collect()));
}

#[test]
fn the_loop_that_improves_the_factory_ignores_a_ui_test() {
    let improvement = parsed_for(FactoryGoal::Factory, &front(&[SCHEDULE, UI_TEST]));
    assert!(improvement.definition.ui_test.is_absent());
    assert_eq!(improvement.ignored, ["uiTest"]);
    // Its values are not judged then.
    parsed_for(FactoryGoal::Factory, &front(&[SCHEDULE, "uiTest:\n  seedSeconds: 0\n"]));
}
