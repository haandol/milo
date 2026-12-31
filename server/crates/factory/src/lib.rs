//! The rules of a project's factory definition: the `MILO.md` a project keeps in its own repository, and the factory
//! loop's `.milo/factory/MILO.md`, each YAML front matter with the settings and a Markdown body that is the work prompt
//! template. It is untrusted repository input.
//!
//! [`parse()`] judges a definition: how the front matter is split off, the bound of the body, the YAML that is read (one
//! document, YAML 1.2's core schema, no repeated key, no alias of a node that holds a scalar), the keys that are ignored
//! and the numbers that are moved into range, and the problems of the settings, whose wording and order people and
//! recorded definitions rely on. [`definition_parts`] splits a valid definition into the operational settings, which
//! apply without adoption, and the settings a profile candidate carries over the active profile's. [`read_yaml`] reads
//! any other YAML file of a repository the same way.

mod check_exclusions;
mod number;
mod operations;
mod parse;
mod parts;
mod readable;
mod schema;
mod settings;
mod timezone;
mod validator;
mod values;
mod yaml_text;

pub use check_exclusions::check_exclusion_label;
pub use operations::{EffectiveOperations, effective_operations, stall_limit_ms};
pub use parse::{PROBLEM_MAPPING, PROBLEM_UNCLOSED, PROBLEM_YAML, Parsed, parse};
pub use parts::definition_parts;
pub use schema::is_account_name;
pub use settings::{
    BODY_MAX, DEFAULT_METRICS, LOOP_PATH, MAX_CONCURRENCY, MAX_ROUNDS, METRIC_WINDOW_DAYS, POLL_MS, PROBLEMS_MAX,
    TOOLS_MAX, TURN_TIMEOUT_MS,
};
pub use yaml_text::read_yaml;

#[cfg(test)]
mod timezone_tests;
#[cfg(test)]
mod yaml_text_tests;
