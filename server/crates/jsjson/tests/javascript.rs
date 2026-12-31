//! `testdata/javascript.json` holds what Node.js 26 answers: `JSON.stringify(JSON.parse(text))` for each valid
//! text, the texts `JSON.parse` refuses, and `JSON.stringify(n)` for numbers.

use jsjson::{
    JsString, MAX_DEPTH, Object, Raw, Value, arr, decode_utf8, format_number, from_utf16, is_space, obj, parse,
    parse_bytes, quoted_length, stringify, stringify_string,
};
use serde::{Deserialize, Serialize};

fn vectors() -> Object {
    let Ok(Value::Object(vectors)) = parse_bytes(include_bytes!("../testdata/javascript.json")) else {
        panic!("the vectors are an object")
    };
    vectors
}

fn pairs(vectors: &Object, key: &str) -> Vec<(Value, JsString)> {
    vectors
        .array(key)
        .unwrap()
        .iter()
        .map(|pair| {
            let pair = pair.as_array().unwrap();
            (pair[0].clone(), pair[1].as_js().unwrap().to_owned())
        })
        .collect()
}

#[test]
fn parses_and_writes_as_javascript() {
    let vectors = vectors();
    for (text, want) in pairs(&vectors, "valid") {
        let parsed = parse(text.as_js().unwrap()).unwrap_or_else(|_| panic!("parse {text:?}"));
        assert_eq!(want, stringify(&parsed).unwrap(), "{text:?}");
    }
    for text in vectors.array("invalid").unwrap() {
        assert!(parse(text.as_js().unwrap()).is_err(), "{text:?} is a text JSON.parse refuses");
    }
    for (number, want) in pairs(&vectors, "numbers") {
        assert_eq!(want, format_number(number.as_number().unwrap()));
    }
}

#[test]
fn writing_keeps_the_built_order_and_leaves_undefined_out() {
    let mut value = obj! {
        "id" => "u", "projectId" => "installation", "revision" => 0, "skipped" => Value::Undefined,
        "name" => "<b>&", "list" => arr![Value::Undefined, 3_i64, vec!["a"]],
        "raw" => Raw::from(r#"{"z":1, "a":"é"}"#),
    };
    value.set("revision", 2);
    let want = r#"{"id":"u","projectId":"installation","revision":2,"name":"<b>&","list":[null,3,["a"]],"raw":{"z":1,"a":"é"}}"#;
    assert_eq!(value.to_json(), want);
    assert!(stringify(&Value::Undefined).is_err(), "a top-level undefined has no JSON");
}

#[test]
fn nesting_cannot_exhaust_the_stack() {
    let nested = |depth: usize| "[".repeat(depth) + &"]".repeat(depth);
    assert!(parse(nested(1_000_000)).is_err());
    let deepest = parse(nested(MAX_DEPTH)).unwrap();
    assert_eq!(deepest.to_json(), nested(MAX_DEPTH));
}

#[test]
fn text_is_javascripts() {
    let lone = from_utf16(&[u16::from(b'a'), 0xD800, u16::from(b'b')]);
    assert_eq!((lone.length(), lone.has_lone_surrogate()), (3, true));
    assert_eq!(lone.well_formed(), "a\u{fffd}b");
    assert_eq!(lone.lossy(), "a\u{fffd}\u{fffd}\u{fffd}b");
    assert_eq!(JsString::from("😀é").length(), 3);
    // The WHATWG decoder replaces each maximal invalid subsequence once (Buffer#toString).
    for (bytes, want) in [
        (&b"\xE2\x82A"[..], "\u{fffd}A"),
        (b"\xF0\x9F\x98", "\u{fffd}"),
        (b"\xC0\x80", "\u{fffd}\u{fffd}"),
        (b"\xED\xA0\x80", "\u{fffd}\u{fffd}\u{fffd}"),
        (b"a\xFFb\xF4\x90\x80", "a\u{fffd}b\u{fffd}\u{fffd}\u{fffd}"),
    ] {
        assert_eq!(decode_utf8(bytes), want);
    }
    assert_eq!(JsString::from(" \u{feff} x \u{3000}\t").trim(), "x");
    assert_eq!(JsString::from("\u{200b}").trim(), "\u{200b}");
    assert_eq!(JsString::from(" \u{3000}x ").trim_start(), "x ");
    assert_eq!(JsString::from(" x \u{3000}\u{feff}").trim_end(), " x");
    let mut ended = from_utf16(&[u16::from(b'x'), 0xD800]);
    ended.push_str(" ");
    assert_eq!(ended.trim_end().to_utf16(), [u16::from(b'x'), 0xD800]);
}

#[test]
fn an_object_keeps_javascripts_property_order() {
    let object = obj! { "b" => 1, "10" => 2, "a" => 3, "2" => 4 };
    assert_eq!(object.keys().map(ToString::to_string).collect::<Vec<_>>(), ["2", "10", "b", "a"]);
    let mut copy = object.clone();
    copy.set("b", 9);
    copy.delete("a");
    copy.delete("2");
    copy.set("3", 5);
    assert_eq!(copy.to_json(), r#"{"3":5,"10":2,"b":9}"#);
    assert_eq!(object.to_json(), r#"{"2":4,"10":2,"b":1,"a":3}"#);
    for (value, truthy) in [
        (Value::from("x"), true),
        ("".into(), false),
        (0.0.into(), false),
        (Object::new().into(), true),
        (Value::Null, false),
    ] {
        assert_eq!(value.truthy(), truthy, "{value:?}");
    }
}

/// ECMAScript's WhiteSpace and LineTerminator code points, the set `String#trim` removes and `\s` matches; U+0085
/// and U+180E are not in it.
#[test]
fn space_is_the_ecmascript_set() {
    let set: Vec<u32> = "\t\n\u{b}\u{c}\r \u{a0}\u{1680}\u{2028}\u{2029}\u{202f}\u{205f}\u{3000}\u{feff}"
        .chars()
        .map(u32::from)
        .chain(0x2000..=0x200A)
        .collect();
    for point in 0..=0x10FFFF {
        assert_eq!(is_space(point), set.contains(&point), "{point:#x}");
    }
}

#[test]
fn every_code_point_survives_the_encoding() {
    for point in 0..=0x10FFFF {
        let mut text = JsString::from("a");
        text.push_code_point(point);
        assert_eq!(text.code_points().collect::<Vec<_>>(), [u32::from(b'a'), point]);
        assert_eq!(JsString::from_wtf8(text.as_bytes()), text);
    }
    for bytes in [&b"\xff"[..], b"\xed\xa0", b"\xc0\x80", b"\xf4\x90\x80\x80"] {
        assert_eq!(JsString::from_wtf8(bytes).code_points().collect::<Vec<_>>(), vec![0xFFFD; bytes.len()]);
    }
    let mixed = JsString::from_wtf8(b"a\xed\xa0\x80\xf0\x9f\x98\x80\xff");
    assert_eq!((mixed.decoded_length(), mixed.length()), (7, 5));
}

/// `Array.from(s).length`: a pair once, a lone surrogate once, and a high and a low surrogate held apart once,
/// since joined in JavaScript they are a pair.
#[test]
fn code_points_count_as_javascript() {
    let (high, low) = (from_utf16(&[0xD83D]), from_utf16(&[0xDE00]));
    let joined = |parts: &[&JsString]| {
        let mut text = JsString::new();
        parts.iter().for_each(|part| text.push_str(*part));
        text
    };
    for (text, want) in [
        (JsString::new(), 0),
        ("a😀é".into(), 3),
        (joined(&[&"a".into(), &high]), 2),
        (joined(&[&low, &high]), 2),
        (joined(&[&high, &low]), 1),
    ] {
        assert_eq!(text.code_point_count(), want, "{text:?}");
    }
}

#[test]
fn the_quoted_length_is_the_length_of_the_quoted_text() {
    let mut texts: Vec<JsString> =
        ["", "plain", "\"\\\u{8}\u{c}\n\r\t", "\0\u{1}\u{1f}\u{7f}", "한글 ✓ 😀"].map(JsString::from).to_vec();
    texts.push(JsString::from_wtf8(b"\xff\xfe broken"));
    texts.push(JsString::from_wtf8(b"\xed\xa0\x80 lone"));
    texts.extend(pairs(&vectors(), "valid").iter().map(|(text, _)| text.as_js().unwrap().to_owned()));
    for text in texts {
        assert_eq!(quoted_length(&text), stringify_string(&text).len(), "{text:?}");
    }
}

#[test]
fn raw_text_is_written_as_javascript_writes_its_value() {
    let long = "x".repeat(600);
    let stored = format!(r#"{{"id":"a","body":"{long}","n":1}}"#);
    let spaced = format!(r#"{{ "id": "a", "body": "{long}", "n": 1.0 }}"#);
    for _ in 0..2 {
        for text in [&stored, &spaced] {
            let written = stringify(&arr![Raw::from(text.as_str())]).unwrap();
            assert_eq!(written, format!("[{stored}]"));
        }
    }
    assert!(stringify(&Raw::from(format!(r#"{{"broken":{}"#, " ".repeat(600))).into()).is_err());
}

#[test]
fn the_servers_own_types_are_read_and_written() {
    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum Kind {
        ChangeRun,
    }
    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Record {
        record_id: String,
        at: f64,
        count: i64,
        kind: Kind,
        missing: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        left_out: Option<bool>,
        body: Value,
        text: JsString,
        raw: Raw,
    }
    let text = r#"{"kind":"change_run","recordId":"\ud800x","at":1.5,"count":3,"missing":null,"body":{"z":[1,null],"a":"\udc00"},"text":"\udc00","raw":{ "b" : 1 },"unknown":1}"#;
    let record: Record = jsjson::decode(text.as_bytes()).unwrap();
    assert_eq!(record.record_id, "\u{fffd}x");
    let want = r#"{"recordId":"�x","at":1.5,"count":3,"kind":"change_run","missing":null,"body":{"z":[1,null],"a":"\udc00"},"text":"\udc00","raw":{"b":1}}"#;
    assert_eq!(jsjson::encode(&record).unwrap(), want);
    assert_eq!(jsjson::from_value::<Record>(jsjson::to_value(&record).unwrap()).unwrap(), record);
    let error = jsjson::decode::<Record>(br#"{"recordId":1}"#).unwrap_err().to_string();
    assert!(error.contains("recordId"), "{error}");
}

#[test]
fn reads_numbers_as_the_servers_own_types() {
    for (text, want) in [("0", 0), ("-0", 0), ("-7", -7), ("9007199254740991", 9_007_199_254_740_991)] {
        assert_eq!(jsjson::decode::<i64>(text.as_bytes()), Ok(want), "{text}");
        assert_eq!(jsjson::decode::<f64>(text.as_bytes()), Ok(want as f64), "{text}");
    }
    assert!(jsjson::decode::<f64>(b"-0").unwrap().is_sign_negative());
    assert!(jsjson::decode::<i64>(b"1.5").is_err() && jsjson::decode::<u64>(b"-1").is_err());
    // Beyond the range of a double there is nothing to read: an infinity would be written back as null.
    for text in ["1e400", "-1e400"] {
        assert!(jsjson::decode::<f64>(text.as_bytes()).is_err(), "{text}");
        assert!(jsjson::decode::<Value>(format!("[{text}]").as_bytes()).is_err(), "{text}");
    }
}
