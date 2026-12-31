//! The bodies these routes read themselves. Whatever does not fit is `invalid_input`.

use base::Result;
use cstore::ProjectReviewMode;
use domain::{Code, ensure};
use jsjson::Value;
use records::input::{positive_integer, strict_object};
use routes::input::{list, name, text};

/// The revision of a rubric to validate, and the examples it is judged against, at least one.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Validation {
    pub revision: f64,
    pub example_ids: Vec<String>,
}

impl Validation {
    pub fn read(body: &Value) -> Result<Validation> {
        let body = strict_object(body, &["revision", "exampleIds"])?;
        let example_ids = list(body.member("exampleIds"), text)?;
        ensure(!example_ids.is_empty(), Code::InvalidInput)?;
        Ok(Validation { revision: positive_integer(body, "revision")?, example_ids })
    }
}

/// How the project reviews from its revision on.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ReviewModeChange {
    pub revision: f64,
    pub mode: ProjectReviewMode,
}

impl ReviewModeChange {
    pub fn read(body: &Value) -> Result<ReviewModeChange> {
        let body = strict_object(body, &["revision", "mode"])?;
        Ok(ReviewModeChange {
            revision: positive_integer(body, "revision")?,
            mode: name(body.member("mode"), ProjectReviewMode::parse)?,
        })
    }
}
