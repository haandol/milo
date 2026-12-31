//! A fixture that serves tests, called as its clients call it.

use bytes::Bytes;
use ctx::Ctx;
use http::{Method, Request, header};
use http_body_util::{BodyExt, Full};
use httpapp::local::Service;
use jsjson::{Object, Raw, Value, arr, obj};
use persistence::Environment;
use storetest::Table;

use crate::fixture::{ADMIN_TOKEN, Fixture};
use crate::tree::{items, text};

/// How often a test lets time pass before what it waits for counts as never coming.
const PASSES: usize = 40;

/// The definition of the test's repositories.
pub const DEFINITION: &str = "---\nchecks:\n  - name: test\n    command: [node, --test]\n    kind: test\n  - name: lint\n    \
    command: [npm, run, lint]\n    kind: lint\nrequiredCi: [test]\n---\nKeep the guide to one line.\n";

pub struct World {
    pub fixture: Fixture,
    _table: Table,
}

impl World {
    /// None skips the test.
    pub async fn new() -> Option<World> {
        let table = Table::create().await?;
        let (ctx, store) = (Ctx::background(), apitest::store(&table));
        let origin = "http://127.0.0.1:4312".to_owned();
        let fixture = crate::for_tests(&ctx, store, origin, &Environment::default()).await.unwrap();
        Some(World { fixture, _table: table })
    }

    /// The status and the JSON object of the answer to a request with this body.
    pub async fn send(
        &self,
        method: Method,
        path: &str,
        token: Option<&str>,
        body: impl Into<Bytes>,
    ) -> (u16, Object) {
        let mut request = Request::builder().method(method).uri(path).header(header::HOST, "127.0.0.1:4312");
        if let Some(token) = token {
            request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
        }
        let body = Full::new(body.into()).map_err(|never| match never {}).boxed_unsync();
        let request = request.header(header::CONTENT_TYPE, "application/json").body(body).unwrap();
        let answer = self.fixture.answer(request).await;
        let status = answer.status().as_u16();
        let body = answer.into_body().collect().await.unwrap().to_bytes();
        (status, Raw::new(body).object().unwrap_or_default())
    }

    async fn operator(&self, method: Method, path: &str, body: Option<Object>) -> Object {
        let body = body.map(|body| body.to_json()).unwrap_or_default();
        let (status, answer) = self.send(method, path, Some(ADMIN_TOKEN), body).await;
        assert!((200..300).contains(&status), "{path} answered {status}: {}", answer.to_json());
        answer
    }

    pub async fn control(&self, name: &str, input: Object) -> Object {
        self.operator(Method::POST, &format!("/__fixture/{name}"), Some(input)).await
    }

    pub async fn post(&self, path: &str, body: Object) -> Object {
        self.operator(Method::POST, path, Some(body)).await
    }

    pub async fn put(&self, path: &str, body: Object) -> Object {
        self.operator(Method::PUT, path, Some(body)).await
    }

    /// Connects the repository and answers the project's path.
    pub async fn connect(&self, repository: &str) -> String {
        let checks = arr![
            obj! { "name" => "test", "command" => arr!["node", "--test"] },
            obj! { "name" => "lint", "command" => arr!["npm", "run", "lint"] },
        ];
        let project = obj! {
            "name" => repository, "provider" => "github", "origin" => "https://api.github.com",
            "repository" => repository, "branch" => "main", "token" => "fixture-source-secret", "checks" => checks,
            "requiredCi" => arr!["test"], "ontologyEnabled" => false,
        };
        format!("/api/projects/{}", self.post("/api/projects", project).await.text("id"))
    }

    pub async fn state(&self, project: &str) -> Object {
        self.operator(Method::GET, &format!("{project}/state"), None).await
    }

    /// Lets Milo work until the project's state shows what is asked for.
    pub async fn until(&self, project: &str, what: &str, is_reached: impl Fn(&Object) -> bool) -> Object {
        for _ in 0..PASSES {
            let state = self.state(project).await;
            if is_reached(&state) {
                return state;
            }
            self.control("advance", obj! { "ms" => 61_000 }).await;
            self.fixture.pass(&Ctx::background(), 0).await;
        }
        let state = self.state(project).await;
        let runs = items(state.member("runs")).iter();
        let runs: Vec<_> = runs.map(|run| (text(run.member("kind")), text(run.member("status")))).collect();
        panic!("never observed that {what}: {runs:?} {}", state.member("requests").to_json());
    }
}

/// The path of a project's record of this kind.
pub fn of(project: &str, kind: &str, record: &Value, action: &str) -> String {
    format!("{project}/{kind}/{}/{action}", text(record.member("id")))
}
