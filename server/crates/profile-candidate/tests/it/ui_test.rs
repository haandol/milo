use jsjson::Object;
use profile_candidate::{CandidateIssue, UI_TEST_WITHOUT_PREVIEW, parse_candidate};

use crate::input;

const PREVIEW: &str = r#""preview":{"command":["node","app.mjs"],"port":4100,"routes":["/login"]}"#;
const UI_TEST: &str = r##"{"seed":["node","seed.mjs"],"seedSeconds":60,"accounts":{"member":{"username":"m@example.test","password":"local"}},"login":{"route":"/login","username":{"by":"name","name":"Email"},"password":{"by":"testId","testId":"pw"},"submit":{"by":"role","role":"button","name":"Sign in"},"success":{"kind":"path","route":"/orders"}}}"##;

/// Judges the recorded factory candidate with these factory settings.
fn judged(settings: &str) -> Result<Object, Vec<CandidateIssue>> {
    let mut candidate = input("the factory candidate shape").clone();
    let settings = jsjson::parse(format!("{{{settings}}}")).unwrap();
    candidate.as_object_mut().unwrap().set("factory", settings);
    parse_candidate(&candidate)
}

#[test]
fn a_ui_test_needs_the_preview_that_starts_its_app() {
    let issue = CandidateIssue { path: "factory.uiTest".into(), message: UI_TEST_WITHOUT_PREVIEW.into() };
    assert_eq!(judged(&format!(r#""uiTest":{UI_TEST}"#)), Err(vec![issue]));
    let candidate = judged(&format!(r#""uiTest":{UI_TEST},{PREVIEW}"#)).unwrap();
    assert_eq!(candidate.member("factory").to_json(), format!(r#"{{{PREVIEW},"uiTest":{UI_TEST}}}"#));
    assert!(judged(PREVIEW).is_ok());
}

#[test]
fn the_preview_is_not_asked_for_beside_a_list_too_long_to_judge() {
    let states = vec![r#""s""#; 51].join(",");
    let issues = judged(&format!(r#""tracker":{{"activeStates":[{states}]}},"uiTest":{UI_TEST}"#)).unwrap_err();
    let paths: Vec<_> = issues.iter().map(|issue| issue.path.as_str()).collect();
    assert_eq!(paths, ["factory.tracker.activeStates"]);
}

#[test]
fn a_ui_test_is_held_to_the_bounds_of_a_definition() {
    let accounts = |names: &[&str]| {
        let account = |name: &&str| format!(r#""{name}":{{"username":"u","password":"p"}}"#);
        format!(r#""uiTest":{{"accounts":{{{}}}}}"#, names.iter().map(account).collect::<Vec<_>>().join(","))
    };
    let cases = [
        ("six accounts", accounts(&["a", "b", "c", "d", "e", "f"]), "factory.uiTest.accounts"),
        ("an account named constructor", accounts(&["constructor"]), "factory.uiTest.accounts.constructor"),
        ("an account name with a capital", accounts(&["Member"]), "factory.uiTest.accounts.Member"),
        (
            "a password with a control character",
            r#""uiTest":{"accounts":{"m":{"username":"u","password":"a\u0007b"}}}"#.into(),
            "factory.uiTest.accounts.m.password",
        ),
        ("a seed time over five minutes", r#""uiTest":{"seedSeconds":301}"#.into(), "factory.uiTest.seedSeconds"),
        (
            "a sign-in target by markup",
            r##""uiTest":{"login":{"route":"/login","username":{"by":"css","css":"#e"},"password":{"by":"name","name":"P"},"submit":{"by":"name","name":"Go"}}}"##.into(),
            "factory.uiTest.login.username.by",
        ),
        (
            "a sign-in route with a host",
            r#""uiTest":{"login":{"route":"http://evil.test/","username":{"by":"name","name":"E"},"password":{"by":"name","name":"P"},"submit":{"by":"name","name":"Go"}}}"#.into(),
            "factory.uiTest.login.route",
        ),
        ("an unknown key", r#""uiTest":{"retries":1}"#.into(), "factory.uiTest"),
    ];
    for (label, ui_test, path) in cases {
        let issues = judged(&format!("{PREVIEW},{ui_test}")).expect_err(label);
        assert!(issues.iter().any(|issue| issue.path == path), "{label}: {issues:?}");
    }
    let five = accounts(&["a", "b", "c", "d", "constructors"]);
    assert!(judged(&format!("{PREVIEW},{five}")).is_ok());
}
