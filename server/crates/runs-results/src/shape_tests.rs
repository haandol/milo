use std::collections::VecDeque;
use std::fs;

use jsjson::{Object, Value, obj};

use crate::ordered_candidate;
use crate::shape::SHAPES_JSON;

/// Where the runtime contract's documents are.
const CONTRACT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../cruntime/schema");
const EMBEDDED: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/data/candidate_shape.json");

/// The shapes of the candidate document and of every document it refers to.
struct Derived {
    shapes: Object,
    /// The names of the documents that were referred to.
    referred: VecDeque<String>,
}

impl Derived {
    fn from_contract() -> Derived {
        let mut derived = Derived { shapes: Object::new(), referred: VecDeque::from(["candidate".to_owned()]) };
        while let Some(name) = derived.referred.pop_front() {
            if derived.shapes.has(&name) {
                continue;
            }
            // A document that refers to itself finds its place taken.
            derived.shapes.set(&name, Value::Null);
            let document = fs::read(format!("{CONTRACT}/{name}.json")).expect("a document of the contract");
            let shape = derived.shape(&jsjson::parse_bytes(&document).expect("a JSON document"));
            derived.shapes.set(&name, shape);
        }
        derived
    }

    fn shape(&mut self, schema: &Value) -> Value {
        let Some(schema) = schema.as_object() else { return Value::Null };
        if let Some(reference) = schema.string("$ref") {
            let name = reference.strip_suffix(".json").unwrap_or(reference).to_string();
            self.referred.push_back(name.clone());
            obj! { "ref" => name }.into()
        } else if let Some(alternatives) = schema.array("oneOf").or_else(|| schema.array("anyOf")) {
            let shapes: Value = alternatives.iter().map(|alternative| self.shape(alternative)).collect();
            obj! { "union" => shapes }.into()
        } else if let Some(constant) = schema.get("const") {
            obj! { "const" => constant }.into()
        } else if let Some(item) = schema.get("items") {
            obj! { "array" => self.shape(item) }.into()
        } else if let Some(properties) = schema.object("properties") {
            let members: Value =
                properties.iter().map(|(key, property)| self.member(key.into(), property)).collect();
            obj! { "object" => members }.into()
        } else {
            Value::Null
        }
    }

    fn member(&mut self, key: Value, property: &Value) -> Value {
        let mut member = vec![key, self.shape(property)];
        member.extend(property.as_object().and_then(|property| property.get("default")).cloned());
        member.into()
    }
}

/// With `MILO_UPDATE_SHAPES=1` the embedded file is written anew instead.
#[test]
fn the_embedded_shapes_are_the_contracts() {
    let derived = format!("{}\n", Derived::from_contract().shapes.to_json());
    if std::env::var_os("MILO_UPDATE_SHAPES").is_some_and(|value| value == "1") {
        fs::write(EMBEDDED, derived).expect("the written shapes");
        return;
    }
    assert!(SHAPES_JSON == derived, "{EMBEDDED} is not the contract's: run this test with MILO_UPDATE_SHAPES=1");
}

#[test]
fn a_candidate_is_put_in_the_contracts_order_with_its_defaults() {
    let candidate = r#"{"scopeChanged":false,"summary":"s","checks":[{"summary":"","status":"passed","durationMs":1,"exitCode":0,"command":["x"],"name":"test"}],"changes":[{"encoding":"utf8","content":"a","path":"a.md"}],"kind":"change"}"#;
    let ordered = r#"{"kind":"change","changes":[{"path":"a.md","content":"a","encoding":"utf8","executable":false}],"checks":[{"name":"test","command":["x"],"exitCode":0,"status":"passed","durationMs":1,"summary":""}],"summary":"s","scopeChanged":false}"#;
    let candidate = jsjson::parse(candidate).unwrap();
    assert_eq!(ordered_candidate(candidate.as_object().unwrap()).to_json(), ordered);
}
