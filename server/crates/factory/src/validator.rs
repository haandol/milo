//! Judges values against a schema. The issues, their order, their paths and their messages are those of the validator
//! whose recorded problems the definition's users see, with the checks that still run after one failed.

use std::sync::LazyLock;

use domain::Bounds;
use jsjson::{JsStr, JsString};
use regex::Regex;

use crate::number;
use crate::values::{Js, Members, ValueId, Values};

const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

/// The fields of an object, in the order they are judged.
pub(crate) type Shape = Vec<(&'static str, Schema)>;

/// What an object holds beyond its members. It judges only an object whose members have no fatal issue.
type Rule = fn(&Values, &Members) -> Vec<Issue>;

pub(crate) enum Schema {
    Text(Text),
    Boolean,
    Integer {
        bounds: Bounds,
        /// Whether the messages are those of a setting of Symphony.
        of_symphony: bool,
    },
    /// The number 0, or what the schema takes.
    ZeroOr(Box<Schema>),
    OneOf(Vec<&'static str>),
    List {
        item: Box<Schema>,
        length: Length,
    },
    /// An object of these fields and no other key.
    Object {
        fields: Shape,
        rule: Option<Rule>,
    },
    /// An object whose keys are names of its own.
    Record {
        key: Text,
        value: Box<Schema>,
        rule: Option<Rule>,
    },
    /// The object of the option its member `key` names.
    Choice {
        key: &'static str,
        options: Shape,
    },
    /// A value that may be left out.
    Optional(Box<Schema>),
    /// A setting that may be left out, or written empty to clear it: null, or an empty list or object, which becomes null.
    Clearable(Box<Schema>),
    /// A whole number, which may be written as a string of digits.
    Digits(Box<Schema>),
    /// A list of names, which may be written as one string with commas between them.
    Names {
        list: Box<Schema>,
        /// Whether a blank name is a name too.
        keeps_blank: bool,
    },
}

#[derive(Default)]
pub(crate) struct Text {
    pub is_trimmed: bool,
    pub length: Length,
    /// What the text matches, each with the message for a text that does not.
    pub patterns: Vec<(&'static LazyLock<Regex>, &'static str)>,
    /// The message for a value that is no text, or too long a one, in place of the validator's own.
    pub refusal: Option<&'static str>,
}

#[derive(Clone, Copy, Default)]
pub(crate) struct Length {
    pub min: Option<usize>,
    pub max: Option<usize>,
}

#[derive(Debug)]
pub(crate) struct Issue {
    pub path: Vec<JsString>,
    pub message: String,
    /// Whether no rule judges the objects that hold the value, since it is not of its type.
    is_fatal: bool,
}

impl Issue {
    fn fatal(message: impl Into<String>) -> Issue {
        Issue { path: Vec::new(), message: message.into(), is_fatal: true }
    }

    pub fn new(message: impl Into<String>) -> Issue {
        Issue { path: Vec::new(), message: message.into(), is_fatal: false }
    }

    pub fn at(mut self, key: impl Into<JsString>) -> Issue {
        self.path.insert(0, key.into());
        self
    }

    fn invalid_type(expected: &str, values: &Values, value: Option<ValueId>) -> Issue {
        let received = value.map_or("undefined", |id| type_name(values.get(id)));
        Issue::fatal(format!("Invalid input: expected {expected}, received {received}"))
    }
}

/// The type of a value in the messages.
fn type_name(value: &Js) -> &'static str {
    match value {
        Js::Null => "null",
        Js::Bool(_) => "boolean",
        Js::Number(number) if number.is_nan() => "NaN",
        Js::Number(f64::INFINITY) => "Infinity",
        Js::Number(f64::NEG_INFINITY) => "-Infinity",
        Js::Number(_) => "number",
        Js::String(_) => "string",
        Js::List(_) => "array",
        Js::Object(_) => "object",
        Js::Buffer(_) => "Buffer",
        Js::Date => "Date",
        Js::Set => "Set",
        Js::Map => "Map",
        Js::MergeSymbol => "symbol",
    }
}

impl Schema {
    /// The fields of the object the schema takes, if it takes one.
    pub fn shape(&self) -> Option<&Shape> {
        match self.inner() {
            Schema::Object { fields, .. } => Some(fields),
            _ => None,
        }
    }

    /// The fields of the objects in the list the schema takes.
    pub fn item_shape(&self) -> Option<&Shape> {
        if let Schema::List { item, .. } = self.inner() { item.shape() } else { None }
    }

    /// The fields of the objects in the record the schema takes.
    pub fn entry_shape(&self) -> Option<&Shape> {
        if let Schema::Record { value, .. } = self.inner() { value.shape() } else { None }
    }

    fn inner(&self) -> &Schema {
        match self {
            Schema::Optional(inner) | Schema::Clearable(inner) | Schema::Digits(inner) => inner.inner(),
            Schema::Names { list, .. } => list.inner(),
            _ => self,
        }
    }

    /// Judges a value, none for one that is left out, and adds its issues. Answers the value as it is taken: trimmed, read
    /// from its other notations and without what the schema does not know.
    pub fn judge(&self, values: &mut Values, value: Option<ValueId>, issues: &mut Vec<Issue>) -> Option<ValueId> {
        match self {
            Schema::Text(text) => text.judge(values, value, issues),
            Schema::Boolean => {
                if !value.is_some_and(|id| matches!(values.get(id), Js::Bool(_))) {
                    issues.push(Issue::invalid_type("boolean", values, value));
                }
                value
            }
            Schema::Integer { bounds, of_symphony } => {
                let Some(number) = value.and_then(|id| values.number(id)).filter(|number| number.is_finite())
                else {
                    issues.push(Issue::invalid_type("number", values, value));
                    return value;
                };
                issues.extend(integer_issues(number, *bounds, *of_symphony));
                // The sum turns -0 into 0.
                Some(values.push(Js::Number(number + 0.0)))
            }
            Schema::ZeroOr(schema) => {
                if value.and_then(|id| values.number(id)) == Some(0.0) {
                    return Some(values.push(Js::Number(0.0)));
                }
                let start = issues.len();
                let taken = schema.judge(values, value, issues);
                if issues[start..].iter().any(|issue| issue.is_fatal) {
                    issues.truncate(start);
                    issues.push(Issue::fatal("Invalid input"));
                }
                taken
            }
            Schema::OneOf(options) => {
                let text = value.and_then(|id| values.string(id));
                if !text.is_some_and(|text| options.iter().any(|option| text == *option)) {
                    let message = format!("Invalid option: expected one of \"{}\"", options.join("\"|\""));
                    issues.push(Issue::fatal(message));
                }
                value
            }
            Schema::List { item, length } => judge_list(item, *length, values, value, issues),
            Schema::Object { fields, rule } => judge_object(fields, *rule, values, value, issues),
            Schema::Record { key, value: entry, rule } => judge_record(key, entry, *rule, values, value, issues),
            Schema::Choice { key, options } => {
                let Some(members) = value.and_then(|id| values.spread(id)) else {
                    issues.push(Issue::invalid_type("object", values, value));
                    return value;
                };
                let name = members.get(key).and_then(|name| values.string(name));
                match options.iter().find(|(option, _)| name.is_some_and(|name| name == *option)) {
                    Some((_, schema)) => schema.judge(values, value, issues),
                    None => {
                        issues.push(Issue::fatal("Invalid input").at(*key));
                        value
                    }
                }
            }
            Schema::Optional(schema) => value.and_then(|id| schema.judge(values, Some(id), issues)),
            Schema::Clearable(schema) => {
                let value = value?;
                match values.get(value) {
                    Js::Null => Some(value),
                    _ if values.key_count(value) == Some(0) => Some(values.push(Js::Null)),
                    _ => schema.judge(values, Some(value), issues),
                }
            }
            Schema::Digits(schema) => {
                let text = value.and_then(|id| values.string(id));
                let number = text.and_then(number::from_whole_text);
                let value = number.map(|number| values.push(Js::Number(number))).or(value);
                schema.judge(values, value, issues)
            }
            Schema::Names { list, keeps_blank } => {
                let text = value.and_then(|id| values.string(id));
                let names = text.and_then(|text| names_of(text, *keeps_blank));
                let names = names.map(|names| {
                    let names = names.into_iter().map(|name| values.push(Js::String(name))).collect();
                    values.push(Js::List(names))
                });
                list.judge(values, names.or(value), issues)
            }
        }
    }
}

/// Judges a part of a value: a member, an item or an entry.
fn judge_part(
    schema: &Schema,
    key: impl Into<JsString>,
    values: &mut Values,
    part: Option<ValueId>,
    issues: &mut Vec<Issue>,
) -> Option<ValueId> {
    let start = issues.len();
    let taken = schema.judge(values, part, issues);
    if start < issues.len() {
        let key = key.into();
        issues[start..].iter_mut().for_each(|issue| issue.path.insert(0, key.clone()));
    }
    taken
}

fn judge_list(
    item: &Schema,
    length: Length,
    values: &mut Values,
    value: Option<ValueId>,
    issues: &mut Vec<Issue>,
) -> Option<ValueId> {
    let Some(items) = value.and_then(|id| values.list(id)).map(<[ValueId]>::to_vec) else {
        issues.push(Issue::invalid_type("array", values, value));
        length.judge(values, value, None, issues);
        return value;
    };
    // The items of a list that is too long are not judged.
    if length.max.is_some_and(|max| items.len() > max) {
        length.judge(values, value, None, issues);
        return value;
    }
    let mut taken = Vec::with_capacity(items.len());
    for (index, part) in items.into_iter().enumerate() {
        taken.extend(judge_part(item, index.to_string(), values, Some(part), issues));
    }
    length.judge(values, value, None, issues);
    Some(values.push(Js::List(taken)))
}

fn judge_object(
    fields: &Shape,
    rule: Option<Rule>,
    values: &mut Values,
    value: Option<ValueId>,
    issues: &mut Vec<Issue>,
) -> Option<ValueId> {
    let Some(members) = value.and_then(|id| values.spread(id)) else {
        issues.push(Issue::invalid_type("object", values, value));
        return value;
    };
    let start = issues.len();
    let mut taken = Members::default();
    for (key, schema) in fields {
        if let Some(value) = judge_part(schema, *key, values, members.get(key), issues) {
            taken.set(*key, value);
        }
    }
    let is_unknown = |(key, _): &(&JsString, _)| !fields.iter().any(|(field, _)| *key == field);
    let unknown: Vec<_> = members.iter().filter(is_unknown).map(|(key, _)| key.well_formed()).collect();
    if !unknown.is_empty() {
        issues.push(Issue::new(format!("알 수 없는 키 {}", unknown.join(", "))));
    }
    judge_rule(rule, values, &taken, start, issues);
    Some(values.push(Js::Object(Box::new(taken))))
}

fn judge_record(
    key: &Text,
    entry: &Schema,
    rule: Option<Rule>,
    values: &mut Values,
    value: Option<ValueId>,
    issues: &mut Vec<Issue>,
) -> Option<ValueId> {
    let Some(members) = value.and_then(|id| values.object(id)).cloned() else {
        issues.push(Issue::invalid_type("record", values, value));
        return value;
    };
    let start = issues.len();
    let mut taken = Members::default();
    for (name, part) in members {
        // Setting this key would set the prototype of the object, which changes nothing.
        if name == "__proto__" {
            continue;
        }
        let mut key_issues = Vec::new();
        let name_value = values.push(Js::String(name.clone()));
        let taken_name = key.judge(values, Some(name_value), &mut key_issues);
        if !key_issues.is_empty() {
            issues.push(Issue::fatal("Invalid key in record").at(name));
            continue;
        }
        let taken_name =
            taken_name.and_then(|id| values.string(id)).map(JsString::from).filter(|name| name != "__proto__");
        if let Some(taken_name) = taken_name
            && let Some(value) = judge_part(entry, name, values, Some(part), issues)
        {
            taken.set(taken_name, value);
        }
    }
    judge_rule(rule, values, &taken, start, issues);
    Some(values.push(Js::Object(Box::new(taken))))
}

fn judge_rule(rule: Option<Rule>, values: &Values, taken: &Members, start: usize, issues: &mut Vec<Issue>) {
    if let Some(rule) = rule
        && !issues[start..].iter().any(|issue| issue.is_fatal)
    {
        issues.extend(rule(values, taken));
    }
}

impl From<Text> for Schema {
    fn from(text: Text) -> Schema {
        Schema::Text(text)
    }
}

impl Text {
    pub fn judge(&self, values: &mut Values, value: Option<ValueId>, issues: &mut Vec<Issue>) -> Option<ValueId> {
        let Some(text) = value.and_then(|id| values.string(id)) else {
            issues.push(match self.refusal {
                Some(message) => Issue::fatal(message),
                None => Issue::invalid_type("string", values, value),
            });
            self.length.judge(values, value, self.refusal, issues);
            return value;
        };
        let value = if self.is_trimmed {
            let trimmed = text.trim().into();
            Some(values.push(Js::String(trimmed)))
        } else {
            value
        };
        self.length.judge(values, value, self.refusal, issues);
        if let Some(text) = value.and_then(|id| values.string(id)) {
            let text = text.well_formed();
            let missed = self.patterns.iter().filter(|(pattern, _)| !pattern.is_match(&text));
            issues.extend(missed.map(|(_, message)| Issue::new(*message)));
        }
        value
    }
}

impl Length {
    /// Judges the length of any value that has one, also of one of another type than the schema takes.
    fn judge(self, values: &Values, value: Option<ValueId>, refusal: Option<&str>, issues: &mut Vec<Issue>) {
        let Some(value) = value.map(|id| values.get(id)) else { return };
        if let Some(min) = self.min
            && let Some(length) = Measured::of(values, value, |units| (min..min * 2).contains(&units))
            && (length.length < min as f64 || length.length.is_nan())
        {
            issues.push(Issue::new(refusal.map_or_else(|| length.problem("Too small", ">=", min), str::to_owned)));
        }
        if let Some(max) = self.max
            && let Some(length) = Measured::of(values, value, |units| units > max)
            && (length.length > max as f64 || length.length.is_nan())
        {
            issues.push(Issue::new(refusal.map_or_else(|| length.problem("Too big", "<=", max), str::to_owned)));
        }
    }
}

/// The length of a value, with what the messages call the value and its parts.
struct Measured {
    length: f64,
    of: &'static str,
    parts: Option<&'static str>,
}

impl Measured {
    /// Measures a value that has a length. A text is as long as its UTF-16 code units, unless that length is one at which
    /// its code points decide.
    fn of(values: &Values, value: &Js, counts_points: impl Fn(usize) -> bool) -> Option<Measured> {
        let measured = match value {
            Js::String(text) => {
                let units = text.length();
                let length = if counts_points(units) { text.code_point_count() } else { units };
                Measured { length: length as f64, of: "string", parts: Some("characters") }
            }
            Js::List(items) => Measured { length: items.len() as f64, of: "array", parts: Some("items") },
            Js::Buffer(bytes) => Measured { length: bytes.len() as f64, of: "unknown", parts: None },
            Js::Object(members) => {
                let length = to_number(values, members.get("length")?);
                Measured { length, of: "unknown", parts: None }
            }
            _ => return None,
        };
        Some(measured)
    }

    fn problem(&self, problem: &str, relation: &str, bound: usize) -> String {
        let of = self.of;
        match self.parts {
            Some(parts) => format!("{problem}: expected {of} to have {relation}{bound} {parts}"),
            None => format!("{problem}: expected {of} to be {relation}{bound}"),
        }
    }
}

/// `Number(value)`; NaN too for a list that holds a list or an object.
fn to_number(values: &Values, id: ValueId) -> f64 {
    match values.get(id) {
        Js::Null => 0.0,
        Js::Bool(value) => f64::from(u8::from(*value)),
        Js::Number(number) => *number,
        Js::String(text) => number::from_text(text),
        Js::List(items) => {
            let mut text = JsString::new();
            for (index, &item) in items.iter().enumerate() {
                if index > 0 {
                    text.push_str(",");
                }
                match values.get(item) {
                    Js::Null => {}
                    Js::Bool(value) => text.push_str(value.to_string()),
                    Js::Number(number) => text.push_str(number::to_text(*number)),
                    Js::String(item) => text.push_str(item),
                    _ => return f64::NAN,
                }
            }
            number::from_text(&text)
        }
        _ => f64::NAN,
    }
}

fn integer_issues(number: f64, bounds: Bounds, of_symphony: bool) -> Vec<Issue> {
    if number.fract() != 0.0 {
        return vec![Issue::fatal("Invalid input: expected int, received number")];
    }
    let mut issues = Vec::new();
    let mut add = |message: String| issues.push(Issue::new(message));
    if number > MAX_SAFE_INTEGER {
        add(format!("Too big: expected int to be <={MAX_SAFE_INTEGER}"));
    }
    if number < -MAX_SAFE_INTEGER {
        add(format!("Too small: expected int to be >=-{MAX_SAFE_INTEGER}"));
    }
    let Bounds { min, max, .. } = bounds;
    if number < min as f64 {
        add(if of_symphony {
            "must be a positive integer".into()
        } else {
            format!("Too small: expected number to be >={min}")
        });
    }
    if number > max as f64 {
        add(if of_symphony {
            format!("must be at most {max}")
        } else {
            format!("Too big: expected number to be <={max}")
        });
    }
    issues
}

/// The names in a text with commas between them; None when it names nothing.
fn names_of(text: &JsStr, keeps_blank: bool) -> Option<Vec<JsString>> {
    let mut names = Vec::new();
    let mut rest = text;
    loop {
        let end = rest.find(",");
        names.push(rest.slice_bytes(0, end.unwrap_or(rest.byte_len())).trim().into());
        let Some(end) = end else { break };
        rest = rest.slice_bytes(end + 1, rest.byte_len());
    }
    if names.iter().all(|name: &JsString| name.is_empty()) {
        return None;
    }
    names.retain(|name| keeps_blank || !name.is_empty());
    Some(names)
}
