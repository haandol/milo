//! The names and values of a query.

use std::collections::BTreeMap;

use crate::ParseError;
use crate::escape::{query_escape, query_unescape};

/// More settings than this are no query.
const MAX_SETTINGS: usize = 10_000;

/// The settings of a query by their names, each name with its values in their order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Query(BTreeMap<String, Vec<String>>);

/// Reads `name=value` settings separated by `&`. One without a `=` has an empty value, and an empty one is none. A
/// setting with a `;` or a broken escape is refused.
pub fn parse_query(text: &str) -> Result<Query, ParseError> {
    match read(text) {
        (query, None) => Ok(query),
        (_, Some(error)) => Err(error),
    }
}

/// The settings of `text` that can be read, and why the first of the others cannot.
pub(crate) fn read(text: &str) -> (Query, Option<ParseError>) {
    let mut query = Query::default();
    if text.split('&').nth(MAX_SETTINGS).is_some() {
        return (query, Some(ParseError("a query with too many settings")));
    }
    let mut refused = None;
    for setting in text.split('&').filter(|setting| !setting.is_empty()) {
        match read_setting(setting) {
            Ok((name, value)) => query.add(name, value),
            Err(error) => refused = refused.or(Some(error)),
        }
    }
    (query, refused)
}

fn read_setting(setting: &str) -> Result<(String, String), ParseError> {
    if setting.contains(';') {
        return Err(ParseError("a semicolon in a query"));
    }
    let (name, value) = setting.split_once('=').unwrap_or((setting, ""));
    Ok((query_unescape(name)?, query_unescape(value)?))
}

impl Query {
    /// The first value of `name`.
    pub fn get(&self, name: &str) -> Option<&str> {
        self.0.get(name)?.first().map(String::as_str)
    }

    /// Gives `name` one value in place of those it has.
    pub fn set(&mut self, name: impl Into<String>, value: impl Into<String>) {
        self.0.insert(name.into(), vec![value.into()]);
    }

    /// Adds a value to those `name` has.
    pub fn add(&mut self, name: impl Into<String>, value: impl Into<String>) {
        self.0.entry(name.into()).or_default().push(value.into());
    }

    /// Every name with its value, ordered by name and then as they were added.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        self.0.iter().flat_map(|(name, values)| values.iter().map(move |value| (name.as_str(), value.as_str())))
    }

    /// The settings as a query, ordered by name.
    pub fn encode(&self) -> String {
        let settings: Vec<String> =
            self.iter().map(|(name, value)| format!("{}={}", query_escape(name), query_escape(value))).collect();
        settings.join("&")
    }
}
