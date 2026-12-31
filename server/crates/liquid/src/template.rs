//! Work prompt templates: what a body may read, and the work instructions rendered from one.

use std::collections::HashMap;
use std::fmt;

use cstore::{FrozenRequest, RequestSourceProvider, Run, TicketSnapshot, WorkRequest, WorkRequestSource};
use jsjson::{JsStr, JsString};

use crate::check::check;
use crate::date::clip;
use crate::parse::{Node, parse};
use crate::render::render;
use crate::tokenizer::SyntaxError;
use crate::value::{RenderError, Value};

/// The failure of a strict work prompt template. It never carries the body.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TemplateError {
    /// The body did not parse, names a filter or a tag that is not supported, or holds text the engine would skip.
    Parse,
    /// The body reads a variable nothing defines, as Symphony classes one, or failed while it rendered.
    Render,
}

impl fmt::Display for TemplateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            TemplateError::Parse => "template_parse_error",
            TemplateError::Render => "template_render_error",
        })
    }
}

impl std::error::Error for TemplateError {}

impl From<SyntaxError> for TemplateError {
    fn from(_: SyntaxError) -> TemplateError {
        TemplateError::Parse
    }
}

impl From<RenderError> for TemplateError {
    fn from(_: RenderError) -> TemplateError {
        TemplateError::Render
    }
}

/// A ticket that blocks the issue.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TemplateBlocker {
    pub id: Option<String>,
    pub identifier: Option<String>,
    pub state: Option<String>,
}

/// Symphony's `issue` variable, with every normalized field.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TemplateIssue {
    pub id: String,
    pub identifier: String,
    pub title: String,
    pub description: String,
    pub priority: Option<f64>,
    pub state: Option<String>,
    pub branch_name: Option<String>,
    pub url: Option<String>,
    pub labels: Vec<String>,
    pub blocked_by: Vec<TemplateBlocker>,
    pub created_at: Option<String>,
    pub updated_at: Option<String>,
}

/// What a factory definition's body may read: `issue` and `attempt`, which is null on the first round.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TemplateInput {
    pub issue: TemplateIssue,
    pub attempt: Option<f64>,
}

/// Parses a body and checks it by reference. A syntax error, an unknown filter, a refused tag or any argument text
/// the engine would skip is a parse error; a variable that neither the template's variables nor the body's own names
/// define, wherever it appears (in a branch never taken and inside a filter's expression too), is a render error.
fn compile(body: &JsStr) -> Result<Vec<Node>, TemplateError> {
    let nodes = parse(body)?;
    check(&nodes)?;
    Ok(nodes)
}

/// Why a body is no strict template its work can render, judged as rendering judges it; None when it is one. A
/// definition or profile candidate whose body would end its work with a template error is refused with it before it
/// can be activated. The problem never echoes the body.
pub fn template_problem(body: impl AsRef<JsStr>) -> Option<&'static str> {
    match compile(body.as_ref()) {
        Ok(_) => None,
        Err(TemplateError::Render) => {
            Some("본문 템플릿이 정의되지 않은 변수를 씁니다. `issue`의 필드와 `attempt`만 쓸 수 있습니다.")
        }
        Err(TemplateError::Parse) => Some("본문 템플릿 구문이 올바르지 않거나 지원하지 않는 태그·필터를 씁니다."),
    }
}

/// Checks a body (see [`template_problem`]) and renders it over the input, by a clock in milliseconds since the
/// epoch. A body without template syntax renders as itself. A render may take a second and never yields.
pub fn render_work_template(
    body: impl AsRef<JsStr>,
    input: &TemplateInput,
    clock: &dyn Fn() -> i64,
) -> Result<String, TemplateError> {
    let nodes = compile(body.as_ref())?;
    let rendered = render(&nodes, input.variables()?, clock)?;
    Ok(rendered.well_formed().into_owned())
}

fn or_null(value: &Option<impl Clone + Into<Value>>) -> Value {
    value.clone().map_or(Value::Null, Into::into)
}

impl TemplateInput {
    fn variables(&self) -> Result<HashMap<JsString, Value>, RenderError> {
        let issue = self.issue.value()?;
        Ok(HashMap::from([("issue".into(), issue), ("attempt".into(), or_null(&self.attempt))]))
    }
}

impl TemplateIssue {
    fn value(&self) -> Result<Value, RenderError> {
        let blockers = self.blocked_by.iter().map(|blocker| {
            Value::object(vec![
                ("id", or_null(&blocker.id)),
                ("identifier", or_null(&blocker.identifier)),
                ("state", or_null(&blocker.state)),
            ])
        });
        Value::object(vec![
            ("id", self.id.as_str().into()),
            ("identifier", self.identifier.as_str().into()),
            ("title", self.title.as_str().into()),
            ("description", self.description.as_str().into()),
            ("priority", or_null(&self.priority)),
            ("state", or_null(&self.state)),
            ("branch_name", or_null(&self.branch_name)),
            ("url", or_null(&self.url)),
            ("labels", Value::array(self.labels.iter().map(|label| label.as_str().into()).collect())?),
            ("blocked_by", Value::array(blockers.collect::<Result<_, _>>()?)?),
            ("created_at", or_null(&self.created_at)),
            ("updated_at", or_null(&self.updated_at)),
        ])
    }

    /// The `issue` variable of a request: its original ticket's key, state, priority, labels and creation time when
    /// it has one, the request itself otherwise. A direct request's id is the request's own, any other the
    /// provider's object id.
    pub fn of(request: &TemplateRequest) -> Result<TemplateIssue, InvalidTime> {
        let ticket = request.ticket.as_ref();
        let direct = request.source.provider == RequestSourceProvider::Direct;
        let created_at = ticket.and_then(|ticket| ticket.created_at).unwrap_or(request.created_at);
        Ok(TemplateIssue {
            id: if direct { request.id.clone() } else { request.source.object_id.clone() },
            identifier: ticket.and_then(|ticket| ticket.identifier.clone()).unwrap_or_else(|| request.id.clone()),
            title: request.title.clone(),
            description: request.body.clone(),
            priority: ticket.and_then(|ticket| ticket.priority),
            state: ticket.and_then(|ticket| ticket.state.clone()),
            branch_name: None,
            url: request.source.url.clone(),
            labels: ticket.map(|ticket| ticket.labels.clone()).unwrap_or_default(),
            blocked_by: Vec::new(),
            created_at: iso_time(created_at)?,
            updated_at: iso_time(request.updated_at)?,
        })
    }
}

/// What the `issue` variable reads of a request: its revision's text and source, its times and its original ticket.
#[derive(Clone, Debug, PartialEq)]
pub struct TemplateRequest {
    pub id: String,
    pub title: String,
    pub body: String,
    pub source: WorkRequestSource,
    /// Milliseconds since the epoch, as the time below.
    pub created_at: f64,
    pub updated_at: f64,
    pub ticket: Option<TicketSnapshot>,
}

impl From<&WorkRequest> for TemplateRequest {
    fn from(request: &WorkRequest) -> TemplateRequest {
        TemplateRequest {
            id: request.id.clone(),
            title: request.title.clone(),
            body: request.body.clone(),
            source: request.source.clone(),
            created_at: request.created_at,
            updated_at: request.updated_at,
            ticket: request.ticket.get().cloned(),
        }
    }
}

/// A request's time outside the range of a date, which has no ISO text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InvalidTime;

impl fmt::Display for InvalidTime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("invalid time value")
    }
}

impl std::error::Error for InvalidTime {}

fn iso_time(time: f64) -> Result<Option<String>, InvalidTime> {
    if !time.is_finite() {
        return Ok(None);
    }
    let time = clip(time);
    if time.is_nan() { Err(InvalidTime) } else { Ok(Some(js::iso_string(time))) }
}

/// The work instructions one Codex round of a run receives, whatever work runs it. An administrator's own
/// instructions are plain text and go as they are, braces included. A factory definition's body
/// (`instructions_template`) is a strict template rendered over `request`, the request whose work this is, with the
/// run's fixed request revision over it and its original ticket; work of no request reads the run itself. `attempt`
/// is `earlier_rounds`, the rounds the request (or the work) had before this one, null on its first. A template
/// failure is a [`TemplateError`], which ends the work before Codex starts or a round is used.
pub fn work_instructions(
    run: &Run,
    request: Option<TemplateRequest>,
    earlier_rounds: f64,
    clock: &dyn Fn() -> i64,
) -> base::Result<String> {
    let instructions = &run.profile.harness_instructions;
    if run.profile.instructions_template != Some(true) {
        return Ok(instructions.clone());
    }
    let request = match (request, run.request_snapshot.get()) {
        (Some(request), Some(fixed)) => request.at_revision(fixed),
        (Some(request), None) => request,
        (None, fixed) => TemplateRequest {
            id: run.id.clone(),
            title: fixed.map(|fixed| fixed.title.clone()).unwrap_or_default(),
            body: fixed.map(|fixed| fixed.body.clone()).unwrap_or_default(),
            source: WorkRequestSource::new(RequestSourceProvider::Direct),
            created_at: run.created_at,
            updated_at: run.updated_at,
            ticket: None,
        },
    };
    let input = TemplateInput {
        issue: TemplateIssue::of(&request)?,
        attempt: (earlier_rounds > 0.0).then_some(earlier_rounds),
    };
    Ok(render_work_template(instructions, &input, clock)?)
}

impl TemplateRequest {
    /// The request as its fixed revision states it.
    fn at_revision(self, fixed: &FrozenRequest) -> TemplateRequest {
        TemplateRequest {
            id: fixed.id.clone(),
            title: fixed.title.clone(),
            body: fixed.body.clone(),
            source: WorkRequestSource {
                object_id: fixed.source.object_id.clone(),
                provider: fixed.source.provider,
                revision: fixed.source.revision.clone(),
                url: fixed.source.url.clone(),
            },
            ..self
        }
    }
}
