//! `testdata/parse.json` holds what the recorded reader made of each text: the front matter of the definition corpus, CI
//! pipelines, and aliases, merge keys, repeated keys, tags and documents at and past its limits, with the default limit
//! of alias expansions and, where it differs, with the one of a definition.

use base64::Engine;
use jsjson::{JsStr, JsString, Object, Value};

use crate::values::{Js, MAX_DEPTH, Refused, ValueId, Values};
use crate::yaml_text::{DEFAULT_MAX_ALIAS_COUNT, read, read_yaml};

/// Texts that are read otherwise than they were recorded: oddities of libyaml's syntax, and documents that declare YAML
/// 1.1, whose schema is not read, so they are refused. Each holds for the text with CRLF line breaks as well.
const DIVERGENCES: [&str; 16] = [
    // A compact explicit key (`? k: v`) followed by lines at the key's indentation.
    "definition random 62",
    "definition random 787",
    "definition random 1566",
    "definition random 1611",
    "definition random 1761",
    "definition random 2206",
    // A tab before the document's flow collection.
    "definition random 1127",
    // A line of only a tab behind an indented top-level block scalar.
    "definition random 2229",
    // A line `: value` indented past the mapping it belongs to.
    "definition random 2480",
    // YAML 1.1.
    "pipeline GitHub workflow with on as a YAML 1.1 boolean",
    "pipeline GitHub workflow with a YAML 1.1 merge key",
    "pipeline GitLab pipeline with a YAML 1.1 merge",
    "merge: YAML 1.1 merge",
    "merge: YAML 1.1 booleans",
    "yaml: directive then YAML 1.1",
    "yaml: YAML 1.1 then a later version",
];

/// Runs a check on a thread with a stack of so many MiB.
fn with_stack(size: usize, check: impl FnOnce() + Send) {
    std::thread::scope(|scope| {
        let thread = std::thread::Builder::new().stack_size(size << 20).spawn_scoped(scope, check);
        thread.expect("a thread").join().expect("the check holds");
    });
}

#[test]
fn every_recorded_text_reads_as_it_was_recorded() {
    // Writing a value in the form of the recording takes much room for each level.
    with_stack(64, || {
        let recorded =
            jsjson::parse_nested(include_str!("../testdata/parse.json"), 10_000).expect("the recording is JSON");
        let cases = recorded.as_array().expect("a list of texts");
        assert!(cases.len() >= 5000, "{} texts", cases.len());
        let mut problems = Vec::new();
        for case in cases.iter().filter_map(Value::as_object) {
            let name = case.text("name");
            let text = case.string("text").expect("a text");
            let by_definition = case.object("definition").unwrap_or(case);
            let problem =
                difference(text, DEFAULT_MAX_ALIAS_COUNT, case).or_else(|| difference(text, 0, by_definition));
            let is_known = DIVERGENCES.contains(&name.strip_suffix(" (CRLF)").unwrap_or(&name));
            match problem {
                Some(problem) if !is_known => problems.push(format!("{name}: {problem}")),
                None if is_known => problems.push(format!("{name}: agrees now, so it is no divergence")),
                _ => {}
            }
        }
        assert!(
            problems.is_empty(),
            "{} texts:\n{}",
            problems.len(),
            problems[..problems.len().min(40)].join("\n")
        );
    });
}

/// How the outcome of a text differs from the recorded one, a `value` or what was `threw`n.
fn difference(text: &JsStr, max_alias_count: usize, recorded: &Object) -> Option<String> {
    let clip = |text: String| text.chars().take(300).collect::<String>();
    let read = read(text, max_alias_count).map(|(values, root)| encoded(&values, root, &mut Vec::new()).to_json());
    let recorded = recorded.get("value").map(Value::to_json);
    match (read, recorded) {
        (Err(Refused), None) => None,
        (Err(Refused), Some(recorded)) => Some(format!("refused, recorded {}", clip(recorded))),
        (Ok(read), None) => Some(format!("read {}, recorded as refused", clip(read))),
        (Ok(read), Some(recorded)) => {
            (read != recorded).then(|| format!("read {}, recorded {}", clip(read), clip(recorded)))
        }
    }
}

/// A value in the form of the recording, which also holds what JSON does not.
fn encoded(values: &Values, id: ValueId, ancestors: &mut Vec<ValueId>) -> Value {
    let one = |key: &str, value: &str| Value::from(Object::new().with(key, value));
    if let Some(at) = ancestors.iter().position(|ancestor| *ancestor == id) {
        return Object::new().with("cycle", (ancestors.len() - at) as f64).into();
    }
    match values.get(id) {
        Js::Null => Value::Null,
        Js::Bool(value) => Value::Bool(*value),
        Js::Number(number) if *number == 0.0 && number.is_sign_negative() => one("number", "-0"),
        Js::Number(number) if number.is_finite() => Value::Number(*number),
        Js::Number(number) => one("number", &js::string(&Value::Number(*number)).lossy()),
        Js::String(text) => text.into(),
        Js::MergeSymbol => one("symbol", "Symbol(<<)"),
        Js::Date => one("class", "Date"),
        Js::Set => one("class", "Set"),
        Js::Map => one("class", "Map"),
        Js::Buffer(bytes) => {
            let bytes = base64::prelude::BASE64_STANDARD.encode(bytes);
            Object::new().with("class", "Buffer").with("bytes", bytes).into()
        }
        Js::List(items) => {
            ancestors.push(id);
            let items = items.iter().map(|item| encoded(values, *item, ancestors)).collect();
            ancestors.pop();
            items
        }
        Js::Object(members) => {
            ancestors.push(id);
            let entry = |(key, value): (&JsString, &ValueId)| {
                Value::Array(vec![key.into(), encoded(values, *value, ancestors)])
            };
            let entries: Value = members.iter().map(entry).collect();
            ancestors.pop();
            Object::new().with("object", entries).into()
        }
    }
}

#[test]
fn a_value_of_no_json_type_is_written_out_as_its_own_members() {
    let value = read_yaml(concat!(
        "buffer: !!binary aGk=\n",
        "date: !!timestamp 2001-12-14\n",
        "set: !!set {x: ~}\n",
        "map: !!omap [x: 1]\n",
        "symbol: !!merge <<\n",
        "shared: &s {k: [1]}\n",
        "again: *s\n",
    ));
    let value = value.expect("YAML");
    assert!(value.member("symbol").is_undefined());
    assert_eq!(
        value.to_json(),
        r#"{"buffer":{"0":104,"1":105},"date":{},"set":{},"map":{},"shared":{"k":[1]},"again":{"k":[1]}}"#
    );
}

#[test]
fn a_value_that_holds_itself_is_read_but_not_written_out() {
    assert!(read(&JsString::from("&a {!!merge <<: *a}"), DEFAULT_MAX_ALIAS_COUNT).is_ok());
    assert_eq!(read_yaml("&a {!!merge <<: *a}"), None);
    let text = JsString::from("list: &a [*a]\n");
    let (values, root) = read(&text, DEFAULT_MAX_ALIAS_COUNT).expect("YAML");
    let list = values.object(root).and_then(|members| members.get("list")).expect("the list");
    assert_eq!(values.list(list), Some(&[list][..]));
    for text in ["list: &a [*a]\n", "list: &a !!pairs [k: *a]\n", "list: &a !!pairs [k: 1, *a : 2, l: [*a]]\n"] {
        assert_eq!(read_yaml(text), None, "{text}");
    }
    // What stands behind the list may name it.
    let value = read_yaml("list: &a !!pairs [k: 1]\nagain: *a\n").expect("YAML");
    assert_eq!(value.to_json(), r#"{"list":[{"k":1}],"again":[{"k":1}]}"#);
}

/// The escapes of a surrogate, each written with every mix of small and capital letters.
fn surrogate_spellings() -> Vec<String> {
    let mut spellings = Vec::new();
    for unit in 0xD800..=0xDFFF {
        let digits = format!("{unit:x}");
        for capitals in 0..1 << digits.len() {
            let spell = |(place, digit): (usize, char)| {
                if capitals >> place & 1 == 1 { digit.to_ascii_uppercase() } else { digit }
            };
            spellings.push(digits.chars().enumerate().map(spell).collect());
        }
    }
    spellings.sort_unstable();
    spellings.dedup();
    spellings
}

/// Each spelling is hidden by a character of its own, whichever of the two planes the text leaves free.
#[test]
fn a_text_may_hold_every_spelling_of_every_surrogate_escape() {
    let spellings = surrogate_spellings();
    assert_eq!(spellings.len(), 13_552);
    let escapes = spellings.iter().map(|digits| format!(r#""\u{digits}""#)).collect::<Vec<_>>().join(", ");
    for (other, character) in [
        ("", ""),
        ("\u{100000}", "\u{100000}"),
        (r"\U00103000", "\u{103000}"),
        (r"\U00106fff", "\u{106FFF}"),
        // An escape of what would hide another character.
        (r"\U00100085", "\u{100085}"),
        (r"\U0010d800", "\u{10D800}"),
        (r"\U0010FFFE", "\u{10FFFE}"),
    ] {
        let value =
            read_yaml(format!("escapes: [{escapes}]\nother: \"{other}\\/\"\nplain: \\uD800\n")).expect("YAML");
        let read: Vec<Vec<u16>> = value
            .member("escapes")
            .as_array()
            .unwrap()
            .iter()
            .map(|text| text.as_js().unwrap().to_utf16())
            .collect();
        let meant: Vec<Vec<u16>> =
            spellings.iter().map(|digits| vec![u16::from_str_radix(digits, 16).unwrap()]).collect();
        assert!(read == meant, "{other}");
        assert_eq!(value.member("other").to_json(), format!("\"{character}/\""), "{other}");
        assert_eq!(value.member("plain").to_json(), r#""\\uD800""#);
    }
}

/// Lists of ten aliases each, of the list before, so that the last describes 10^11 parts.
fn nested_aliases() -> String {
    let mut text = "a0: &a0 [[], [], [], [], [], [], [], [], [], []]\n".to_owned();
    for level in 1..12 {
        let aliases = [&*format!("*a{}", level - 1); 10].join(", ");
        text.push_str(&format!("a{level}: &a{level} [{aliases}]\n"));
    }
    text
}

#[test]
fn aliases_of_aliases_share_their_value_and_are_not_written_out() {
    let text = JsString::from(nested_aliases());
    let (values, root) = read(&text, 0).expect("YAML");
    assert_eq!(values.key_count(root), Some(12));
    assert!(values.to_value(root).is_none());
    assert_eq!(read_yaml(&text), None);
}

#[test]
fn values_that_repeat_without_end_or_bound_are_refused() {
    let lists = nested_aliases();
    for text in [
        // A mapping that merges the mapping that holds it.
        "&a {k: {!!merge <<: *a}}",
        // The text of a list that holds itself, as a merged key.
        "a: &a [*a]\nb: {!!merge <<: {? *a : 1}}",
        // The text of a list of 10^12 parts.
        &format!("{lists}b: {{!!merge <<: {{? *a11 : 1}}}}"),
    ] {
        assert!(read(&JsString::from(text), DEFAULT_MAX_ALIAS_COUNT).is_err(), "{text:.60}");
    }
}

#[test]
fn collections_nest_to_the_bound_and_no_deeper() {
    let nested = |levels: usize| JsString::from("[".repeat(levels) + &"]".repeat(levels));
    let mapped = |levels: usize| JsString::from("{a: ".repeat(levels) + "1" + &"}".repeat(levels));
    let keys = |levels: usize| JsString::from("? ".repeat(levels) + "1");
    // The stack of a thread that runs the server's tasks.
    with_stack(2, move || {
        for text in [nested(MAX_DEPTH + 1), mapped(MAX_DEPTH), keys(MAX_DEPTH)] {
            assert!(read_yaml(&text).is_some());
        }
        for text in
            [nested(MAX_DEPTH + 2), mapped(MAX_DEPTH + 1), keys(MAX_DEPTH + 1), nested(200_000), mapped(200_000)]
        {
            assert!(read_yaml(&text).is_none());
        }
    });
}

/// Only the one that begins the text marks its encoding: another one is a character like any other, wherever it stands.
#[test]
fn a_byte_order_mark_behind_the_beginning_is_content() {
    let lines = |texts: &[String]| texts.iter().enumerate().map(|(at, text)| format!("k{at}: {text}\n")).collect();
    let texts = vec!["a text of some length".to_owned(); 40];
    for (at, of_line) in (0..texts.len()).flat_map(|at| (0..=texts[at].len()).map(move |of_line| (at, of_line))) {
        let with = |character: char| -> String {
            let mut texts = texts.clone();
            texts[at].insert(of_line, character);
            lines(&texts)
        };
        let read = |text: String| read_yaml(&text).expect("YAML").to_json();
        // A letter of as many bytes.
        assert_eq!(read(with('\u{FEFF}')), read(with('가')).replace('가', "\u{FEFF}"), "line {at}, {of_line}");
    }
    for (text, value) in [
        ("\u{FEFF}name: x\nbody: y\n", r#"{"name":"x","body":"y"}"#),
        ("\u{FEFF}\u{FEFF}name: x\nbody: y\n", "{\"\u{FEFF}name\":\"x\",\"body\":\"y\"}"),
        ("\u{FEFF}\u{FEFF}\u{FEFF}name: x\nbody: y\n", "{\"\u{FEFF}\u{FEFF}name\":\"x\",\"body\":\"y\"}"),
        ("\u{FEFF}\u{FEFF}", "\"\u{FEFF}\""),
    ] {
        assert_eq!(read_yaml(text).expect(text).to_json(), value, "{text:?}");
    }
}

/// What only the parser reads otherwise: a number tagged as a text, and a comment that holds a line break of another kind.
#[test]
fn a_definition_is_one_document_whose_tags_and_comments_mean_what_yaml_says() {
    assert_eq!(read_yaml("a: ! 12\n").expect("YAML").to_json(), r#"{"a":"12"}"#);
    for character in ['\u{85}', '\u{2028}', '\u{2029}'] {
        let text = format!("a:\n  # c{character}d:\n  b: 1\n");
        assert_eq!(read_yaml(&text).expect("YAML").to_json(), r#"{"a":{"b":1}}"#, "{text:?}");
    }
    assert_eq!(read_yaml("a: 1\n---\nb: 2\n"), None);
    assert_eq!(read_yaml("a: &a 1\n---\nb: *a\n"), None);
}
