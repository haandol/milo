use domain::{Code, Failure};

use crate::body::{Members, identity, is_json, with_revision};

#[test]
fn a_set_revision_leaves_every_other_byte_as_given() {
    for (body, expected) in [
        // A revision it has keeps its place.
        (
            r#"{"id":"a","revision":0,"projectId":"p","name":"<x>& "}"#,
            r#"{"id":"a","revision":7,"projectId":"p","name":"<x>& "}"#,
        ),
        // A missing one is added last.
        (
            r#"{"id":"a","projectId":"p","nested":{"revision":1}}"#,
            r#"{"id":"a","projectId":"p","nested":{"revision":1},"revision":7}"#,
        ),
        (
            "{\n  \"id\": \"a\",\n  \"projectId\": \"p\"\n}",
            "{\n  \"id\": \"a\",\n  \"projectId\": \"p\",\"revision\":7\n}",
        ),
        ("{}", r#"{"revision":7}"#),
        (" { } ", r#" { "revision":7} "#),
        // An escaped key is the same key.
        (r#"{"revi\u0073ion":3,"id":"a"}"#, r#"{"revi\u0073ion":7,"id":"a"}"#),
        // Each of a repeated one is set.
        (r#"{"revision":3,"id":"a","revision":"x"}"#, r#"{"revision":7,"id":"a","revision":7}"#),
    ] {
        let set = with_revision(body.as_bytes(), 7).expect(body);
        assert_eq!(String::from_utf8(set).unwrap(), expected);
    }
}

#[test]
fn a_revision_is_set_only_in_one_json_object() {
    for body in ["", "[]", r#""x""#, r#"{"id":}"#, r#"{"id":"a"} x"#, r#"{"id":"a",}"#, r#"{"id":"a""#, "{id:1}"] {
        let refused = with_revision(body.as_bytes(), 1).expect_err(body);
        assert!(refused.is(&Failure { code: Code::InvalidInput }), "{body}: {refused:?}");
    }
}

#[test]
fn the_identity_is_the_last_id_and_project_of_the_body() {
    let last = identity(br#"{"id":"first","projectId":"p","id":"last"}"#).unwrap();
    assert_eq!(last, ("last".to_owned(), "p".to_owned()));
    for body in [r#"{"id":"a"}"#, r#"{"id":1,"projectId":"p"}"#, r#"{"projectId":"p"}"#] {
        let refused = identity(body.as_bytes()).expect_err(body);
        assert!(refused.is(&Failure { code: Code::InvalidInput }), "{body}: {refused:?}");
    }
}

#[test]
fn a_member_is_truthy_as_javascript_judges_it() {
    for (body, expected) in [
        (r#"{"enabled":true}"#, true),
        (r#"{"enabled":false}"#, false),
        (r#"{"enabled":null}"#, false),
        ("{}", false),
        (r#"{"enabled":0}"#, false),
        (r#"{"enabled":-0.0}"#, false),
        (r#"{"enabled":1}"#, true),
        (r#"{"enabled":""}"#, false),
        (r#"{"enabled":"no"}"#, true),
        (r#"{"enabled":{}}"#, true),
        (r#"{"enabled":[]}"#, true),
    ] {
        assert_eq!(Members::of(body.as_bytes()).unwrap().truthy("enabled"), expected, "{body}");
    }
}

#[test]
fn a_text_is_json_when_it_is_one_value_that_nests_ten_thousand_deep_at_most() {
    let nested = |depth: usize| ["[".repeat(depth), "]".repeat(depth)].concat();
    let object = |depth: usize| [r#"{"a":"#.repeat(depth), "1".to_owned(), "}".repeat(depth)].concat();
    for text in [
        " 1 ",
        "-0.5e+10",
        r#""\u00e9\n""#,
        "[1, [], {}, null, true, false]",
        r#"{"a" : {"b":[{"c":-1}]} , "d":""}"#,
        &nested(10_000),
        &object(10_000),
    ] {
        assert!(is_json(text.as_bytes()), "{:.40}", text);
    }
    for text in [
        "",
        " ",
        "01",
        "1.",
        ".5",
        "+1",
        "1e",
        "-",
        "nul",
        "truex",
        "'a'",
        r#""\x""#,
        r#""\u12g4""#,
        "\"\n\"",
        r#"""#,
        "[1,]",
        "[,1]",
        "[1 2]",
        "[",
        "{\"a\"}",
        "{\"a\":1,}",
        "{1:2}",
        "[}",
        "{\"a\":1]",
        "1 1",
        "[]]",
        &nested(10_001),
        &object(10_001),
    ] {
        assert!(!is_json(text.as_bytes()), "{:.40}", text);
    }
    assert!(Members::of(object(10_000).as_bytes()).is_some());
    assert!(Members::of(object(10_001).as_bytes()).is_none());
}
