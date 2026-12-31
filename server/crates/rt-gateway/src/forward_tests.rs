use crate::forward::forward_body;

/// What is forwarded of a request for the model `m`; None when it is refused.
fn forwarded(request: impl AsRef<[u8]>) -> Option<String> {
    let body = forward_body(request.as_ref(), "m").ok()?;
    Some(String::from_utf8(body.to_vec()).unwrap())
}

#[test]
fn keeps_the_text_of_every_member_and_never_stores() {
    for (request, body) in [
        (r#"{"model":"m","input":[]}"#, r#"{"model":"m","input":[],"store":false}"#),
        // A member keeps its place, whatever its name.
        (
            r#" { "store" : true , "2":1,"model":"m","1":2,"input":[] } "#,
            r#"{"store":false,"2":1,"model":"m","1":2,"input":[]}"#,
        ),
        // Numbers and escapes keep their spelling.
        (
            r#"{"model":"m","temperature":1.0,"seed":12345678901234567890,"a":1e2,"b":-0,"c":1E400,"input":["\ud83d","\u00e9\/"]}"#,
            r#"{"model":"m","temperature":1.0,"seed":12345678901234567890,"a":1e2,"b":-0,"c":1E400,"input":["\ud83d","\u00e9\/"],"store":false}"#,
        ),
        // Of a repeated member the first place and the last value count.
        (r#"{"model":"x","input":1,"model":"m","input":[]}"#, r#"{"model":"m","input":[],"store":false}"#),
        (
            r#"{"model":"m","input":[],"background":false,"a\"\n":{}}"#,
            r#"{"model":"m","input":[],"background":false,"a\"\n":{},"store":false}"#,
        ),
    ] {
        assert_eq!(forwarded(request).as_deref(), Some(body), "{request}");
    }
}

#[test]
fn a_run_of_bytes_that_are_no_text_becomes_one_replacement_character() {
    let request = [b"{\"model\":\"m\",\"input\":[\"a\xFF\xFE\xE2\x82b\"]}".as_slice()].concat();
    assert_eq!(forwarded(request).unwrap(), "{\"model\":\"m\",\"input\":[\"a\u{FFFD}b\"],\"store\":false}");
}

#[test]
fn refuses_what_is_no_request_for_the_model() {
    let deep =
        |levels: usize| format!(r#"{{"model":"m","input":[{}1{}]}}"#, "[".repeat(levels), "]".repeat(levels));
    assert!(forwarded(deep(400)).is_some());
    for request in [
        "",
        "null",
        "[]",
        r#"{"model":"m","input":[]"#,
        r#"{"model":"m","input":[]}{}"#,
        r#"{"model":"m","input":[01]}"#,
        r#"{"input":[]}"#,
        r#"{"model":"other","input":[]}"#,
        r#"{"model":["m"],"input":[]}"#,
        r#"{"model":"m","model":"other","input":[]}"#,
        r#"{"model":"m"}"#,
        r#"{"model":"m","input":"text"}"#,
        r#"{"model":"m","input":{}}"#,
        r#"{"model":"m","input":[],"background":true}"#,
        r#"{"model":"m","input":[],"tools":{}}"#,
        r#"{"model":"m","input":[],"tools":["function"]}"#,
        r#"{"model":"m","input":[],"tools":[{"type":["function"]}]}"#,
        &deep(100_000),
    ] {
        assert_eq!(forwarded(request), None, "{request:.80}");
    }
}

#[test]
fn passes_items_without_tools_and_the_tools_of_the_client() {
    for members in [
        r#""input":[null,1,"text",[],{"type":"message"},{"tools":null}],"tools":null"#,
        r#""input":[{"tools":[]}],"tools":[{"type":"namespace","tools":null},{"type":"custom"},{"type":"function"}]"#,
        // A mode other than the literal `true` does not run in the background.
        r#""input":[],"background":"true""#,
    ] {
        assert!(forwarded(format!(r#"{{"model":"m",{members}}}"#)).is_some(), "{members}");
    }
}

#[test]
fn refuses_a_tool_whose_type_or_tools_are_stated_twice() {
    for members in [
        r#""input":[],"tools":[{"type":"web_search","type":"function"}]"#,
        // The same name, spelled with an escape.
        r#""input":[],"tools":[{"t\u0079pe":"web_search","type":"function"}]"#,
        r#""input":[],"tools":[{"type":"namespace","tools":[{"type":"mcp"}],"tools":[]}]"#,
        r#""input":[],"tools":[{"type":"namespace","tools":[{"type":"mcp","type":"custom"}]}]"#,
        r#""input":[{"tools":[{"type":"web_search"}],"tools":[]}]"#,
        r#""input":[{"tools":[{"type":"web_search","type":"function"}]}]"#,
    ] {
        assert_eq!(forwarded(format!(r#"{{"model":"m",{members}}}"#)), None, "{members}");
    }
}
