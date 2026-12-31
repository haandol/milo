use connectors::values::*;
use cstore::{EChangeEncoding, FileChange};
use domain::{Code, code_of};
use jsjson::{Value, arr, from_utf16, obj};

// What each conversion answers here is what Node.js answers for the same expression.

#[test]
fn keeps_only_https_links_without_credentials() {
    assert_eq!(provider_url(&"HTTPS://GitHub.com:443/a/../b?x#y".into()).unwrap(), "https://github.com/b?x#y");
    assert_eq!(provider_url(&" https://github.com:8443 ".into()).unwrap(), "https://github.com:8443/");
    let refused = [
        "javascript:alert(1)".into(),
        "http://github.com/x".into(),
        "https://user:pass@github.com/x".into(),
        "https:github.com/x".into(),
        "not a url".into(),
        5.into(),
        Value::Null,
    ];
    for value in refused {
        assert_eq!(code_of(&provider_url(&value).unwrap_err()), Code::ProviderUnavailable, "{value:?}");
    }
}

#[test]
fn states_an_origin_without_the_schemes_default_port() {
    for (url, expected) in [
        ("https://API.github.com:443/repos", "https://api.github.com"),
        ("http://localhost:80", "http://localhost"),
        ("https://github.example:80/", "https://github.example:80"),
        ("http://[::1]:4443/a", "http://[::1]:4443"),
    ] {
        assert_eq!(origin(&parse_web_url(url).unwrap()), expected);
    }
    for text in ["", "/repos", "github.com/a", "mailto:a@b", "https:///a"] {
        assert_eq!(parse_web_url(text).err(), Some(NotAbsoluteUrl), "{text}");
    }
}

#[test]
fn takes_positive_integers_and_short_strings_as_identifiers() {
    let pair = "\u{1F600}";
    for (value, expected) in [
        (101.into(), "101".to_owned()),
        ("abc".into(), "abc".to_owned()),
        (pair.repeat(500).into(), pair.repeat(500)),
    ] {
        assert_eq!(provider_identifier(&value).unwrap(), expected);
    }
    let refused = [
        0.into(),
        (-1).into(),
        1.5.into(),
        2f64.powi(53).into(),
        "".into(),
        "a".repeat(1001).into(),
        pair.repeat(501).into(),
        Value::Null,
        true.into(),
    ];
    for value in refused {
        assert_eq!(code_of(&provider_identifier(&value).unwrap_err()), Code::ProviderUnavailable, "{value:?}");
    }
}

#[test]
fn tells_generated_paths() {
    for path in ["dist/bundle.js", "pkg/build/x.go", "app.min.js", "package-lock.json", "pnpm-lock.yaml"] {
        assert!(is_generated_path(path), "{path}");
    }
    for path in ["src/order.ts", "distribution/x", "docs/build.md", "src/dist"] {
        assert!(!is_generated_path(path), "{path}");
    }
}

#[test]
fn converts_numbers_as_javascript_does() {
    for (value, expected) in [
        ("".into(), 0.0),
        (" 12 ".into(), 12.0),
        ("\u{FEFF}5.\n".into(), 5.0),
        ("0x1f".into(), 31.0),
        ("0B11".into(), 3.0),
        ("1e3".into(), 1000.0),
        ("-.5".into(), -0.5),
        ("1e999".into(), f64::INFINITY),
        ("-Infinity".into(), f64::NEG_INFINITY),
        (Value::Null, 0.0),
        (true.into(), 1.0),
        (arr![5], 5.0),
        (arr![], 0.0),
    ] {
        assert_eq!(js_number(&value), expected, "{value:?}");
    }
    let none = [
        "12px".into(),
        "0x".into(),
        "0x+5".into(),
        "0x-5".into(),
        "inf".into(),
        "NaN".into(),
        "1_000".into(),
        ".".into(),
        "\u{0661}".into(),
        from_utf16(&[0x31, 0xD800]).into(),
        Value::Undefined,
        obj! {}.into(),
        arr![1, 2],
    ];
    for value in none {
        assert!(js_number(&value).is_nan(), "{value:?}");
    }
}

#[test]
fn refuses_other_shapes() {
    assert_eq!(object(&arr![]).err(), Some(WrongShape));
    assert_eq!(object(&Value::Null).err(), Some(WrongShape));
    assert_eq!(objects(&arr![obj! {}, 1]).err(), Some(WrongShape));
    assert_eq!(texts(&arr!["a", 1]).err(), Some(WrongShape));
    assert_eq!(string(&Value::Undefined).err(), Some(WrongShape));
    assert_eq!(number(&f64::INFINITY.into()).err(), Some(WrongShape));

    let listed = obj! { "list" => arr![], "text" => "x", "object" => obj! { "a" => 1 } };
    assert_eq!(child(&listed, "list").err(), Some(WrongShape));
    assert!(child(&listed, "text").unwrap().is_empty());
    assert!(child(&listed, "absent").unwrap().is_empty());
    assert_eq!(child(&listed, "object").unwrap().number("a"), Some(1.0));
}

#[test]
fn reads_members_of_listed_items_as_javascript_does() {
    for item in [Value::Null, Value::Undefined] {
        assert_eq!(item_member(&item, "a").err(), Some(WrongShape));
        assert_eq!(item_child(&item, "a").err(), Some(WrongShape));
    }
    for item in ["text".into(), 1.into(), obj! {}.into()] {
        assert_eq!(item_member(&item, "a"), Ok(&Value::Undefined));
        assert!(item_child(&item, "a").unwrap().is_empty());
    }
    let item = obj! { "a" => Value::Null }.into();
    assert_eq!(item_member(&item, "a"), Ok(&Value::Null));
}

#[test]
fn reads_the_bytes_of_a_change() {
    let change = |content: Option<&str>, encoding| FileChange {
        path: "a".into(),
        content: content.map(Into::into),
        encoding,
        executable: None,
    };
    assert_eq!(content_bytes(&change(Some("한글"), EChangeEncoding::Utf8)), Some("한글".as_bytes().to_vec()));
    // Node.js skips what is outside the alphabet and needs no padding.
    assert_eq!(content_bytes(&change(Some("AA\nEC"), EChangeEncoding::Base64)), Some(vec![0, 1, 2]));
    assert_eq!(content_bytes(&change(None, EChangeEncoding::Utf8)), None);
}

#[test]
fn takes_a_zero_byte_and_broken_utf8_as_binary() {
    assert!(is_binary(b"a\0b"));
    assert!(is_binary(&[0xED, 0xA0, 0x80]));
    assert!(!is_binary("한글\r\n".as_bytes()));
}
