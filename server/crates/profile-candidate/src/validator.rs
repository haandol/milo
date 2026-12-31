//! Judges JSON values against a schema. The issues, their order, their paths and their messages are those of the
//! validator whose recorded issues people see, with the checks that still run after one failed.

use domain::Bounds;
use jsjson::{JsString, Object, Value};

const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

/// The fields of an object, in the order they are judged and written.
pub(crate) type Shape = Vec<(&'static str, Schema)>;

/// What a value holds beyond its parts. It judges only a value whose parts have no fatal issue.
type Rule<T> = fn(&T) -> Vec<Issue>;

pub(crate) enum Schema {
    Text(Text),
    Boolean,
    Integer(Bounds),
    PositiveInteger,
    OneOf(Vec<&'static str>),
    List {
        item: Box<Schema>,
        length: Length,
        rule: Option<Rule<[Value]>>,
    },
    /// An object of these fields and no other key.
    Object {
        fields: Shape,
        rule: Option<Rule<Object>>,
    },
    /// An object whose keys are names of its own.
    Record {
        value: Box<Schema>,
        rule: Option<Rule<Object>>,
    },
    /// The object of the option its member `key` names.
    Choice {
        key: &'static str,
        options: Shape,
    },
    /// A value one of the schemas takes.
    AnyOf(Vec<Schema>),
    /// A value that may be left out.
    Optional(Box<Schema>),
    /// A value that may be null.
    Nullable(Box<Schema>),
}

#[derive(Default)]
pub(crate) struct Text {
    pub is_trimmed: bool,
    pub length: Length,
    /// What holds for the text, each with the message for a text it does not hold for.
    pub rules: Vec<(fn(&str) -> bool, &'static str)>,
    /// The message for a value that is no text, or too long a one, in place of the validator's own.
    pub refusal: Option<&'static str>,
}

#[derive(Clone, Copy, Default)]
pub(crate) struct Length {
    pub min: Option<usize>,
    pub max: Option<usize>,
}

pub(crate) struct Issue {
    pub path: Vec<JsString>,
    pub message: String,
    /// Whether no rule judges the values that hold this one, since it is not of its type or a list too long to judge.
    is_fatal: bool,
}

impl Issue {
    pub fn new(message: impl Into<String>) -> Issue {
        Issue { path: Vec::new(), message: message.into(), is_fatal: false }
    }

    fn fatal(message: impl Into<String>) -> Issue {
        Issue { is_fatal: true, ..Issue::new(message) }
    }

    fn invalid_type(expected: &str, value: &Value) -> Issue {
        Issue::fatal(format!("Invalid input: expected {expected}, received {}", type_name(value)))
    }

    pub fn at(mut self, key: impl Into<JsString>) -> Issue {
        self.path.insert(0, key.into());
        self
    }
}

/// The type of a value in the messages.
fn type_name(value: &Value) -> &'static str {
    match value {
        Value::Undefined => "undefined",
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(number) if number.is_nan() => "NaN",
        Value::Number(f64::INFINITY) => "Infinity",
        Value::Number(f64::NEG_INFINITY) => "-Infinity",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) | Value::Raw(_) => "object",
    }
}

impl Schema {
    /// Judges a value, undefined for one that is left out, and adds its issues. Answers the value as it is taken:
    /// trimmed, and in the order of the schema. What it answers beside a fatal issue has no meaning.
    pub fn judge(&self, value: &Value, issues: &mut Vec<Issue>) -> Value {
        match self {
            Schema::Text(text) => return text.judge(value, issues),
            Schema::Boolean => {
                if value.as_bool().is_none() {
                    issues.push(Issue::invalid_type("boolean", value));
                }
            }
            Schema::Integer(Bounds { min, max, .. }) => {
                if let Some(number) = judge_integer(value, issues) {
                    if number < *min as f64 {
                        issues.push(Issue::new(format!("Too small: expected number to be >={min}")));
                    }
                    if number > *max as f64 {
                        issues.push(Issue::new(format!("Too big: expected number to be <={max}")));
                    }
                }
            }
            Schema::PositiveInteger => {
                if judge_integer(value, issues).is_some_and(|number| number <= 0.0) {
                    issues.push(Issue::new("Too small: expected number to be >0"));
                }
            }
            Schema::OneOf(options) => {
                if !value.as_js().is_some_and(|text| options.iter().any(|option| text == *option)) {
                    let options = options.join("\"|\"");
                    issues.push(Issue::fatal(format!("Invalid option: expected one of \"{options}\"")));
                }
            }
            Schema::List { item, length, rule } => return judge_list(item, *length, *rule, value, issues),
            Schema::Object { fields, rule } => return judge_object(fields, *rule, value, issues),
            Schema::Record { value: entry, rule } => return judge_record(entry, *rule, value, issues),
            Schema::Choice { key, options } => {
                let Some(object) = value.as_object() else {
                    issues.push(Issue::invalid_type("object", value));
                    return Value::Undefined;
                };
                let name = object.string(key);
                match options.iter().find(|(option, _)| name.is_some_and(|name| name == *option)) {
                    Some((_, schema)) => return schema.judge(value, issues),
                    None => issues.push(Issue::fatal("Invalid input").at(*key)),
                }
            }
            Schema::AnyOf(schemas) => return judge_any(schemas, value, issues),
            Schema::Optional(schema) if !value.is_undefined() => return schema.judge(value, issues),
            Schema::Nullable(schema) if !value.is_null() => return schema.judge(value, issues),
            Schema::Optional(_) | Schema::Nullable(_) => {}
        }
        value.clone()
    }
}

fn is_fatal(issues: &[Issue]) -> bool {
    issues.iter().any(|issue| issue.is_fatal)
}

/// Judges a part of a value: a member, an item or an entry.
fn judge_part(schema: &Schema, key: impl Into<JsString>, part: &Value, issues: &mut Vec<Issue>) -> Value {
    let start = issues.len();
    let taken = schema.judge(part, issues);
    if start < issues.len() {
        let key = key.into();
        issues[start..].iter_mut().for_each(|issue| issue.path.insert(0, key.clone()));
    }
    taken
}

fn judge_rule<T: ?Sized>(rule: Option<Rule<T>>, taken: &T, start: usize, issues: &mut Vec<Issue>) {
    if let Some(rule) = rule
        && !is_fatal(&issues[start..])
    {
        issues.extend(rule(taken));
    }
}

/// The whole number a value is, also one that JavaScript cannot count to; None when it is none.
fn judge_integer(value: &Value, issues: &mut Vec<Issue>) -> Option<f64> {
    let Some(number) = value.as_number().filter(|number| number.is_finite()) else {
        issues.push(Issue::invalid_type("number", value));
        return None;
    };
    if number.fract() != 0.0 {
        issues.push(Issue::fatal("Invalid input: expected int, received number"));
        return None;
    }
    if number > MAX_SAFE_INTEGER {
        issues.push(Issue::new(format!("Too big: expected int to be <={MAX_SAFE_INTEGER}")));
    }
    if number < -MAX_SAFE_INTEGER {
        issues.push(Issue::new(format!("Too small: expected int to be >=-{MAX_SAFE_INTEGER}")));
    }
    Some(number)
}

fn judge_list(
    item: &Schema,
    length: Length,
    rule: Option<Rule<[Value]>>,
    value: &Value,
    issues: &mut Vec<Issue>,
) -> Value {
    let start = issues.len();
    let Some(items) = value.as_array() else {
        issues.push(Issue::invalid_type("array", value));
        length.judge(value, None, issues);
        return Value::Undefined;
    };
    // Nothing else of a list that is too long is judged, nor any rule of the values that hold it.
    if length.max.is_some_and(|max| items.len() > max) {
        length.judge(value, None, issues);
        issues.iter_mut().skip(start).for_each(|issue| issue.is_fatal = true);
        return Value::Undefined;
    }
    let judge_item = |(index, item_value): (usize, _)| judge_part(item, index.to_string(), item_value, issues);
    let taken: Vec<Value> = items.iter().enumerate().map(judge_item).collect();
    length.judge(value, None, issues);
    judge_rule(rule, &taken, start, issues);
    Value::Array(taken)
}

fn judge_object(fields: &Shape, rule: Option<Rule<Object>>, value: &Value, issues: &mut Vec<Issue>) -> Value {
    let Some(object) = value.as_object() else {
        issues.push(Issue::invalid_type("object", value));
        return Value::Undefined;
    };
    let start = issues.len();
    let mut taken = Object::new();
    for (key, schema) in fields {
        let member = judge_part(schema, *key, object.member(key), issues);
        if object.has(key) {
            taken.set(*key, member);
        }
    }
    let unknown: Vec<_> = object
        .keys()
        .filter(|key| !fields.iter().any(|(field, _)| *key == *field))
        .map(|key| format!("\"{}\"", key.well_formed()))
        .collect();
    if !unknown.is_empty() {
        let keys = if unknown.len() == 1 { "key" } else { "keys" };
        issues.push(Issue::new(format!("Unrecognized {keys}: {}", unknown.join(", "))));
    }
    judge_rule(rule, &taken, start, issues);
    taken.into()
}

fn judge_record(entry: &Schema, rule: Option<Rule<Object>>, value: &Value, issues: &mut Vec<Issue>) -> Value {
    let Some(object) = value.as_object() else {
        issues.push(Issue::invalid_type("record", value));
        return Value::Undefined;
    };
    let start = issues.len();
    // Setting the key `__proto__` would set the prototype of the object, which changes nothing.
    let entries = object.iter().filter(|(name, _)| *name != "__proto__");
    let taken = entries.map(|(name, part)| (name, judge_part(entry, name, part, issues))).collect();
    judge_rule(rule, &taken, start, issues);
    taken.into()
}

/// The value as the first schema that finds no issue takes it. A value every schema refuses has the issues of the one
/// schema whose type it has, or is an invalid input.
fn judge_any(schemas: &[Schema], value: &Value, issues: &mut Vec<Issue>) -> Value {
    let mut of_its_type = Vec::new();
    for schema in schemas {
        let mut found = Vec::new();
        let taken = schema.judge(value, &mut found);
        if found.is_empty() {
            return taken;
        }
        if !is_fatal(&found) {
            of_its_type.push((taken, found));
        }
    }
    match <[_; 1]>::try_from(of_its_type) {
        Ok([(taken, found)]) => {
            issues.extend(found);
            taken
        }
        Err(_) => {
            issues.push(Issue::fatal("Invalid input"));
            Value::Undefined
        }
    }
}

impl From<Text> for Schema {
    fn from(text: Text) -> Schema {
        Schema::Text(text)
    }
}

impl Text {
    fn judge(&self, value: &Value, issues: &mut Vec<Issue>) -> Value {
        let Some(text) = value.as_js() else {
            issues.push(match self.refusal {
                Some(message) => Issue::fatal(message),
                None => Issue::invalid_type("string", value),
            });
            self.length.judge(value, self.refusal, issues);
            return Value::Undefined;
        };
        let text = if self.is_trimmed { text.trim() } else { text };
        let taken = Value::from(text);
        self.length.judge(&taken, self.refusal, issues);
        let text = text.well_formed();
        let broken = self.rules.iter().filter(|(holds, _)| !holds(&text));
        issues.extend(broken.map(|(_, message)| Issue::new(*message)));
        taken
    }
}

impl Length {
    /// Judges the length of any value that has one, also of one of another type than the schema takes.
    fn judge(self, value: &Value, refusal: Option<&str>, issues: &mut Vec<Issue>) {
        if let Some(min) = self.min
            && let Some(measured) = Measured::of(value, |units| (min..min * 2).contains(&units))
            && !measured.length.is_some_and(|length| length >= min)
        {
            issues
                .push(Issue::new(refusal.map_or_else(|| measured.problem("Too small", ">=", min), str::to_owned)));
        }
        if let Some(max) = self.max
            && let Some(measured) = Measured::of(value, |units| units > max)
            && !measured.length.is_some_and(|length| length <= max)
        {
            issues.push(Issue::new(refusal.map_or_else(|| measured.problem("Too big", "<=", max), str::to_owned)));
        }
    }
}

/// The length of a value, with what the messages call the value and its parts.
struct Measured {
    /// None for the member `length` of an object, which lies in no bounds.
    length: Option<usize>,
    of: &'static str,
    parts: Option<&'static str>,
}

impl Measured {
    /// Measures a value that has a length. A text is as long as its UTF-16 code units, unless that length is one at
    /// which its code points decide.
    fn of(value: &Value, counts_points: impl Fn(usize) -> bool) -> Option<Measured> {
        match value {
            Value::String(text) => {
                let units = text.length();
                let length = if counts_points(units) { text.code_point_count() } else { units };
                Some(Measured { length: Some(length), of: "string", parts: Some("characters") })
            }
            Value::Array(items) => Some(Measured { length: Some(items.len()), of: "array", parts: Some("items") }),
            Value::Object(object) if !object.member("length").is_undefined() => {
                Some(Measured { length: None, of: "unknown", parts: None })
            }
            _ => None,
        }
    }

    fn problem(&self, problem: &str, relation: &str, bound: usize) -> String {
        let of = self.of;
        match self.parts {
            Some(parts) => format!("{problem}: expected {of} to have {relation}{bound} {parts}"),
            None => format!("{problem}: expected {of} to be {relation}{bound}"),
        }
    }
}
