//! What a member reads of a project's records.

use base::Result;
use cstore::{Role, User};
use ctx::Ctx;
use domain::{Code, ensure};
use httpapp::{Request, Response};
use jsjson::{Object, Raw, Value, obj, to_value};
use records::object;
use routes::{Api, id, project_id};
use store::{Kind, PAGE_SIZE};

use crate::input::{after_id, after_number};

/// The kinds a member may read, in the order a project's state answers them.
pub(crate) const VISIBLE_KINDS: [Kind; 19] = [
    Kind::Reviewers,
    Kind::Profiles,
    Kind::Baselines,
    Kind::Ontologies,
    Kind::Requests,
    Kind::Decisions,
    Kind::Runs,
    Kind::Pulls,
    Kind::Examples,
    Kind::Policies,
    Kind::EventConnections,
    Kind::EventReceipts,
    Kind::Feedback,
    Kind::Reviews,
    Kind::Evolutions,
    Kind::EvaluationCases,
    Kind::Benchmarks,
    Kind::FactoryDefinitions,
    Kind::FactoryLoopDefinitions,
];

/// The records or revisions of a page.
const PAGE: usize = 100;

/// The records as this role may see them. Every read of a project passes through here: each member sees the provider
/// accounts of the reviewers, but the emails of their commits are personal data only administrators see.
pub(crate) fn visible_rows(kind: Kind, rows: Vec<Raw>, role: Role) -> Result<Value> {
    if kind != Kind::Reviewers || role == Role::Admin {
        return Ok(rows.into());
    }
    let without_emails = |reviewer: &Raw| {
        let mut reviewer = object(reviewer)?;
        reviewer.delete("commitEmails");
        Ok(reviewer)
    };
    rows.iter().map(without_emails).collect::<Result<Vec<_>>>().map(Value::from)
}

/// The kind the path names; one no member may read is `invalid_input`, whoever asks.
fn visible_kind(request: &Request) -> Result<Kind> {
    let kind = request.param("kind").and_then(Kind::parse).filter(|kind| VISIBLE_KINDS.contains(kind));
    Ok(kind.ok_or(Code::InvalidInput)?)
}

/// The actor, who must be a member of the project the path names.
async fn member(api: &Api, ctx: &Ctx, request: &Request) -> Result<User> {
    let actor = api.actor(ctx, request).await?;
    api.context().project(ctx, &actor.id, project_id(request), Role::Viewer).await?;
    Ok(actor)
}

/// The role of a member of the project the path names (see [`member`]).
async fn member_role(api: &Api, ctx: &Ctx, request: &Request) -> Result<Role> {
    let actor = member(api, ctx, request).await?;
    api.context().role(ctx, &actor.id, project_id(request)).await
}

/// A page and where the next one starts: at the last row's `cursor` while the page is full, otherwise nowhere.
fn page(kind: Kind, rows: Vec<Raw>, role: Role, cursor: &str) -> Result<Object> {
    let last = rows.last().filter(|_| rows.len() == PAGE).map(object).transpose()?;
    let next = Value::or_null(last.map(|last| last.member(cursor).clone()));
    Ok(obj! { "items" => visible_rows(kind, rows, role)?, "nextCursor" => next })
}

pub(crate) async fn collection(api: &Api, ctx: &Ctx, request: &Request, _: &mut Response) -> Result<Object> {
    let kind = visible_kind(request)?;
    let role = member_role(api, ctx, request).await?;
    let after = after_id(&request.query_value())?;
    let rows = api.context().store.page(ctx, kind, Some(project_id(request)), &after, PAGE).await?;
    page(kind, rows, role, "id")
}

pub(crate) async fn revisions(api: &Api, ctx: &Ctx, request: &Request, _: &mut Response) -> Result<Object> {
    let kind = visible_kind(request)?;
    let role = member_role(api, ctx, request).await?;
    let after = after_number(&request.query_value())?;
    let store = &api.context().store;
    let rows = store.revisions(ctx, kind, id(request), project_id(request), after, PAGE).await?;
    page(kind, rows, role, "revision")
}

/// How a control job of the project stands: its result once it completed, and the public failure it ended with.
pub(crate) async fn control_job(api: &Api, ctx: &Ctx, request: &Request, _: &mut Response) -> Result<Object> {
    member(api, ctx, request).await?;
    let job = object(&api.context().store.require(ctx, Kind::ControlJobs, id(request)).await?)?;
    ensure(job.text("projectId") == project_id(request), Code::NotFound)?;
    let is_completed = job.string("state").is_some_and(|state| state == "completed");
    let message = |code: &str| Code::parse(code).map(Code::message).unwrap_or_default();
    let failure = |code: String| obj! { "code" => &code, "message" => message(&code) };
    Ok(obj! {
        "state" => job.member("state"),
        "result" => Value::or_null(is_completed.then(|| job.member("result").clone())),
        "error" => Value::or_null(job.truthy("error").then(|| failure(job.text("error")))),
    })
}

pub(crate) async fn audit(api: &Api, ctx: &Ctx, request: &Request, _: &mut Response) -> Result<Object> {
    member(api, ctx, request).await?;
    let after = after_number(&request.query_value())?;
    let entries = api.context().store.history(ctx, project_id(request), after, PAGE_SIZE).await?;
    Ok(obj! { "items" => to_value(&entries)? })
}
