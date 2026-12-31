//! The expected values are what Node.js answers for the same expressions.

use js::{
    Regexp, compare_utf16, date_parse, decode_base64, decoded_less, encode_uri_component, iso_string,
    locale_compare, prefix_utf16, slice_utf16, sort_utf16, strict_equal, string, to_lower_case, to_lower_case_js,
    try_encode_uri_component,
};
use jsjson::{JsString, Object, Value, arr, from_utf16, obj, parse_bytes};

fn joined(units: &[u16]) -> JsString {
    from_utf16(units)
}

#[test]
fn decodes_base64_as_node() {
    let cases: [(&str, &[u8]); 5] = [
        ("aGVsbG8", b"hello"),
        ("aGVs bG8=x", b"hello"),
        ("_-8", b"\xff\xef"),
        ("aGk=aGk", b"hi"),
        ("aGVsb", b"hel"),
    ];
    for (text, want) in cases {
        assert_eq!(decode_base64(text), want, "{text}");
    }
}

#[test]
fn slices_by_utf16_code_units() {
    assert_eq!(slice_utf16("a😀b", 0, 3), "a😀");
    assert_eq!(slice_utf16("a😀b", 0, 2).length(), 2);
    assert_eq!(prefix_utf16("a😀b", 2), joined(&[0x61, 0xD83D]));
    assert_eq!(slice_utf16("a😀b", 2, 9), joined(&[0xDE00, 0x62]));
    assert_eq!(slice_utf16("abc", 3, 2), "");
}

#[test]
fn orders_by_utf16_code_units() {
    let mut texts = vec!["\u{e000}", "😀", "b", "a", "é"];
    sort_utf16(&mut texts);
    assert_eq!(texts, ["a", "b", "é", "😀", "\u{e000}"]);
    assert!(compare_utf16("a", "ab").is_lt());
    assert!(decoded_less("😀", "\u{e000}") && !decoded_less("a", "a") && decoded_less("", "a"));
    // The two halves of a pair held apart are the pair.
    let mut halves = joined(&[0xD83D]);
    halves.push_str(joined(&[0xDE00]));
    assert!(compare_utf16(&halves, "😀").is_eq());
}

#[test]
fn compares_as_locale_compare() {
    let mut texts = vec!["b", "B", "a", "A", "é", "e", "f", "_a", "-a", "a-b", "ab", "10", "9", "가", "나", "z"];
    texts.sort_by(|a, b| locale_compare(a, b));
    let want = ["_a", "-a", "10", "9", "a", "A", "a-b", "ab", "b", "B", "e", "é", "f", "z", "가", "나"];
    assert_eq!(texts, want);
    assert!(locale_compare("a", "a").is_eq());
}

// testdata/tolowercase.json holds what Node.js 26 (Unicode 17) answers for String#toLowerCase: map, each code point
// whose lowercase differs from it (hex code point to its lowercase's hex code points), and contexts, strings around
// a capital sigma, a dotted capital I, case-ignorable and cased characters and lone surrogates with their lowercase.
// The toolchain's Unicode is newer: LATER are the capital letters Unicode 18 added, which 17 left unassigned.
const LATER: [u32; 20] = [
    0xA7DD, 0xA7E2, 0xAB6C, 0xAB6D, 0x1DF40, 0x1DF48, 0x1DF4A, 0x1DF4D, 0x1DF51, 0x1DF68, 0x1DF6A, 0x1DF6C,
    0x1DF6E, 0x1DF72, 0x1DF74, 0x1DF76, 0x1DF78, 0x1DF7A, 0x1DF7C, 0x1DF7E,
];

#[test]
fn lowers_as_node() {
    let table = parse_bytes(&std::fs::read("testdata/tolowercase.json").unwrap()).unwrap();
    let table = table.as_object().unwrap();
    let mapped = table.object("map").unwrap();
    for character in ('\0'..=char::MAX).filter(|character| !LATER.contains(&u32::from(*character))) {
        let want: String = match mapped.string(format!("{:x}", u32::from(character))) {
            Some(points) => points
                .to_str()
                .unwrap()
                .split_whitespace()
                .map(|point| char::from_u32(u32::from_str_radix(point, 16).unwrap()).unwrap())
                .collect(),
            None => character.to_string(),
        };
        assert_eq!(to_lower_case(&character.to_string()), want, "{character:?}");
    }
    let contexts = table.object("contexts").unwrap();
    assert!(contexts.len() > 10);
    for (text, want) in contexts.iter() {
        assert_eq!(&to_lower_case_js(text), want.as_js().unwrap(), "{text:?}");
    }
}

#[test]
fn encodes_uri_components() {
    for (text, want) in [
        ("team/repo", "team%2Frepo"),
        ("a b:c", "a%20b%3Ac"),
        ("milo/task", "milo%2Ftask"),
        ("é💡", "%C3%A9%F0%9F%92%A1"),
        ("-_.!~*()'", "-_.!~*()'"),
    ] {
        assert_eq!(encode_uri_component(text), want);
    }
    for units in [&[0xD800][..], &[0x61, 0xDC00], &[0xDC00, 0xD800]] {
        assert!(try_encode_uri_component(&joined(units)).is_err(), "{units:x?}");
    }
    // encodeURIComponent('\ud83d' + '\ude00'): the two halves joined are one character.
    let mut halves = joined(&[0xD83D]);
    halves.push_str(joined(&[0xDE00]));
    assert_eq!(try_encode_uri_component(&halves).unwrap(), "%F0%9F%98%80");
}

#[test]
fn parses_dates() {
    for (text, want) in [
        ("2026-11-13T01:00:00Z", 1794531600000.0),
        ("2026-11-13", 1794528000000.0),
        ("2026-11-13T01:00:00.5+09:00", 1794499200500.0),
        ("2026-02-30", 1772409600000.0),
        ("2026-02-31", 1772496000000.0),
        ("2026-11-13T01:00:00.1234567890Z", 1794531600123.0),
        ("2026-11-13T24:00Z", 1794614400000.0),
        ("+002026-11-13", 1794528000000.0),
        ("2026-11-13T01:00:00+0900", 1794499200000.0),
        ("2026-11-13 01:00:00Z", 1794531600000.0),
        ("Tue, 03 Nov 2026 01:00:00 GMT", 1793667600000.0),
    ] {
        assert_eq!(date_parse(text), want, "{text}");
    }
    for text in ["garbage", "2026-02-32", "", "2026-13-01", "-000000-01-01", "Tue, 31 Feb 2026 01:00:00 GMT"] {
        assert!(date_parse(text).is_nan(), "{text}");
    }
}

#[test]
fn formats_dates() {
    for (millis, want) in [
        (0.0, "1970-01-01T00:00:00.000Z"),
        (1794531600123.0, "2026-11-13T01:00:00.123Z"),
        (-1.0, "1969-12-31T23:59:59.999Z"),
        (253402300800000.0, "+010000-01-01T00:00:00.000Z"),
        (-62167219200001.0, "-000001-12-31T23:59:59.999Z"),
        (951782400000.0, "2000-02-29T00:00:00.000Z"),
    ] {
        assert_eq!(iso_string(millis), want);
        assert_eq!(date_parse(want), millis);
    }
}

// String(value) as Node.js answers it: NaN and the infinities by name, not as JSON's null.
#[test]
fn converts_to_strings() {
    let cases: Vec<(&str, Value)> = vec![
        ("null", Value::Null),
        ("1,,a", arr![1, Value::Null, "a"]),
        ("1e+21", 1e21.into()),
        ("0.30000000000000004", (0.1 + 0.2).into()),
        ("[object Object]", Object::new().into()),
        ("undefined", Value::Undefined),
        ("true", true.into()),
        ("0", (-0.0).into()),
        ("NaN", f64::NAN.into()),
        ("Infinity", f64::INFINITY.into()),
        ("-Infinity", f64::NEG_INFINITY.into()),
        ("NaN,,Infinity,", arr![f64::NAN, Value::Undefined, f64::INFINITY, Value::Null]),
    ];
    for (want, value) in cases {
        assert_eq!(string(&value), want);
    }
}

#[test]
fn an_object_strictly_equals_only_itself() {
    let (one, other) = (Value::from(obj! { "a" => 1 }), Value::from(obj! { "a" => 1 }));
    assert!(strict_equal(&one, &one) && !strict_equal(&one, &other));
    assert!(strict_equal(&"a".into(), &"a".into()) && !strict_equal(&Value::Null, &Value::Undefined));
    assert!(!strict_equal(&f64::NAN.into(), &f64::NAN.into()) && !strict_equal(&arr![], &arr![]));
}

#[test]
fn matches_as_javascript() {
    let spaces = Regexp::new(r"^\s+$", "");
    assert!(spaces.test("\u{feff}\u{a0}\u{b}\u{2028}") && !spaces.test("\u{85}"));
    assert!(!Regexp::new("^.$", "").test("\u{2028}") && Regexp::new("^.$", "s").test("\n"));
    assert!(!Regexp::new(r"^\d\w$", "").test("٣é"));
    assert!(Regexp::new(r"é\b", "").test("éa") && !Regexp::new(r"é\b", "").test("é"));
    // JavaScript folds an ASCII pattern without the unicode flag by ASCII letters alone.
    let kelvin = Regexp::new("^[A-K]$", "i");
    assert!(kelvin.test("k") && kelvin.test("K") && !kelvin.test("\u{212a}"));
    assert!(Regexp::new(r"^[<>=!~;[\s@&]$", "").test("[") && Regexp::new(r"^[\s\S]$", "").test("\n"));

    let pairs = Regexp::new(r"(\w)=(\d)?", "");
    let text = "é a=1 b=";
    let found = pairs.all(text);
    assert_eq!(found.len(), 2);
    assert_eq!((found[0].text(1), found[0].get(2), found[1].text(1), found[1].get(2)), ("a", Some("1"), "b", None));
    assert_eq!(found[0].span(0), Some((3, 6)));
    assert_eq!(pairs.replace_first(text, "$1"), "é $1 b=");
    assert_eq!(pairs.replace_all(text, "x"), "é x x");
    assert_eq!(Regexp::new(r"\s*,\s*", "").split("a , b,,c"), ["a", "b", "", "c"]);
    assert_eq!(pairs.exec_at(text, 6).unwrap().text(0), "b=");
}

#[test]
fn numbers_and_orders_that_contradict_themselves() {
    assert!(js::min(1.0, f64::NAN).is_nan() && js::max(f64::NAN, 1.0).is_nan());
    assert!(js::min(0.0, -0.0).is_sign_negative() && js::max(-0.0, 0.0).is_sign_positive());
    assert_eq!((js::min(2.0, 1.0), js::max(2.0, 1.0)), (1.0, 2.0));
    let mut items = [(3.0, 'a'), (1.0, 'b'), (f64::NAN, 'c'), (1.0, 'd'), (0.0, 'e')];
    js::stable_sort(&mut items, |a, b| a.0 < b.0);
    assert_eq!(items.map(|item| item.1), ['b', 'a', 'c', 'e', 'd']);
    let mut plain = [(2, 'a'), (1, 'b'), (2, 'c'), (1, 'd')];
    js::stable_sort(&mut plain, |a, b| a.0 < b.0);
    assert_eq!(plain.map(|item| item.1), ['b', 'd', 'a', 'c']);
}

#[test]
fn a_run_of_broken_bytes_is_one_replacement() {
    assert_eq!(js::valid_utf8(b"a\xed\xa0\x80b\xffc"), "a\u{FFFD}b\u{FFFD}c");
    assert_eq!(js::valid_utf8("é".as_bytes()), "é");
}
