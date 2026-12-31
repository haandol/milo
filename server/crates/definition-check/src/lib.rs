//! Judges one factory definition file from its bytes alone, as observing it on the default branch would
//! ([`check_definition`]): the check the installation plugin runs before a push.

mod adopted_content;

use cstore::{FactoryAdjustment, FactoryGoal};
use factory::LOOP_PATH;
use jsjson::JsString;
use profile_domain::UNREADABLE_DEFINITION;
use serde::Serialize;

#[doc(hidden)]
pub use adopted_content::adopted_content;

/// The size over which a snapshot keeps no content of a file, so it cannot be read as a definition.
const FILE_BYTES_MAX: usize = 2 * 1024 * 1024;

/// Why a definition holding a secret-shaped value is invalid.
const SECRET_PROBLEM: &str = "정의에 비밀처럼 보이는 값이 있습니다.";

/// The judgement of one definition file.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Check {
    pub path: String,
    pub status: Status,
    pub problems: Vec<String>,
    /// The keys the definition holds that are not read.
    pub ignored: Vec<String>,
    /// The numbers outside their range, each with the bound it is read as.
    pub adjusted: Vec<FactoryAdjustment>,
}

/// What the observation of a definition file would record of it from the file alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Absent,
    Valid,
    Invalid,
}

/// What observing the definition file at `path` (`MILO.md` or [`LOOP_PATH`]) would find wrong with it from the file
/// alone: a file the source snapshot would not keep as text (over 2 MiB, holding a NUL byte or bytes that are not UTF-8,
/// as every source provider reads a blob), and the parse, schema and template problems and the secret-shaped values the
/// observation records as invalid. `content` is none for a file the commit does not have.
///
/// Problems that depend on the project (workflow compatibility with the active profile, extensions, the project's stored
/// secrets) and whether the definition applies at once or becomes a candidate are left to the observation.
pub fn check_definition(path: &str, content: Option<&[u8]>) -> Check {
    let judged = |status, problems| Check {
        path: path.to_owned(),
        status,
        problems,
        ignored: Vec::new(),
        adjusted: Vec::new(),
    };
    let Some(content) = content else { return judged(Status::Absent, Vec::new()) };
    let Some(text) = snapshot_text(content) else {
        return judged(Status::Invalid, vec![UNREADABLE_DEFINITION.to_owned()]);
    };
    let goal = if path == LOOP_PATH { FactoryGoal::Factory } else { FactoryGoal::Product };
    let parsed = match profile_domain::parse_definition(text, goal) {
        Ok(parsed) => parsed,
        Err(problems) => return judged(Status::Invalid, problems),
    };
    let adopted = adopted_content(goal, &parsed.definition, &parsed.body).to_json();
    let holds_secret = profile_domain::is_secret_shaped(&adopted);
    Check {
        ignored: parsed.ignored.into_iter().map(JsString::into_lossy).collect(),
        adjusted: parsed.adjusted,
        ..if holds_secret {
            judged(Status::Invalid, vec![SECRET_PROBLEM.to_owned()])
        } else {
            judged(Status::Valid, Vec::new())
        }
    }
}

/// A file's content as the source snapshot keeps it; none when it would keep no text.
fn snapshot_text(content: &[u8]) -> Option<&str> {
    if content.len() > FILE_BYTES_MAX || content.contains(&0) {
        return None;
    }
    std::str::from_utf8(content).ok()
}
