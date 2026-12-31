use cruntime::FactoryDefinition;
use cstore::{FactoryAdjustment, FactoryGoal};
use jsjson::{JsStr, JsString};

use crate::readable::{Readable, readable};
use crate::schema::DEFINITION;
use crate::settings::{BODY_MAX, PROBLEMS_MAX};
use crate::validator::Issue;
use crate::values::{Js, Members, Refused, Values};
use crate::yaml_text::{read, with_line_feeds};

/// The problems of a definition that cannot be read. They never echo a value of the file.
pub const PROBLEM_UNCLOSED: &str = "머리말이 `---` 줄로 닫히지 않았습니다.";
pub const PROBLEM_YAML: &str = "머리말이 올바른 YAML이 아닙니다.";
pub const PROBLEM_MAPPING: &str = "머리말은 키-값 맵이어야 합니다.";

/// A valid definition.
#[derive(Clone, Debug, PartialEq)]
pub struct Parsed {
    pub definition: FactoryDefinition,
    /// The Markdown body, trimmed.
    pub body: JsString,
    /// The keys that have no effect, at most 50, each cut to 200 code points: those of Symphony that Milo does not take,
    /// those of the other goal, those Milo does not know, a concurrency limit by state that Symphony ignores, and the kind
    /// of a check that is none of Milo's.
    pub ignored: Vec<JsString>,
    /// The numbers of Symphony that Milo's range does not take, with the bound each was moved to; at most 50.
    pub adjusted: Vec<FactoryAdjustment>,
}

/// Splits a definition into YAML front matter and a Markdown body and judges them for a goal. A text without front matter
/// is all body.
///
/// A refused definition answers its problems, at most [`PROBLEMS_MAX`]: each names its key (`path: message`, `(root)` for
/// the whole map), in the order the schema finds them. `template` says why a body is no work prompt template that renders;
/// it is asked once the settings are valid.
pub fn parse(
    text: impl AsRef<JsStr>,
    goal: FactoryGoal,
    template: impl Fn(&JsStr) -> Option<&'static str>,
) -> Result<Parsed, Vec<String>> {
    let problem = |problem: &str| vec![problem.to_owned()];
    let text = text.as_ref();
    let text = with_line_feeds(text.strip_prefix("\u{FEFF}").unwrap_or(text));
    let (front, body) = split(&text).ok_or_else(|| problem(PROBLEM_UNCLOSED))?;
    if body.length() > BODY_MAX {
        return Err(vec![format!("본문은 {BODY_MAX}자를 넘을 수 없습니다.")]);
    }
    // White space that YAML would take for text is no setting.
    let front = if front.trim().is_empty() { "".as_ref() } else { front };
    let unreadable = |_: Refused| problem(PROBLEM_YAML);
    let (mut values, root) = read(front, 0).map_err(unreadable)?;
    let mapping = match values.get(root) {
        Js::Null => Members::default(),
        _ => values.spread(root).ok_or_else(|| problem(PROBLEM_MAPPING))?,
    };
    let Readable { members, ignored, adjusted } = readable(&mut values, mapping, goal).map_err(unreadable)?;
    let definition = judged(&mut values, members)?;
    let body = body.trim();
    if let Some(refusal) = template(body) {
        return Err(problem(refusal));
    }
    Ok(Parsed { definition, body: body.into(), ignored, adjusted })
}

/// The front matter and the body; None when no line `---` closes the front matter.
fn split(text: &JsStr) -> Option<(&JsStr, &JsStr)> {
    let Some(rest) = text.strip_prefix("---\n") else { return Some(("".as_ref(), text)) };
    let end = rest.find("\n---")?;
    let behind = rest.slice_bytes(end + "\n---".len(), rest.byte_len());
    let body = behind.strip_prefix("\n").or_else(|| behind.is_empty().then_some(behind))?;
    Some((rest.slice_bytes(0, end), body))
}

/// The definition the settings are, or the problems the schema finds.
fn judged(values: &mut Values, settings: Members) -> Result<FactoryDefinition, Vec<String>> {
    let settings = values.push(Js::Object(Box::new(settings)));
    let mut issues = Vec::new();
    let settings = DEFINITION.judge(values, Some(settings), &mut issues);
    if !issues.is_empty() {
        let problem = |issue: Issue| {
            let path: Vec<_> = issue.path.iter().map(|key| key.well_formed()).collect();
            let path = path.join(".");
            format!("{}: {}", if path.is_empty() { "(root)" } else { &path }, issue.message)
        };
        return Err(issues.into_iter().take(PROBLEMS_MAX).map(problem).collect());
    }
    // The contract holds whatever the schema takes.
    let settings = settings.and_then(|settings| values.to_value(settings));
    settings.and_then(|settings| jsjson::from_value(settings).ok()).ok_or_else(|| vec![PROBLEM_YAML.to_owned()])
}
