//! Reads a JSON Schema document into the checks it states.

use std::sync::Arc;

use indexmap::IndexMap;
use jsjson::{JsStr, JsString, Object, Value};

use crate::{Rule, Set};

/// What one schema states. A keyword the contracts do not use is refused when its document compiles, so a keyword
/// added to one cannot go unchecked.
#[derive(Default)]
pub struct Node {
    /// The schema `false`.
    pub never: bool,
    /// The place in the set of the document `$ref` names.
    pub reference: Option<usize>,
    pub types: Option<Types>,
    pub properties: IndexMap<JsString, Node>,
    pub required: Vec<JsString>,
    pub additional: Option<Box<Node>>,
    pub property_names: Option<Box<Node>>,
    pub max_properties: Option<usize>,
    pub items: Option<Box<Node>>,
    pub contains: Option<Box<Node>>,
    pub min_items: Option<usize>,
    pub max_items: Option<usize>,
    pub min_length: Option<usize>,
    pub max_length: Option<usize>,
    pub pattern: Option<Arc<Pattern>>,
    pub uri: bool,
    pub minimum: Option<f64>,
    pub maximum: Option<f64>,
    pub exclusive_minimum: Option<f64>,
    pub constant: Option<Value>,
    pub choices: Option<Vec<Value>>,
    pub all_of: Vec<Node>,
    pub any_of: Vec<Node>,
    pub one_of: Vec<Node>,
    pub not: Option<Box<Node>>,
    pub condition: Option<Box<Node>>,
    pub then: Option<Box<Node>>,
    pub otherwise: Option<Box<Node>>,
    pub rules: Vec<(String, Check)>,
}

/// How a rule named in `x-milo-rules` is checked.
pub enum Check {
    Named(Rule),
    /// The schema's `minLength` and `maxLength` count a string's UTF-16 code units, as JavaScript's `length` does,
    /// where JSON Schema counts its code points. A string within the UTF-16 bounds is within the code-point bounds
    /// too, so the two keep the bounds together.
    Utf16Length,
}

/// The JSON types a schema allows, one bit each.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Types(u8);

impl Types {
    const NAMES: [&str; 7] = ["null", "boolean", "string", "array", "object", "number", "integer"];

    fn named(name: &str) -> Option<Types> {
        // A number is an integer or not, so "number" is both bits.
        let place = Types::NAMES.iter().position(|known| *known == name)?;
        Some(Types(if name == "number" { 0b110_0000 } else { 1 << place }))
    }

    /// The type of a value: every number without a fraction is an integer.
    pub fn of(value: &Value) -> Types {
        Types(match value {
            Value::Null | Value::Undefined => 1,
            Value::Bool(_) => 1 << 1,
            Value::String(_) => 1 << 2,
            Value::Array(_) => 1 << 3,
            Value::Object(_) | Value::Raw(_) => 1 << 4,
            Value::Number(number) if number.fract() == 0.0 => 1 << 6,
            Value::Number(_) => 1 << 5,
        })
    }

    pub fn allow(self, other: Types) -> bool {
        self.0 & other.0 != 0
    }
}

impl std::fmt::Display for Types {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut names: Vec<&str> = Types::NAMES
            .iter()
            .enumerate()
            .filter(|(place, _)| self.0 >> place & 1 == 1)
            .map(|(_, name)| *name)
            .collect();
        if names.ends_with(&["number", "integer"]) {
            names.pop();
        }
        f.write_str(&names.join(" or "))
    }
}

/// An ECMAScript regular expression with the unicode flag.
pub enum Pattern {
    Linear(regex::Regex),
    /// One with lookahead.
    Backtracking(fancy_regex::Regex),
}

impl Pattern {
    fn new(source: &str) -> Result<Pattern, String> {
        let translated = js::translate(source, false, false)?;
        if source.contains("(?=") || source.contains("(?!") || source.contains("(?<") {
            fancy_regex::Regex::new(&translated).map(Pattern::Backtracking).map_err(|error| error.to_string())
        } else {
            regex::Regex::new(&translated).map(Pattern::Linear).map_err(|error| error.to_string())
        }
    }

    pub fn matches(&self, text: &str) -> bool {
        match self {
            Pattern::Linear(pattern) => pattern.is_match(text),
            // An expression that gives up has not matched.
            Pattern::Backtracking(pattern) => pattern.is_match(text).unwrap_or(false),
        }
    }
}

impl Node {
    /// Adds the documents the node references to `into`.
    pub fn references(&self, into: &mut Vec<usize>) {
        into.extend(self.reference);
        let one = [
            &self.additional,
            &self.property_names,
            &self.items,
            &self.contains,
            &self.not,
            &self.condition,
            &self.then,
            &self.otherwise,
        ];
        for node in one.into_iter().flatten() {
            node.references(into);
        }
        for node in self.all_of.iter().chain(&self.any_of).chain(&self.one_of).chain(self.properties.values()) {
            node.references(into);
        }
    }
}

/// Compiles the document at `name`.
pub fn document(set: &Set, name: &str, text: &str) -> Result<Node, String> {
    let value = jsjson::parse(text).map_err(|error| format!("not JSON: {error}"))?;
    let directory = name.rsplit_once('/').map_or("", |(directory, _)| directory);
    Compiler { set, directory }.node(&value)
}

struct Compiler<'a> {
    set: &'a Set,
    directory: &'a str,
}

impl Compiler<'_> {
    fn node(&self, schema: &Value) -> Result<Node, String> {
        let schema = match schema {
            Value::Bool(allowed) => return Ok(Node { never: !allowed, ..Node::default() }),
            Value::Object(schema) => schema,
            _ => return Err("a schema is an object or a boolean".into()),
        };
        let mut node = Node::default();
        for (keyword, value) in schema.iter() {
            let keyword = keyword.to_str().unwrap_or_default();
            self.keyword(&mut node, keyword, value, schema).map_err(|error| format!("{keyword}: {error}"))?;
        }
        Ok(node)
    }

    fn keyword(&self, node: &mut Node, keyword: &str, value: &Value, schema: &Object) -> Result<(), String> {
        match keyword {
            "$schema" | "$id" | "title" | "description" | "default" => {}
            "$ref" => node.reference = Some(self.reference(value)?),
            "type" => {
                let names = match value {
                    Value::Array(names) => names.as_slice(),
                    name => std::slice::from_ref(name),
                };
                let mut types = 0;
                for name in names {
                    let name = name.as_js().and_then(JsStr::to_str).unwrap_or_default();
                    types |= Types::named(name).ok_or("an unknown type")?.0;
                }
                node.types = Some(Types(types));
            }
            "properties" => {
                for (name, schema) in value.as_object().ok_or("not an object")?.iter() {
                    let property = self.node(schema).map_err(|error| format!("{name}: {error}"))?;
                    node.properties.insert(name.to_owned(), property);
                }
            }
            "required" => {
                for name in value.as_array().ok_or("not a list")? {
                    node.required.push(name.as_js().ok_or("not a list of names")?.to_owned());
                }
            }
            "additionalProperties" => node.additional = self.one(value)?,
            "propertyNames" => node.property_names = self.one(value)?,
            "items" => node.items = self.one(value)?,
            "contains" => node.contains = self.one(value)?,
            "not" => node.not = self.one(value)?,
            "if" => node.condition = self.one(value)?,
            "then" => node.then = self.one(value)?,
            "else" => node.otherwise = self.one(value)?,
            "allOf" => node.all_of = self.every(value)?,
            "anyOf" => node.any_of = self.every(value)?,
            "oneOf" => node.one_of = self.every(value)?,
            "maxProperties" => node.max_properties = Some(count(value)?),
            "minItems" => node.min_items = Some(count(value)?),
            "maxItems" => node.max_items = Some(count(value)?),
            "minLength" => node.min_length = Some(count(value)?),
            "maxLength" => node.max_length = Some(count(value)?),
            "minimum" => node.minimum = Some(value.as_number().ok_or("not a number")?),
            "maximum" => node.maximum = Some(value.as_number().ok_or("not a number")?),
            "exclusiveMinimum" => node.exclusive_minimum = Some(value.as_number().ok_or("not a number")?),
            "const" => node.constant = Some(value.clone()),
            "enum" => node.choices = Some(value.as_array().ok_or("not a list")?.to_vec()),
            "pattern" => {
                let source = value.as_js().and_then(JsStr::to_str).ok_or("not a text")?;
                node.pattern = Some(Arc::new(Pattern::new(source)?));
            }
            "format" => match value.as_js().and_then(JsStr::to_str) {
                Some("uri") => node.uri = true,
                _ => return Err("only the format uri is checked".into()),
            },
            "x-milo-rules" => {
                for name in value.as_array().ok_or("not a list")? {
                    let name = name.as_js().map(ToString::to_string).unwrap_or_default();
                    let check = if let Some((_, rule)) = self.set.rules.iter().find(|(known, _)| *known == name) {
                        Check::Named(*rule)
                    } else if name == "utf16Length" {
                        if !schema.has("minLength") && !schema.has("maxLength") {
                            return Err("utf16Length: the schema has no minLength or maxLength".into());
                        }
                        Check::Utf16Length
                    } else {
                        return Err(format!("contract rule {name:?} is not implemented"));
                    };
                    node.rules.push((name, check));
                }
            }
            _ => return Err("the contract validator does not check this keyword".into()),
        }
        Ok(())
    }

    fn one(&self, schema: &Value) -> Result<Option<Box<Node>>, String> {
        self.node(schema).map(|node| Some(Box::new(node)))
    }

    fn every(&self, schemas: &Value) -> Result<Vec<Node>, String> {
        schemas.as_array().ok_or("not a list")?.iter().map(|schema| self.node(schema)).collect()
    }

    /// The place of the document a reference names. Every document is in the set; a reference to anything else is an
    /// error, never a read of a file or an address.
    fn reference(&self, value: &Value) -> Result<usize, String> {
        let path = value.as_js().and_then(JsStr::to_str).ok_or("not a text")?;
        let missing = || format!("not a contract document: {path}");
        let mut parts: Vec<&str> = self.directory.split('/').filter(|part| !part.is_empty()).collect();
        for part in path.strip_suffix(".json").ok_or_else(missing)?.split('/') {
            match part {
                "." => {}
                ".." => {
                    parts.pop().ok_or_else(missing)?;
                }
                _ => parts.push(part),
            }
        }
        self.set.place(&parts.join("/")).ok_or_else(missing)
    }
}

fn count(value: &Value) -> Result<usize, String> {
    let number = value.as_number().filter(|number| number.fract() == 0.0 && *number >= 0.0);
    number.map(|number| number as usize).ok_or_else(|| "not a count".into())
}
