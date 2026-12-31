//! The recorded run rules (`typescript-runs.json`) hold the runner input projections among other rules: each an input
//! and what of it the runner is sent.

use std::sync::LazyLock;

use jsjson::{Object, Value, parse};
use ports::{contract_check, contract_discard_hook, contract_review, contract_runtime_input, contract_work};

static RECORDED: LazyLock<Value> =
    LazyLock::new(|| parse(include_str!("../../testdata/typescript-runs.json")).unwrap());

fn object(value: &Value) -> Object {
    value.as_object().unwrap().clone()
}

/// The object a JSON text is.
fn read(text: &str) -> Object {
    object(&parse(text).unwrap())
}

/// One recorded projection: its input and the text of its output.
fn recorded(item: &Value) -> (Object, String) {
    let text = |name| item.member(name).as_js().unwrap().to_str().unwrap().to_owned();
    (read(&text("input")), text("output"))
}

fn works() -> impl Iterator<Item = (String, Object, String)> {
    RECORDED.member("works").as_object().unwrap().iter().map(|(name, item)| {
        let (input, output) = recorded(item);
        (name.lossy().into_owned(), input, output)
    })
}

/// The projection drops at every depth what the contract does not define and changes no value: a commit the contract
/// refuses stays. It keeps every declared language tool, and a change run's phase, plan, feedback and probes but none
/// of its plan records. Values of another kind than the contract's stay.
#[test]
fn work_keeps_only_what_the_contract_defines() {
    assert_eq!(works().count(), 7);
    for (name, input, output) in works() {
        if name == "conforming" {
            assert_eq!(input.to_json(), output, "a conforming input is recorded as changed");
        }
        assert_eq!(contract_work(input).to_json(), output, "{name}");
    }
    let (_, _, invalid) = works().find(|(name, ..)| name == "invalid").unwrap();
    assert!(invalid.contains(r#""sourceSha":"not-a-commit""#));
}

/// Nothing is added to a task but its scope, which stays last, and a member another kind of input defines goes.
#[test]
fn a_review_or_check_task_keeps_its_scope_for_the_runners_own_checks() {
    let tasks = RECORDED.member("tasks").as_array().unwrap();
    assert_eq!(tasks.len(), 3);
    for item in tasks {
        let (input, output) = recorded(item);
        let sent = if *item.member("kind").as_js().unwrap() == "check" {
            contract_check(input)
        } else {
            contract_review(input)
        };
        assert_eq!(sent.to_json(), output);
    }
}

#[test]
fn an_input_is_sent_by_its_kind() {
    let unknown = read(r#"{"kind":"probe","extra":1}"#);
    assert_eq!(contract_runtime_input(unknown.clone()), unknown);
    let perform = read(r#"{"kind":"perform","work":{"remainingMs":1,"control":true},"extra":1,"snapshot":{}}"#);
    assert_eq!(contract_runtime_input(perform).to_json(), r#"{"kind":"perform","work":{"remainingMs":1}}"#);
    let hook = read(r#"{"script":"true","timeoutMs":1000,"control":true,"tools":{"node":"26"}}"#);
    assert_eq!(
        contract_discard_hook(hook).to_json(),
        r#"{"script":"true","timeoutMs":1000,"tools":{"node":"26"}}"#
    );
}

/// The kinds of the contract's document are the ones an input is sent by, each with its own members.
#[test]
fn every_kind_of_input_keeps_the_members_the_contract_gives_it() {
    let document = parse(include_str!("../../../cruntime/schema/runtimeInput.json")).unwrap();
    let kinds = document.member("oneOf").as_array().unwrap();
    assert_eq!(kinds.len(), 3);
    let members = |kind: &Value| object(kind.member("properties"));
    let of_every_kind: Object = kinds
        .iter()
        .flat_map(|kind| members(kind).keys().map(|name| (name.to_owned(), 1.0)).collect::<Vec<_>>())
        .collect();
    for kind in kinds {
        let members = members(kind);
        let input = of_every_kind.clone().with("kind", members.member("kind").member("const").clone());
        let mut sent: Vec<_> = contract_runtime_input(input).keys().map(ToOwned::to_owned).collect();
        let mut defined: Vec<_> = members.keys().map(ToOwned::to_owned).collect();
        sent.sort();
        defined.sort();
        assert_eq!(sent, defined);
    }
}

/// The object with a member right after the member `after`, or first when it has no such member.
fn with_after(object: &Object, after: &str, name: &str, value: impl Into<Value>) -> Object {
    let mut members: Vec<(_, _)> = object.iter().map(|(name, value)| (name.to_owned(), value.clone())).collect();
    let place = members.iter().position(|(name, _)| *name == after).map_or(0, |place| place + 1);
    members.insert(place, (name.into(), value.into()));
    members.into_iter().collect()
}

const UI_TEST: &str = r#"{"seed":["node","scripts/seed.mjs"],
    "accounts":{"member":{"username":"member@example.test","password":"local-only-pass"}},
    "login":{"route":"/login","username":{"by":"name","name":"Email"},"password":{"by":"name","name":"Password"},
        "submit":{"by":"role","role":"button","name":"Sign in"}}}"#;
const UI_TESTS: &str =
    r#"[{"scenarioId":"s1","account":"member","steps":[{"action":"goto","route":"/dashboard"}]}]"#;

/// A recorded work input with a run's fixed UI tests after its snapshot and its profile's UI test among the factory
/// settings; None when its profile has none.
fn with_ui_tests(input: &Object) -> Option<Object> {
    let mut with = with_after(input, "snapshot", "evaluationUiTests", parse(UI_TESTS).unwrap());
    let profile = with.object_mut("run")?.object_mut("profile")?;
    let factory = profile.object("factory")?;
    let first = factory.keys().next()?.to_str()?.to_owned();
    let factory = with_after(factory, &first, "uiTest", read(UI_TEST));
    profile.set("factory", factory);
    Some(with)
}

/// The runner is sent every member the contract defines: a profile's UI test, a run's fixed UI tests and each check's
/// kind stay in their place.
#[test]
fn every_member_the_contract_defines_is_sent_in_its_place() {
    let mut profiled = 0;
    for (name, input, _) in works() {
        let Some(with) = with_ui_tests(&input) else { continue };
        profiled += 1;
        assert_eq!(contract_work(with), with_ui_tests(&contract_work(input)).unwrap(), "{name}");
    }
    assert!(profiled > 0, "no recorded input holds a profile's factory settings");

    let work = |ui_test: Object, extra: &str| {
        let factory = read(r#"{"preview":{"command":["node","app.mjs"],"port":4100,"routes":["/"]}}"#)
            .with("uiTest", ui_test)
            .with("tools", read(r#"{"node":"26"}"#));
        let profile = Object::new().with("name", "p").with("factory", factory);
        let mut work = Object::new()
            .with("run", Object::new().with("profile", profile))
            .with("evaluationUiTests", parse(UI_TESTS).unwrap())
            .with("phase", "evaluate");
        if !extra.is_empty() {
            work.set(extra, "not sent");
        }
        work
    };
    let undefined = work(read(UI_TEST).with("internal", "not sent"), "internal");
    assert_eq!(contract_work(undefined), work(read(UI_TEST), ""));

    let checks = r#""checks":[{"name":"unit","command":["npm","test"],"kind":"lint"}]"#;
    let check = read(
        r#"{"checks":[{"name":"unit","command":["npm","test"],"kind":"lint","internal":"x"}],"scope":"kept last"}"#,
    );
    assert_eq!(contract_check(check).to_json(), format!(r#"{{{checks},"scope":"kept last"}}"#));
    let input = format!(r#"{{"kind":"check",{checks}}}"#);
    assert_eq!(contract_runtime_input(read(&input)).to_json(), input);
}
