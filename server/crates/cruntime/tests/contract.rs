use cruntime::*;
use jsjson::Value;
use schemaset::Invalid;

const REVISION: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

#[test]
fn accepts_and_refuses_runtime_control() {
    let control = |start: &str| format!(r#"{{{start},"expectedRevision":"{REVISION}"}}"#);
    let probe: RuntimeControl = decode(control(r#""version":1,"operation":"probe""#).as_bytes()).unwrap();
    assert_eq!(probe.operation, "probe");
    for text in [
        control(r#""version":1,"operation":"explode""#),
        control(r#""version":2,"operation":"probe""#),
        control(r#""extra":true,"version":1,"operation":"probe""#),
        "{".to_owned(),
    ] {
        assert!(validate("runtimeControl", text.as_bytes()).is_err(), "{text}");
    }
}

/// A whole number is an integer however it is written, to the contract and to the type.
#[test]
fn reads_every_form_of_a_whole_number() {
    for rounds in ["2", "2.0", "2e0", "20E-1"] {
        let text = format!(r#"{{"activeMs":60000,"rounds":{rounds}}}"#);
        assert_eq!(decode::<Limits>(text.as_bytes()).unwrap().rounds, 2, "{rounds}");
    }
    assert!(decode::<Limits>(br#"{"activeMs":60000,"rounds":2.5}"#).is_err());
}

fn schemas() -> Vec<(String, Value)> {
    std::fs::read_dir("schema")
        .unwrap()
        .map(|entry| {
            let path = entry.unwrap().path();
            let name = path.file_stem().unwrap().to_str().unwrap().to_owned();
            (name, jsjson::parse_bytes(&std::fs::read(path).unwrap()).unwrap())
        })
        .collect()
}

#[test]
fn every_document_compiles() {
    let schemas = schemas();
    assert!(schemas.len() > 60);
    for (name, _) in schemas {
        let verdict = validate(&name, b"{}");
        assert!(!matches!(verdict, Err(Invalid::Contract(_))), "{verdict:?}");
    }
}

/// The integer keyword of the schema at a path, a list of the keys to follow; a nullable value's alternatives are
/// followed into the one that has the next key.
fn keyword_at(node: &Value, keyword: &str, path: &[&str]) -> Option<usize> {
    let object = node.as_object()?;
    let found = match path {
        [] => object.number(keyword).map(|number| number as usize),
        [next, rest @ ..] => object.get(next).and_then(|next| keyword_at(next, keyword, rest)),
    };
    found.or_else(|| object.array("anyOf")?.iter().find_map(|one| keyword_at(one, keyword, path)))
}

/// The bounds are the ones the contract documents state, at the place each one bounds, so the constants cannot drift
/// from the schema.
#[test]
fn limits_match_the_contract_documents() {
    let schemas = schemas();
    let report = |rest: &[&'static str]| [&["properties", "uiReport"], rest].concat();
    let steps = report(&["properties", "results", "items", "properties", "candidate", "properties", "steps"]);
    let png = report(&["properties", "screens", "items", "properties", "png"]);
    for (document, keyword, path, want) in [
        ("runtimeWorkInput", "maxItems", vec!["properties", "evaluationUiTests"], UI_TESTS_MAX),
        ("runtimeWorkResult", "maxItems", report(&["properties", "tests"]), UI_TESTS_MAX),
        ("runtimeWorkResult", "maxItems", report(&["properties", "results"]), UI_TESTS_MAX),
        ("uiTest", "maxItems", vec!["properties", "steps"], UI_TEST_STEPS_MAX),
        ("runtimeWorkResult", "maxItems", steps, UI_TEST_STEPS_MAX + UI_LOGIN_STEPS_MAX),
        ("runtimeWorkResult", "maxItems", report(&["properties", "screens"]), UI_SCREENS_MAX),
        ("runtimeWorkResult", "maxLength", png, UI_SCREEN_BASE64_MAX),
    ] {
        let (_, schema) = schemas.iter().find(|(name, _)| name == document).unwrap();
        assert_eq!(keyword_at(schema, keyword, &path), Some(want), "{keyword} at {path:?} of {document}");
    }
    // The largest capture's base64 holds PREVIEW_MAX_BYTES and no byte more.
    assert!((0..4).contains(&(UI_SCREEN_BASE64_MAX as i64 - PREVIEW_MAX_BYTES as i64 * 4 / 3)));

    let start = &schemas.iter().find(|(name, _)| name == "runtimeStart").unwrap().1;
    for (property, want) in [("bytes", INPUT_MAX_BYTES), ("maxBytes", OUTPUT_MAX_BYTES)] {
        assert!(has_maximum(start, property, want), "no {property} with maximum {want}");
    }
}

/// Whether any property of the name in the schema has the maximum.
fn has_maximum(node: &Value, property: &str, maximum: usize) -> bool {
    match node {
        Value::Object(object) => {
            let own = object.object("properties").and_then(|properties| properties.object(property));
            own.and_then(|own| own.number("maximum")) == Some(maximum as f64)
                || object.values().any(|child| has_maximum(child, property, maximum))
        }
        Value::Array(items) => items.iter().any(|child| has_maximum(child, property, maximum)),
        _ => false,
    }
}

/// The provider refuses a structured output schema whose maxLength is over 10,000.
#[test]
fn serves_every_answer_schema_without_what_a_structured_output_refuses() {
    fn walk(name: &str, node: &Value) {
        match node {
            Value::Object(object) => {
                assert!(object.number("maxLength").is_none_or(|most| most <= 10_000.0), "{name}");
                for rule in ["x-milo-rules", "if", "then", "else", "not", "allOf"] {
                    assert!(!object.has(rule), "{name} carries the rule keyword {rule}");
                }
                object.values().for_each(|child| walk(name, child));
            }
            Value::Array(items) => items.iter().for_each(|child| walk(name, child)),
            _ => {}
        }
    }
    let kinds = ["baseline", "ontology", "analysis", "decision", "change", "review"];
    let mut names: Vec<String> =
        ["planOutput", "evaluationProbesOutput", "evaluationVerdict", "pullReview"].map(String::from).into();
    names.extend(kinds.iter().flat_map(|kind| [format!("candidate-{kind}"), format!("workflowStep-{kind}")]));
    for name in names {
        let schema = answer_schema(&name).unwrap();
        assert_eq!(schema.as_object().unwrap().text("type"), "object", "{name}");
        walk(&name, &schema);
    }
    assert!(answer_schema("unknown").is_err());
}

fn urls(text: &str) -> bool {
    keeps_rule("httpsWithoutCredentials", &text.into())
}

#[test]
fn keeps_the_rules_code_states() {
    for text in ["https://jira.example.com", "HTTPS://jira.example.com:8443/base", "https://:@h/"] {
        assert!(urls(text), "{text}");
    }
    for text in
        ["http://h", "https://", "https:///a", "https://user@h", "https://u:p@h/", "ftp://h", "h", "https://h\n"]
    {
        assert!(!urls(text), "{text}");
    }
    let zone = |zone: &str| keeps_rule("timeZone", &jsjson::obj! { "timezone" => zone }.into());
    for name in ["Asia/Seoul", "utc", "+05:30", "-0730", "+09"] {
        assert!(zone(name), "{name}");
    }
    for name in ["", "Local", "Mars/Base", "+24:00", "+9", "+05:60", "+05:3", "05:30"] {
        assert!(!zone(name), "{name}");
    }
    let keeps = |rule: &str, text: &str| keeps_rule(rule, &jsjson::parse(text).unwrap());
    assert!(keeps("earlierCalls", r#"[{},{"earlier":{"call":0}},{"earlier":{"call":1}}]"#));
    for text in [
        r#"[{"earlier":{"call":0}}]"#,
        r#"[{},{"earlier":{"call":1}}]"#,
        r#"[{},{"earlier":{}}]"#,
        r#"[{},{"earlier":{"call":0.5}}]"#,
    ] {
        assert!(!keeps("earlierCalls", text), "{text}");
    }
    let whole = r#"{"sourceDigest":"d","inputs":["a","b"],"inputArtifacts":[{"id":"a"},{"id":"b"}],"outputs":[],"outputArtifacts":[]}"#;
    assert!(keeps("observationArtifacts", whole) && keeps("observationArtifacts", r#"{"inputs":["a"]}"#));
    for (from, to) in [
        (r#""sourceDigest":"d","#, ""),
        (r#"[{"id":"a"},{"id":"b"}]"#, r#"[{"id":"b"},{"id":"a"}]"#),
        (r#"[{"id":"a"},{"id":"b"}]"#, r#"[{"id":"a"}]"#),
        (r#","outputArtifacts":[]"#, ""),
    ] {
        assert!(!keeps("observationArtifacts", &whole.replace(from, to)), "{from} -> {to}");
    }
    assert!(!keeps("observationArtifacts", &whole.replace('b', "a")), "an id bound twice");
}

/// The schema of a named document.
fn schema<'a>(schemas: &'a [(String, Value)], name: &str) -> &'a Value {
    &schemas.iter().find(|(known, _)| known == name).unwrap_or_else(|| panic!("no document {name}")).1
}

/// Goes through a schema, the documents it references included, and answers how many objects it states. Each states
/// every member it has or is a record, whose keys are data, so pruning an input leaves out exactly what the contract
/// does not define.
fn closed_objects(schemas: &[(String, Value)], name: &str, node: &Value, seen: &mut Vec<String>) -> usize {
    let Some(object) = node.as_object() else { return 0 };
    let mut count = 0;
    if let Some(reference) = object.string("$ref") {
        let next = reference.lossy().trim_end_matches(".json").to_owned();
        if !seen.contains(&next) {
            seen.push(next.clone());
            count += closed_objects(schemas, &next, schema(schemas, &next), seen);
        }
    }
    let properties = object.object("properties");
    if properties.is_some() || object.string("type").is_some_and(|kind| kind == "object") {
        count += 1;
        let closed = object.bool("additionalProperties") == Some(false);
        let record = properties.is_none() && object.object("additionalProperties").is_some();
        assert!(closed || record, "{name} takes unknown members: {}", node.to_json());
    }
    for keyword in ["allOf", "if", "then", "else"] {
        let states_members = object.get(keyword).is_some_and(|node| node.to_json().contains("\"properties\""));
        assert!(!states_members, "{name} states members under {keyword}, which pruning ignores");
    }
    let alternatives = ["anyOf", "oneOf"].iter().flat_map(|keyword| object.array(keyword).unwrap_or_default());
    let members = properties.into_iter().flat_map(|properties| properties.values());
    let items = [object.member("items"), object.member("additionalProperties")];
    for next in alternatives.chain(members).chain(items) {
        count += closed_objects(schemas, name, next, seen);
    }
    count
}

#[test]
fn every_input_document_forbids_unknown_members() {
    let schemas = schemas();
    for (name, objects) in [("runtimeInput", 100), ("runtimeWorkInput", 100), ("discardHook", 2)] {
        let count = closed_objects(&schemas, name, schema(&schemas, name), &mut vec![name.to_owned()]);
        assert!(count >= objects, "{name} has only {count} objects");
    }
}

#[test]
fn prunes_an_input_and_nothing_it_defines() {
    let mut step = jsjson::parse(
        r#"{"x":1,"action":"fill","target":{"by":"role","role":"textbox","name":"n","x":1},"value":{"from":"text","text":"t","x":1}}"#,
    )
    .unwrap();
    prune("uiStep", &mut step);
    assert_eq!(
        step.to_json(),
        r#"{"action":"fill","target":{"by":"role","role":"textbox","name":"n"},"value":{"from":"text","text":"t"}}"#
    );
    // Which of the alternatives a mixture meant is not guessed: the contract refuses it.
    let mut mixed = jsjson::parse(r#"{"action":"goto","route":"/","key":"Enter"}"#).unwrap();
    prune("uiStep", &mut mixed);
    assert_eq!(mixed.to_json(), r#"{"action":"goto","route":"/","key":"Enter"}"#);
    assert!(check("uiStep", &mixed).is_err());
}
