use jsjson::{JsStr, Value};
use work_domain::requests::request_statement;

use crate::support::{content, content_of, recorded, text};

/// The recorded cases whose text holds half a surrogate pair. A contract's text cannot hold one, so the statement has
/// U+FFFD in its place, which is what its digest always read.
const REPLACED: [&str; 1] = ["lone \u{FFFD}"];

#[test]
fn a_statement_is_the_file_an_analysis_cites_bound_to_its_exact_text() {
    let recording = recorded("typescript-requests.json");
    let cases = recording.as_array().expect("the recorded cases");
    assert!(!cases.is_empty());
    let mut replaced = Vec::new();
    for case in cases {
        let title = text(case.member("request").member("title"));
        let statement = request_statement(&title, &text(case.member("request").member("body")));
        assert_eq!(statement.mode, None);

        let mut expected = case.member("statement").clone();
        let cited = expected.as_object_mut().and_then(|file| file.get_mut("content")).expect("a content");
        if cited.as_js().is_some_and(JsStr::has_lone_surrogate) {
            *cited = Value::from(text(cited));
            replaced.push(title);
        }
        assert_eq!(content_of(&statement), content(&expected), "{}", case.member("request").to_json());
    }
    assert_eq!(replaced, REPLACED);
}
