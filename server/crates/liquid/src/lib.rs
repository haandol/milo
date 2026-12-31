//! Strict work prompt templates in Liquid, rendered as the engine liquidjs 10.30.1 renders them: JavaScript's values,
//! numbers and texts by UTF-16 code units. A body can only read the variables it is given and call the engine's own
//! filters; it reaches no file, no network and no clock but the caller's.
//!
//! A body is untrusted. It is bounded in length, nesting, time and memory, and a failure never echoes it.

mod check;
mod date;
mod date_parse;
mod evaluate;
mod filters;
mod json;
mod limits;
mod parse;
mod pieces;
mod render;
mod sort;
mod template;
mod tokenizer;
mod units;
mod value;

pub use template::{
    InvalidTime, TemplateBlocker, TemplateError, TemplateInput, TemplateIssue, TemplateRequest,
    render_work_template, template_problem, work_instructions,
};
