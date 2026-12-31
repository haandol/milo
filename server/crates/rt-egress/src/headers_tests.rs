use bytes::Bytes;

use super::Headers;

fn parse(lines: &[&'static str]) -> Option<Headers> {
    let lines: Vec<_> = lines.iter().map(|line| Bytes::from_static(line.as_bytes())).collect();
    Headers::parse(&lines)
}

/// The header lines that are written for the ones that were read.
fn written(lines: &[&'static str]) -> Option<String> {
    let mut text = Vec::new();
    parse(lines)?.write(&mut text);
    Some(String::from_utf8(text).unwrap())
}

#[test]
fn reads_each_field_with_its_continuations() {
    let lines =
        ["x-b:2", "X-A:\t 1 ", "accept: a,", "\t b \t", " ", "X-B:  3", "x-empty:", "Caf\u{e9}-less: caf\u{e9}"];
    assert_eq!(written(&lines[..7]).unwrap(), "Accept: a, b\r\nX-A: 1\r\nX-B: 2\r\nX-B: 3\r\nX-Empty: \r\n");
    assert!(written(&lines).is_none());
    assert_eq!(written(&["a: caf\u{e9}"]).unwrap(), "A: caf\u{e9}\r\n");
}

#[test]
fn does_not_take_over_a_field_whose_name_holds_a_space() {
    assert_eq!(written(&["Content-Length : 5", "a b: 1", "c: 2"]).unwrap(), "C: 2\r\n");
}

#[test]
fn refuses_what_is_no_header_block() {
    for lines in [
        &[" continues: nothing"][..],
        &["\ta: 1"],
        &["no colon"],
        &["no", " colon: here"],
        &[": no name"],
        &["a(b): 1"],
        &["a\tb: 1"],
        &["a: 1\r"],
        &["a: 1\r2"],
        &["a: \u{0}"],
        &["a: \u{7f}"],
        &["a : \u{1}"],
        &["a: 1", " \u{b}"],
    ] {
        assert!(parse(lines).is_none(), "{lines:?}");
    }
}

#[test]
fn finds_the_elements_of_lists_whatever_their_case_and_blanks() {
    let headers = parse(&["Connection: Keep-Alive ,X-A", "connection:close"]).unwrap();
    assert!(headers.lists("Connection", "close") && headers.lists("Connection", "x-a"));
    assert!(!headers.lists("Connection", "keep") && !headers.lists("Upgrade", ""));
    assert_eq!(headers.elements("Connection").collect::<Vec<_>>(), ["keep-alive", "x-a", "close"]);
}
