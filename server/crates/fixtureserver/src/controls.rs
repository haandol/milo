//! The controls of the fixture: `POST /__fixture/<name>` with the operator's token and a JSON object.
//!
//! With them a test lets Milo's time pass, arranges what stands outside Milo, and reads what Milo and the provider hold.

#[cfg(test)]
#[path = "controls_tests.rs"]
mod controls_tests;

use async_trait::async_trait;
use base::Result;
use bytes::Bytes;
use cstore::Project;
use ctx::Ctx;
use domain::Failure;
use factory_loop_domain::DEFAULT_DEFINITION;
use http::{Method, Request, Response, StatusCode, header};
use http_body_util::{BodyExt, Full};
use httpapp::local::{Body, Service, read};
use jsjson::{Object, Raw, Value, obj};
use profile::factory_definition_record_id;
use store::{Kind, PAGE_SIZE};

use crate::fixture::{ADMIN_TOKEN, Fixture, add_member};
use crate::repository::Files;
use crate::runner::Verification;

/// Where the controls are.
const CONTROLS: &str = "/__fixture/";

/// Why a control has no answer.
#[derive(Debug)]
enum Refusal {
    /// The request is none that the control runs.
    Unasked(StatusCode, &'static str),
    /// What the control does failed.
    Failed(base::Error),
}

impl From<base::Error> for Refusal {
    fn from(error: base::Error) -> Refusal {
        Refusal::Failed(error)
    }
}

type Answer = Result<Object, Refusal>;

fn refuse<T>(status: StatusCode, reason: &'static str) -> Result<T, Refusal> {
    Err(Refusal::Unasked(status, reason))
}

/// The member as the caller read it, which the control needs.
fn required<T>(member: Option<T>, reason: &'static str) -> Result<T, Refusal> {
    member.map_or_else(|| refuse(StatusCode::BAD_REQUEST, reason), Ok)
}

fn done() -> Answer {
    Ok(obj! { "ok" => true })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Control {
    Advance,
    Verification,
    BaseFiles,
    MergePull,
    Records,
    History,
    SourceState,
    AddUser,
    CanMerge,
    Defaults,
}

impl Control {
    fn named(name: &str) -> Option<Control> {
        Some(match name {
            "advance" => Control::Advance,
            "verification" => Control::Verification,
            "base-files" => Control::BaseFiles,
            "merge-pull" => Control::MergePull,
            "records" => Control::Records,
            "history" => Control::History,
            "source-state" => Control::SourceState,
            "add-user" => Control::AddUser,
            "can-merge" => Control::CanMerge,
            "defaults" => Control::Defaults,
            _ => return None,
        })
    }
}

/// The API, and the controls beside it.
#[async_trait]
impl Service for Fixture {
    async fn answer(&self, request: Request<Body>) -> Response<Body> {
        let path = request.uri().path().to_owned();
        let Some(name) = path.strip_prefix(CONTROLS) else {
            return self.app.answer(request).await;
        };
        let (status, body) = match self.run(name, request).await {
            Ok(answer) => (StatusCode::OK, answer),
            Err(Refusal::Unasked(status, reason)) => (status, obj! { "error" => reason }),
            Err(Refusal::Failed(error)) => {
                println!("fixture control {path} failed: {error}");
                match error.find::<Failure>() {
                    Some(failure) => (StatusCode::CONFLICT, obj! { "error" => failure.code.as_str() }),
                    // Only the tests that hold the operator's token read it.
                    None => (StatusCode::INTERNAL_SERVER_ERROR, obj! { "error" => error.to_string() }),
                }
            }
        };
        json(status, &body)
    }
}

fn json(status: StatusCode, body: &Object) -> Response<Body> {
    let body = Full::new(Bytes::from(body.to_json())).map_err(|never| match never {}).boxed_unsync();
    let mut response = Response::new(body);
    *response.status_mut() = status;
    let content_type = header::HeaderValue::from_static("application/json; charset=utf-8");
    response.headers_mut().insert(header::CONTENT_TYPE, content_type);
    response
}

impl Fixture {
    /// Runs the control the request asks for, once it is a control and the operator's.
    async fn run(&self, name: &str, request: Request<Body>) -> Answer {
        let control = Control::named(name).filter(|_| request.method() == Method::POST);
        let Some(control) = control else {
            return refuse(StatusCode::NOT_FOUND, "no such fixture control");
        };
        let stated = request.headers().get(header::AUTHORIZATION);
        if stated.is_none_or(|stated| stated.as_bytes() != format!("Bearer {ADMIN_TOKEN}").as_bytes()) {
            return refuse(StatusCode::FORBIDDEN, "fixture only");
        }
        let input = match read(request.into_body()).await {
            Ok(body) if body.is_empty() => Some(Object::new()),
            Ok(body) => Raw::new(body).object(),
            Err(_) => None,
        };
        let input = required(input, "a JSON object is required")?;
        let _passing = self.passing.lock().await;
        self.control(&Ctx::background(), control, &input).await
    }

    /// Runs one control. A member that is null or of another type than the control takes counts as missing.
    async fn control(&self, ctx: &Ctx, control: Control, input: &Object) -> Answer {
        let text = |name: &str| input.string(name).map(ToString::to_string);
        match control {
            Control::Advance => {
                self.advance(ctx, input.number("ms").unwrap_or_default() as i64).await?;
                done()
            }
            Control::Verification => {
                let verification = match text("mode").as_deref() {
                    None | Some("") => Verification::Passed,
                    Some("lint-excluded") => Verification::LintExcluded,
                    Some("other-digest") => Verification::OtherDigest,
                    Some(_) => return refuse(StatusCode::BAD_REQUEST, "mode is lint-excluded or other-digest"),
                };
                if let Some(runner) = &self.runner {
                    runner.verify_with(verification);
                }
                done()
            }
            Control::BaseFiles => {
                let file =
                    |(path, content): (_, &Value)| Some((ToString::to_string(path), content.as_js()?.to_string()));
                let files: Option<Files> = input.object("files").and_then(|files| files.iter().map(file).collect());
                self.source.set_base_files(required(files, "files are required")?);
                done()
            }
            Control::MergePull => {
                self.merge_pull(ctx, &required(text("projectId"), "projectId is required")?).await
            }
            Control::Records => self.records(ctx, input).await,
            Control::History => self.history(ctx, &required(text("projectId"), "projectId is required")?).await,
            Control::SourceState => self.source_state(),
            Control::AddUser => {
                let id = required(text("id").filter(|id| !id.is_empty()), "id is required")?;
                add_member(ctx, &self.store, &id).await?;
                Ok(obj! { "user" => self.store.require(ctx, Kind::Users, &id).await? })
            }
            Control::CanMerge => {
                self.source.allow_merges(required(input.bool("value"), "value is required")?);
                done()
            }
            // Milo's own factory loop definition, which a baseline proposes to a repository that has none.
            Control::Defaults => Ok(obj! { "factoryLoopDefinition" => DEFAULT_DEFINITION.as_str() }),
        }
    }

    /// Lets time pass and does what Milo does meanwhile: queued work runs to its end, and every project's default branch is
    /// observed.
    async fn advance(&self, ctx: &Ctx, ms: i64) -> Result<()> {
        self.time.pass(ms);
        self.services.runs.tick(ctx).await?;
        self.services.runs.idle(ctx).await?;
        self.services.factory_definitions.observe_all(ctx, None).await
    }

    /// Merges the project's first pull request at the provider, as a person does.
    async fn merge_pull(&self, ctx: &Ctx, project_id: &str) -> Answer {
        let project = self.store.require(ctx, Kind::Projects, project_id).await?;
        let project: Project = cstore::decode(&project).map_err(base::Error::from)?;
        let pulls = self.store.list(ctx, Kind::Pulls, Some(project_id)).await?;
        let pull = pulls.first().and_then(|pull| pull.object());
        let id = pull.map(|pull| pull.member("remote").member("remoteId").clone());
        let id = id.as_ref().and_then(Value::as_js).map(ToString::to_string);
        if id.is_some_and(|id| self.source.merge_by_hand(&project.connection.repository, &id)) {
            return done();
        }
        refuse(StatusCode::NOT_FOUND, "no pull request")
    }

    /// The records of a kind, of one project or of every one; with `id` that one, and with a project's id as `definition`
    /// the record of its product definition. A record that is not there is null.
    async fn records(&self, ctx: &Ctx, input: &Object) -> Answer {
        let text = |name: &str| input.string(name).map(ToString::to_string);
        let kind = required(text("kind"), "kind is required")?;
        let kind = required(Kind::parse(&kind), "no record is of this kind")?;
        let definition = text("definition").map(|project_id| factory_definition_record_id(&project_id));
        if let Some(id) = definition.or_else(|| text("id")) {
            return Ok(obj! { "record" => Value::or_null(self.store.get(ctx, kind, &id).await?) });
        }
        Ok(obj! { "records" => self.store.list(ctx, kind, text("projectId").as_deref()).await? })
    }

    /// Everything the audit has of the project, in order.
    async fn history(&self, ctx: &Ctx, project_id: &str) -> Answer {
        let mut entries = Vec::new();
        loop {
            let after = entries.last().map_or(0, |last: &store::AuditEntry| last.sequence);
            let page = self.store.history(ctx, project_id, after, PAGE_SIZE).await?;
            let is_last = page.len() < PAGE_SIZE;
            entries.extend(page);
            if is_last {
                return Ok(obj! { "entries" => json_of(&entries)? });
            }
        }
    }

    /// How often Milo published and merged, and what it published last.
    fn source_state(&self) -> Answer {
        let written = self.source.written();
        let (changes, body, is_draft) = match &written.last_publication {
            Some(last) => (json_of(&last.changes)?, last.body.as_str().into(), last.draft),
            None => (Value::Null, Value::Null, false),
        };
        Ok(obj! {
            "publishCount" => written.publications as f64,
            "mergeCount" => written.merges as f64,
            "lastPublish" => obj! { "changes" => changes, "body" => body, "draft" => is_draft },
        })
    }
}

fn json_of(value: &impl serde::Serialize) -> Result<Value> {
    Ok(jsjson::to_value(value)?)
}
