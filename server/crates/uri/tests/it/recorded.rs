//! Texts with what each is as a URL, a request target, a reference, a query and a percent-encoded text, recorded from
//! the parser the server's stored URLs were read with.

use jsjson::{Object, Value};
use uri::{Query, Url};

#[test]
fn reads_and_writes_the_recorded_texts() {
    let lines = include_str!("../../testdata/recorded.jsonl").lines();
    let mut count = 0;
    for line in lines {
        let case = jsjson::parse(line).unwrap();
        let case = case.as_object().unwrap();
        assert_eq!(differences(case), Vec::<String>::new(), "{}", case.text("in"));
        count += 1;
    }
    assert!(count > 300);
}

/// What this crate answers differently from the recording.
pub fn differences(case: &Object) -> Vec<String> {
    let text = case.text("in");
    let mut found = Vec::new();
    let mut check = |name: &str, same: bool| {
        if !same {
            found.push(name.to_owned());
        }
    };
    let url = uri::parse(&text);
    check("parse", url.is_ok() != case.member("parse").is_null());
    if let (Ok(url), Some(expected)) = (&url, case.object("parse")) {
        compare(url, expected, &mut check);
    }
    let target = uri::parse_request_uri(&text);
    check("request", target.is_ok() != case.member("request").is_null());
    if let (Ok(url), Some(expected)) = (&target, case.object("request")) {
        compare(url, expected, &mut check);
    }
    if let (Ok(url), Some(expected)) = (&url, case.object("resolved")) {
        match uri::parse(&case.text("base")) {
            Ok(base) => compare(&base.resolve_reference(url), expected, &mut check),
            Err(_) => check("base", false),
        }
    }
    check("pathUnescape", is_unescaped(case.member("pathUnescape"), uri::path_unescape(&text).ok()));
    check("queryUnescape", is_unescaped(case.member("queryUnescape"), uri::query_unescape(&text).ok()));
    check("pathEscape", case.text("pathEscape") == uri::path_escape(&text));
    check("queryEscape", case.text("queryEscape") == uri::query_escape(&text));
    let query = uri::parse_query(&text);
    check("parseQuery", query.is_ok() == case.array("parseQuery").is_some());
    if let (Ok(query), Some(expected)) = (&query, case.array("parseQuery")) {
        check("parseQuery", has_settings(query, expected));
        if let Some(encoded) = case.string("encode") {
            check("encode", *encoded == *query.encode());
        }
    }
    found
}

fn compare(url: &Url, expected: &Object, check: &mut impl FnMut(&str, bool)) {
    check("scheme", expected.text("scheme") == url.scheme());
    check("opaque", expected.text("opaque") == url.opaque());
    check("host", is(expected.member("host"), &url.host()));
    check("hostname", is(expected.member("hostname"), &url.hostname()));
    check("port", expected.text("port") == url.port());
    check("path", is(expected.member("path"), &url.path()));
    check("escapedPath", expected.text("escapedPath") == url.escaped_path());
    check("fragment", is(expected.member("fragment"), &url.fragment()));
    check("query", expected.text("query") == url.raw_query());
    check("settings", has_settings(&url.query(), expected.array("settings").unwrap_or_default()));
    check("text", expected.text("text") == url.to_string());
    check("requestUri", expected.text("requestUri") == url.request_uri());
    let same_user = match (url.user(), expected.array("user")) {
        (None, None) => true,
        (Some(user), Some([name])) => is(name, &user.name()) && user.password().is_none(),
        (Some(user), Some([name, password])) => {
            is(name, &user.name()) && user.password().is_some_and(|actual| is(password, &actual))
        }
        _ => false,
    };
    check("user", same_user);
}

/// A recorded null stands for bytes that are no text, of which this crate shows U+FFFD.
fn is(expected: &Value, actual: &str) -> bool {
    match expected {
        Value::Null => actual.contains('\u{FFFD}'),
        expected => expected.as_js().is_some_and(|expected| *expected == *actual),
    }
}

/// A recorded false stands for a refusal.
fn is_unescaped(expected: &Value, actual: Option<String>) -> bool {
    match (expected, actual) {
        (Value::Bool(false), actual) => actual.is_none(),
        (expected, Some(actual)) => is(expected, &actual),
        (_, None) => false,
    }
}

fn has_settings(query: &Query, expected: &[Value]) -> bool {
    // A name that is no text stands elsewhere in the order once it is shown.
    if expected.iter().any(|setting| setting.as_array().is_some_and(|pair| pair[0].is_null())) {
        return query.iter().count() == expected.len();
    }
    let settings: Vec<(&str, &str)> = query.iter().collect();
    settings.len() == expected.len()
        && settings.iter().zip(expected).all(|((name, value), expected)| {
            expected.as_array().is_some_and(|pair| is(&pair[0], name) && is(&pair[1], value))
        })
}
