use schemaset::{Invalid, Nullable, Record, Rule, Set, is_uri};
use serde::{Deserialize, Serialize};

fn set(documents: &[(&str, &str)]) -> Set {
    Set::new(documents.iter().copied(), &[])
}

fn one(schema: &str) -> Set {
    set(&[("one", schema)])
}

#[track_caller]
fn judges(schema: &str, accepted: &[&str], refused: &[&str]) {
    let set = one(schema);
    for text in accepted {
        assert_eq!(set.validate("one", text.as_bytes()), Ok(()), "{schema} refuses {text}");
    }
    for text in refused {
        let verdict = set.validate("one", text.as_bytes());
        assert!(matches!(verdict, Err(Invalid::Broken { .. })), "{schema} answers {verdict:?} for {text}");
    }
}

/// Many requests may validate against documents no one has compiled yet at the same moment.
#[test]
fn compiles_documents_concurrently_for_their_first_use() {
    let documents: Vec<(String, String)> = (0..40)
        .map(|place| {
            let next = (place + 1) % 40;
            let text = format!(r#"{{"type":"object","properties":{{"n":{{"$ref":"d{next}.json"}}}}}}"#);
            (format!("d{place}"), text)
        })
        .collect();
    let set = Set::new(documents, &[]);
    std::thread::scope(|scope| {
        for _ in 0..10 {
            scope.spawn(|| {
                for place in 0..40 {
                    assert_eq!(set.validate(&format!("d{place}"), br#"{"n":{"n":{}}}"#), Ok(()));
                    assert!(set.validate(&format!("d{place}"), br#"{"n":{"n":1}}"#).is_err());
                }
            });
        }
    });
}

#[test]
fn checks_types_and_bounds() {
    judges(
        r#"{"type":"integer","minimum":1,"maximum":9}"#,
        &["1", "9", "2.0"],
        &["0", "10", "1.5", "\"1\"", "null"],
    );
    judges(r#"{"type":"number","exclusiveMinimum":0}"#, &["0.1", "3"], &["0", "-1", "true"]);
    judges(r#"{"type":["string","null"]}"#, &["\"\"", "null"], &["1", "[]"]);
    judges(r#"{"type":"string","minLength":2,"maxLength":3}"#, &["\"ab\"", "\"😀😀😀\""], &["\"a\"", "\"abcd\""]);
    judges(
        r#"{"type":"array","items":{"type":"boolean"},"minItems":1,"maxItems":2}"#,
        &["[true]"],
        &["[]", "[1]", "[true,true,true]"],
    );
    judges(r#"{"const":true}"#, &["true"], &["false", "1"]);
    judges(r#"{"enum":["a",1,{"b":[1],"c":2}]}"#, &["\"a\"", "1", r#"{"c":2,"b":[1]}"#], &["\"b\"", "2", "{}"]);
    judges("true", &["1", "{}"], &[]);
    judges("false", &[], &["1", "{}"]);
}

#[test]
fn checks_objects() {
    judges(
        r#"{"type":"object","properties":{"a":{"type":"string"}},"required":["a"],"additionalProperties":false}"#,
        &[r#"{"a":""}"#],
        &["{}", r#"{"a":1}"#, r#"{"a":"","b":1}"#, "[]"],
    );
    judges(
        r#"{"propertyNames":{"pattern":"^[a-z]+$"},"maxProperties":2,"additionalProperties":{"type":"number"}}"#,
        &["{}", r#"{"a":1,"b":2}"#],
        &[r#"{"A":1}"#, r#"{"a":""}"#, r#"{"a":1,"b":2,"c":3}"#],
    );
}

#[test]
fn checks_combinations() {
    judges(r#"{"anyOf":[{"type":"string"},{"type":"null"}]}"#, &["null", "\"\""], &["1"]);
    judges(r#"{"oneOf":[{"minimum":3},{"maximum":5}]}"#, &["1", "9"], &["4"]);
    judges(r#"{"allOf":[{"minimum":3},{"maximum":5}]}"#, &["4"], &["1", "9"]);
    judges(r#"{"not":{"contains":{"const":"x"}}}"#, &["[]", "[\"a\"]"], &["[\"a\",\"x\"]"]);
    judges(r#"{"if":{"minimum":10},"then":{"const":12},"else":{"const":3}}"#, &["12", "3"], &["11", "4"]);
}

#[test]
fn matches_patterns_as_ecmascript_does() {
    judges(
        r#"{"pattern":"^(?!constructor$)[a-z][a-z0-9-]{0,31}$"}"#,
        &["\"a-1\"", "\"constructors\""],
        &["\"constructor\"", "\"1\""],
    );
    judges(r#"{"pattern":"^\\d$"}"#, &["\"1\""], &["\"\u{663}\""]);
    judges(r#"{"pattern":"^a.b$"}"#, &["\"a😀b\""], &["\"a\\nb\"", "\"a\u{2028}b\""]);
    judges(r#"{"pattern":"\\S"}"#, &["\"a\"", "\"\u{85}\""], &["\"\"", "\" \u{feff}\u{a0}\\n\""]);
}

#[test]
fn a_refusal_names_the_place_and_never_the_value() {
    let set = one(r#"{"properties":{"a/b":{"items":{"properties":{"c":{"type":"string","maxLength":2}}}}}}"#);
    let error = set.validate("one", br#"{"a/b":[{},{"c":"secret"}]}"#).unwrap_err();
    assert!(matches!(&error, Invalid::Broken { at, .. } if at == "/a~1b/1/c"), "{error:?}");
    assert!(!error.to_string().contains("secret"));
}

#[test]
fn resolves_references_by_path_within_the_set() {
    let documents =
        [("http/auth/user", r#"{"$ref":"../../store/User.json"}"#), ("store/User", r#"{"type":"string"}"#)];
    assert_eq!(set(&documents).validate("http/auth/user", b"\"a\""), Ok(()));
    assert!(set(&documents).validate("http/auth/user", b"1").is_err());
    for path in
        ["../../../User.json", "missing.json", "https://example.com/User.json", "/etc/hosts", "../../store/User"]
    {
        let schema = format!(r#"{{"$ref":"{path}"}}"#);
        assert!(
            matches!(set(&[("http/auth/user", &schema)]).compile("http/auth/user"), Err(Invalid::Contract(_))),
            "{path}"
        );
    }
}

#[test]
fn a_document_that_cannot_be_checked_whole_does_not_compile() {
    let broken = [
        "{",
        r#"{"type":"text"}"#,
        r#"{"uniqueItems":true}"#,
        r#"{"format":"date"}"#,
        r#"{"pattern":"("}"#,
        r#"{"x-milo-rules":["unknown"]}"#,
        r#"{"x-milo-rules":["utf16Length"]}"#,
        r#"{"properties":{"a":{"$ref":"missing.json"}}}"#,
    ];
    for schema in broken {
        assert!(matches!(one(schema).compile("one"), Err(Invalid::Contract(_))), "{schema}");
        assert!(matches!(one(schema).validate("one", b"{}"), Err(Invalid::Contract(_))), "{schema}");
    }
    // Nor does one that references it.
    let set = set(&[("a", r#"{"items":{"$ref":"b.json"}}"#), ("b", r#"{"multipleOf":2}"#)]);
    assert!(matches!(set.compile("a"), Err(Invalid::Contract(_))));
    assert!(matches!(set.compile("c"), Err(Invalid::Contract(_))));
}

#[test]
fn checks_the_rules_a_document_names() {
    const RULES: &[(&str, Rule)] = &[("even", |value| value.as_number().is_none_or(|number| number % 2.0 == 0.0))];
    let set = Set::new([("even", r#"{"x-milo-rules":["even"]}"#)], RULES);
    assert!(set.validate("even", b"2").is_ok() && set.validate("even", b"\"\"").is_ok());
    assert!(set.validate("even", b"3").is_err());
    judges(
        r#"{"maxLength":2,"minLength":2,"x-milo-rules":["utf16Length"]}"#,
        &["\"ab\"", "1"],
        &["\"😀😀\"", "\"a\""],
    );
}

#[test]
fn reads_uris() {
    for text in [
        "https://example.com/a?b=c#d",
        "HTTP://[::1]:80/",
        "mailto:a@b.c",
        "https://user:pw@h/%20",
        "x:",
        "x:/a|\"b",
    ] {
        assert!(is_uri(text), "{text}");
    }
    for text in [
        "",
        "a",
        "/a",
        "https://exa mple.com",
        "https://h:port/",
        "https://h/%zz",
        "1a:b",
        "https://h/\n",
        "http://[::1",
        "http://[127.0.0.1]/",
        "http://[::1%25en0]/",
        "x://a:1:2/",
    ] {
        assert!(!is_uri(text), "{text}");
    }
}

#[test]
fn prunes_what_the_contract_does_not_know() {
    let set = set(&[
        (
            "run",
            r#"{"type":"object","additionalProperties":false,"properties":{
                "id":{"type":"string"},
                "steps":{"type":"array","items":{"$ref":"definitions/Step.json"}},
                "names":{"type":"object","additionalProperties":{"$ref":"definitions/Step.json"}},
                "open":{"type":"object"}}}"#,
        ),
        (
            "definitions/Step",
            r#"{"anyOf":[
                {"type":"null"},
                {"type":"object","additionalProperties":false,"properties":{"kind":{"const":"a"},"x":{"type":"string"}}},
                {"type":"object","additionalProperties":false,"properties":{"kind":{"const":"b"},"y":{"type":"string"}}}]}"#,
        ),
    ]);
    let pruned = |text: &str| {
        let mut value = jsjson::parse(text).unwrap();
        let changed = set.prune("run", &mut value);
        (changed, jsjson::stringify(&value).unwrap())
    };
    let (changed, text) = pruned(
        r#"{"new":1,"id":"r","steps":[{"kind":"b","x":"","y":"1"},null,{"kind":"c","x":1}],"names":{"n":{"kind":"a","z":1}},"open":{"any":1}}"#,
    );
    assert!(changed);
    assert_eq!(
        text,
        r#"{"id":"r","steps":[{"kind":"b","y":"1"},null,{"kind":"c","x":1}],"names":{"n":{"kind":"a"}},"open":{"any":1}}"#
    );
    assert!(!pruned(r#"{"id":1}"#).0, "a wrong type is kept for the reader to refuse");
}

/// An alternative may be named by one of several values, and a later one by a single value.
#[test]
fn prunes_by_the_alternative_the_values_of_a_member_name() {
    let set = one(r#"{"anyOf":[
            {"type":"object","additionalProperties":false,"properties":{"kind":{"enum":["seen","gone"]},"at":{"type":"string"}}},
            {"type":"object","additionalProperties":false,"properties":{"kind":{"const":"text"},"text":{"type":"string"}}},
            {"type":"object","additionalProperties":false,"properties":{"only":{"enum":["a"]},"is":{"type":"string"}}}]}"#);
    let pruned = |text: &str| {
        let mut value = jsjson::parse(text).unwrap();
        set.prune("one", &mut value);
        value.to_json()
    };
    assert_eq!(pruned(r#"{"kind":"text","text":"t","new":1}"#), r#"{"kind":"text","text":"t"}"#);
    assert_eq!(pruned(r#"{"kind":"gone","at":"t","new":1}"#), r#"{"kind":"gone","at":"t"}"#);
    assert_eq!(pruned(r#"{"at":"t","new":1}"#), r#"{"at":"t"}"#, "a member with choices may be absent");
}

/// A member another alternative names is not unknown: the contract refuses the mixture.
#[test]
fn keeps_what_any_alternative_of_a_one_of_names() {
    let set = one(r#"{"oneOf":[
            {"type":"object","additionalProperties":false,"properties":{"do":{"const":"go"},"to":{"$ref":"one.json"}}},
            {"type":"object","additionalProperties":false,"properties":{"do":{"const":"say"},"text":{"type":"string"}}}]}"#);
    let mut value = jsjson::parse(r#"{"x":1,"do":"go","to":{"text":"t","y":2},"text":"t"}"#).unwrap();
    assert!(set.prune("one", &mut value));
    assert_eq!(value.to_json(), r#"{"do":"go","to":{"text":"t"},"text":"t"}"#);
    assert!(!set.prune("one", &mut value));
}

#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Held {
    #[serde(skip_serializing_if = "Nullable::is_absent")]
    revision: Nullable<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tools: Option<Record<String>>,
}

#[test]
fn keeps_absent_null_and_a_value_apart() {
    for text in ["{}", r#"{"revision":null}"#, r#"{"revision":3}"#] {
        let held: Held = jsjson::decode(text.as_bytes()).unwrap();
        assert_eq!(jsjson::encode(&held).unwrap(), text);
    }
    assert_eq!(Nullable::Value(4).get(), Some(&4));
    assert_eq!(Nullable::<i64>::Null.get(), None);
}

/// The order can carry meaning: declared language tools come first on the PATH in their order.
#[test]
fn a_record_keeps_the_order_the_json_states() {
    for (text, want) in [
        (
            r#"{"tools":{"python":"3.14","node":"26","go":"1.27"}}"#,
            r#"{"tools":{"python":"3.14","node":"26","go":"1.27"}}"#,
        ),
        ("{}", "{}"),
        (r#"{"tools":{}}"#, r#"{"tools":{}}"#),
        // JSON.parse keeps a repeated key where it first appeared, with its last value.
        (r#"{"tools":{"a":"1","b":"2","a":"3"}}"#, r#"{"tools":{"a":"3","b":"2"}}"#),
    ] {
        let held: Held = jsjson::decode(text.as_bytes()).unwrap();
        assert_eq!(jsjson::encode(&held).unwrap(), want);
    }
    assert!(jsjson::decode::<Held>(br#"{"tools":["a"]}"#).is_err(), "a list read as a record");

    let mut record = Record::from([("a", 1), ("b", 2)]);
    record.set("a", 3);
    record.set("c", 4);
    assert_eq!(record, Record::from([("a", 3), ("b", 2), ("c", 4)]));
    assert_ne!(record, Record::from([("b", 2), ("a", 3), ("c", 4)]));
    assert_eq!(record.get("b"), Some(&2));
}

mod directly {
    #[derive(Debug, serde::Deserialize, serde::Serialize)]
    #[serde(rename_all = "camelCase")]
    pub struct Step {
        pub step_id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub after: Option<Box<Step>>,
        #[serde(default)]
        pub steps: Vec<Step>,
    }
}

mod once {
    #[derive(Debug, serde::Deserialize, serde::Serialize)]
    #[serde(rename_all = "camelCase", remote = "Self")]
    pub struct Step {
        pub step_id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub after: Option<Box<Step>>,
        #[serde(default)]
        pub steps: Vec<Step>,
    }

    schemaset::once! { Step }
}

/// A type whose reading is compiled once reads and writes what it would with serde's traits derived, and refuses the same
/// for the same reason, at every depth.
#[test]
fn a_type_read_by_one_function_reads_as_a_derived_one() {
    let texts = [
        r#"{"stepId":"a"}"#,
        r#"{"stepId":"a","after":null,"steps":[],"unknown":1}"#,
        r#"{"stepId":"a","after":{"stepId":"\ud800b"},"steps":[{"stepId":"c","steps":[{"stepId":"d"}]},{"stepId":"e"}]}"#,
        r#"{}"#,
        r#"null"#,
        r#"[]"#,
        r#"["a"]"#,
        r#"["a",null,[],4]"#,
        r#""a""#,
        r#"{"stepId":null}"#,
        r#"{"stepId":"a","after":{"stepId":1}}"#,
        r#"{"stepId":"a","steps":[{"stepId":"b"},{"steps":[]}]}"#,
        r#"{"stepId":"a","steps":[null]}"#,
    ];
    for text in texts {
        let directly = jsjson::decode::<directly::Step>(text.as_bytes());
        let once = jsjson::decode::<once::Step>(text.as_bytes());
        assert_eq!(format!("{once:?}"), format!("{directly:?}"), "{text}");
        let written = |value: Result<String, _>| value.unwrap();
        if let (Ok(directly), Ok(once)) = (directly, once) {
            assert_eq!(written(jsjson::encode(&once)), written(jsjson::encode(&directly)), "{text}");
        }
    }
}

/// Another deserializer than the server's own hands nothing over, so the value is read from it as any other is.
#[test]
fn a_type_read_by_one_function_takes_any_deserializer() {
    use serde::de::value::{Error, MapDeserializer};

    let read = |name| {
        let members = MapDeserializer::<_, Error>::new([(name, "a")].into_iter());
        <once::Step as Deserialize>::deserialize(members)
    };
    assert_eq!(read("stepId").unwrap().step_id, "a");
    assert_eq!(read("other").unwrap_err().to_string(), "missing field `stepId`");
}
