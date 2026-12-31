use jsjson::{Object, Value};

use crate::data::line;

#[test]
fn data_is_written_as_javascript_writes_it() {
    let object = Object::new()
        .with("text", "<b>&</b> \u{2028} \u{2029} \\u2028 \"quoted\" \u{1}")
        .with("number", 1e21)
        .with("small", 1e-7)
        .with("none", Value::Null)
        .with("left out", Value::Undefined);
    let want = concat!(
        r#"{"text":"<b>&</b> "#,
        "\u{2028} \u{2029}",
        r#" \\u2028 \"quoted\" \u0001","number":1e+21,"small":1e-7,"none":null}"#
    );
    assert_eq!(line(object).unwrap(), want);
}
