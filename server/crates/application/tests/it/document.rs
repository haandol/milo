//! The API document a user's agent builds a screen from, `contracts/http/openapi.yaml`.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::LazyLock;

use jsjson::{JsStr, Object, Value, arr, obj};
use schemaset::{Invalid, Rule, Set};
use yaml::{Content, Documents, NodeId};

pub static DOCUMENT: LazyLock<Document> = LazyLock::new(Document::read);

pub struct Document {
    /// The operations by route, as the application names one: `GET /api/projects/:projectId`.
    pub operations: BTreeMap<String, Operation>,
    /// The schemas of the document and those of `contracts/` that it refers to.
    schemas: Set,
}

pub struct Operation {
    pub id: String,
    pub method: String,
    pub path: String,
    /// The least role a caller needs.
    pub role: String,
    /// What is checked beyond the role.
    pub has_authority: bool,
    pub is_agents: bool,
    pub takes_body: bool,
    /// The successful answers by status, and whether each has a JSON body.
    pub answers: BTreeMap<u16, bool>,
}

impl Document {
    fn read() -> Document {
        let contracts = apitest::repository().join("contracts");
        let text = fs::read(contracts.join("http/openapi.yaml")).expect("the API document");
        let documents = yaml::parse(&text, 100).expect("YAML");
        let document = value(&documents, documents.roots[0]);
        let components = Components(object(document.member("components").member("schemas")));
        let named = |(name, schema)| (format!("http/components.{name}"), components.document(schema));
        let mut schemas: Vec<(String, String)> = components.0.iter().map(named).collect();
        let mut operations = BTreeMap::new();
        for (path, methods) in object(document.member("paths")).iter() {
            for (method, operation) in object(methods).iter() {
                let operation = Operation::read(
                    &method.to_string(),
                    &path.to_string(),
                    object(operation),
                    &components,
                    &mut schemas,
                );
                operations.insert(format!("{} {}", operation.method, pattern(&operation.path)), operation);
            }
        }
        add_contracts(&mut schemas, &contracts, "");
        Document { operations, schemas: Set::new(schemas, RULES) }
    }

    pub fn check_request(&self, operation: &Operation, body: &str) -> Result<(), Invalid> {
        self.schemas.validate(&format!("http/{}.request", operation.id), body.as_bytes())
    }

    /// Checks the body of an answer that has one.
    pub fn check_answer(&self, operation: &Operation, status: u16, body: &str) -> Result<(), Invalid> {
        self.schemas.validate(&format!("http/{}.{status}", operation.id), body.as_bytes())
    }
}

impl Operation {
    fn read(
        method: &str,
        path: &str,
        stated: &Object,
        components: &Components<'_>,
        schemas: &mut Vec<(String, String)>,
    ) -> Operation {
        let id = stated.text("operationId");
        let mut add = |part: &str, content: &Value| {
            let schema = content.member("content").member("application/json").member("schema");
            if !schema.is_undefined() {
                schemas.push((format!("http/{id}.{part}"), components.document(schema)));
            }
            !schema.is_undefined()
        };
        let takes_body = add("request", stated.member("requestBody"));
        let mut answers = BTreeMap::new();
        for (status, answer) in object(stated.member("responses")).iter() {
            // `default` is every failure.
            if let Ok(status) = status.to_string().parse::<u16>() {
                answers.insert(status, add(&status.to_string(), answer));
            }
        }
        Operation {
            method: method.to_uppercase(),
            path: path.to_owned(),
            role: stated.text("x-milo-role"),
            has_authority: stated.has("x-milo-authority"),
            is_agents: stated.truthy("x-milo-agent"),
            takes_body,
            answers,
            id,
        }
    }

    /// The method and the path with `{}` for each parameter.
    pub fn name(&self) -> String {
        format!("{} {}", self.method, with_parameters(&self.path, |_| "{}".to_owned()))
    }
}

/// The path as a route is registered: `:id` for `{id}`.
fn pattern(path: &str) -> String {
    with_parameters(path, |name| format!(":{name}"))
}

/// The path with something else in the place of each `{name}`.
pub fn with_parameters(path: &str, replaced: impl Fn(&str) -> String) -> String {
    let segments = path.split('/').map(|segment| {
        let name = segment.strip_prefix('{').and_then(|segment| segment.strip_suffix('}'));
        name.map_or_else(|| segment.to_owned(), &replaced)
    });
    segments.collect::<Vec<String>>().join("/")
}

/// The rules of the document's schemas for which the set has no keyword.
const RULES: &[(&str, Rule)] = &[("uniqueItems", are_unique), ("email", is_address)];

fn are_unique(value: &Value) -> bool {
    let items = value.as_array().unwrap_or_default();
    items.iter().enumerate().all(|(at, item)| !items[..at].contains(item))
}

fn is_address(value: &Value) -> bool {
    let address = value.as_js().map(ToString::to_string);
    address.is_none_or(|address| {
        address.split_once('@').is_some_and(|(name, host)| !name.is_empty() && !host.is_empty())
    })
}

/// The schemas of the document's components by name.
struct Components<'a>(&'a Object);

impl Components<'_> {
    /// The schema as a document of the set. Its references name whole documents, since the set has one for each component
    /// and for each member of a record, and its keywords are the set's own.
    fn document(&self, schema: &Value) -> String {
        self.rewritten(schema).to_json()
    }

    fn rewritten(&self, schema: &Value) -> Value {
        match schema {
            Value::Array(items) => items.iter().map(|item| self.rewritten(item)).collect(),
            Value::Object(members) => {
                let keyword = |(name, member): (&JsStr, &Value)| {
                    let text = member.as_js().map(ToString::to_string);
                    match (&*name.to_string(), text.as_deref()) {
                        // How a text is read says nothing of which texts are valid.
                        ("contentEncoding" | "contentMediaType", Some(_)) => None,
                        ("$ref", Some(reference)) => Some(("$ref".into(), whole_reference(reference).into())),
                        ("format", Some("email")) => Some(("x-milo-rules".into(), arr!["email"])),
                        ("uniqueItems", _) => Some(("x-milo-rules".into(), arr!["uniqueItems"])),
                        ("unevaluatedProperties", _) => Some((
                            "propertyNames".into(),
                            obj! { "enum" => self.names(members.member("allOf")) }.into(),
                        )),
                        _ => Some((name.to_owned(), self.rewritten(member))),
                    }
                };
                members.iter().filter_map(keyword).collect::<Object>().into()
            }
            value => value.clone(),
        }
    }

    /// The members that the parts of a schema name.
    fn names(&self, parts: &Value) -> Vec<Value> {
        let properties = |part: &Value| {
            let reference = part.member("$ref").as_js().map(ToString::to_string);
            let component =
                reference.as_deref().and_then(|reference| reference.strip_prefix("#/components/schemas/"));
            let part = component.map_or(part, |name| self.0.member(name));
            object(part.member("properties")).iter().map(|(name, _)| name.to_owned().into()).collect::<Vec<Value>>()
        };
        parts.as_array().expect("the parts of a schema").iter().flat_map(properties).collect()
    }
}

fn whole_reference(reference: &str) -> String {
    if let Some(component) = reference.strip_prefix("#/components/schemas/") {
        return format!("components.{component}.json");
    }
    match reference.split_once(".json#/properties/") {
        Some((record, member)) => format!("{record}.{member}.json"),
        None => reference.to_owned(),
    }
}

/// Adds the schemas in this directory of `contracts/` and below it, each by its path, and those of their members.
fn add_contracts(schemas: &mut Vec<(String, String)>, directory: &Path, name: &str) {
    for entry in fs::read_dir(directory).expect("a directory of contracts") {
        let entry = entry.expect("a contract").path();
        let file = entry.file_name().and_then(|file| file.to_str()).expect("a file's name");
        if entry.is_dir() {
            add_contracts(schemas, &entry, &format!("{name}{file}/"));
        } else if let Some(document) = file.strip_suffix(".json") {
            let text = fs::read_to_string(&entry).expect("a contract's text");
            let schema = jsjson::parse(&text).expect("a contract");
            let members = schema.member("properties").as_object().into_iter().flat_map(Object::iter);
            schemas
                .extend(members.map(|(member, schema)| (format!("{name}{document}.{member}"), schema.to_json())));
            schemas.push((format!("{name}{document}"), text));
        }
    }
}

fn object(value: &Value) -> &Object {
    value.as_object().expect("an object of the API document")
}

fn value(documents: &Documents, node: NodeId) -> Value {
    let node = &documents[node];
    match &node.content {
        Content::Scalar { value, .. } => match node.resolved_tag() {
            Some("!!null") => Value::Null,
            Some("!!bool" | "!!int" | "!!float") => {
                jsjson::parse(value).expect("a value that JSON writes the same")
            }
            _ => value.into(),
        },
        Content::Sequence { items, .. } => items.iter().map(|item| self::value(documents, *item)).collect(),
        Content::Mapping { pairs, .. } => {
            let member = |(name, member): &(NodeId, NodeId)| {
                let Content::Scalar { value: name, .. } = &documents[*name].content else {
                    panic!("a name is a text")
                };
                (name.as_str(), value(documents, *member))
            };
            pairs.iter().map(member).collect::<Object>().into()
        }
        Content::Alias { target, .. } => value(documents, *target),
    }
}
