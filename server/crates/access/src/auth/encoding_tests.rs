use super::encoding::{base64url, json, key_number};

#[test]
fn base64url_takes_whole_padding_or_none_and_skips_ascii_whitespace() {
    for (text, bytes) in [
        ("", &b""[..]),
        ("YQ", b"a"),
        ("YQ==", b"a"),
        ("YWI=", b"ab"),
        ("YWJj", b"abc"),
        ("_-8", b"\xff\xef"),
        (" Y\tQ\n=\r\x0c=", b"a"),
        // The bits after the last byte are not looked at.
        ("YR", b"a"),
    ] {
        assert_eq!(base64url(text).as_deref(), Some(bytes), "{text:?}");
    }
}

#[test]
fn base64url_refuses_the_other_alphabet_and_broken_padding() {
    for text in [
        "Y",
        "YWJjZ",
        "+/8",
        "YQ=",
        "YWI==",
        "YWJj=",
        "YWJj==",
        "YWJj====",
        "====",
        "YQ==YQ==",
        "=YQ=",
        "Y Q\u{a0}",
        "YQ\0",
        "é",
    ] {
        assert_eq!(base64url(text), None, "{text:?}");
    }
}

#[test]
fn a_number_of_a_key_may_have_any_padding_and_line_breaks_but_no_space() {
    for text in ["AQAB", "AQAB=", "AQAB====", "AQ\r\nAB\n", "\nAQAB\n=="] {
        assert_eq!(key_number(text).as_deref(), Some(&b"\x01\0\x01"[..]), "{text:?}");
    }
    for text in ["AQ AB", "AQAB ", "AQAB\t", "AQAB\x0c", "AQ==AB", "AQAB=\n", "AQABA", "AQA+", "AQAB\0", "é"] {
        assert_eq!(key_number(text), None, "{text:?}");
    }
}

#[test]
fn json_is_whole_utf_8_after_at_most_one_byte_order_mark() {
    assert_eq!(json(b"\xef\xbb\xbf{}").map(|value| value.to_json()).as_deref(), Some("{}"));
    for bytes in [&b"\xef\xbb\xbf\xef\xbb\xbf{}"[..], b"{}{}", b"{", b"", b"\"\xff\"", b"\"\xed\xa0\x80\""] {
        assert_eq!(json(bytes), None, "{bytes:?}");
    }
}
