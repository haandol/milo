//! One ticket's way through a project and a repository of its own.

use std::sync::Arc;
use std::time::Duration;

use base::{Result, bail};
use bytes::Bytes;
use ctx::Ctx;
use http::{Method, Request, header};
use httpc::{Client, HttpClient};
use jsjson::{Object, Raw, Value, arr, obj};
use tokio::time::Instant;

use super::cases::Case;
use super::tracker::{FlowTracker, State, Ticket};
use crate::fixture::{ADMIN_TOKEN, Fixture};
use crate::repository::GUIDE_PATH;
use crate::tree::{items, text};

/// The members who review the flows' pull requests.
pub const REVIEWERS: [&str; 2] = ["reviewer-a", "reviewer-b"];

/// How long a project may show no progress before what is awaited counts as never coming. Work that goes on slowly, as on
/// a loaded machine, is waited for.
const STILL: Duration = Duration::from_secs(60);

/// How often the project is looked at.
const LOOK_EVERY: Duration = Duration::from_millis(250);

/// How often in a row nothing may be running before Milo's time moves on.
const IDLE_LOOKS: u32 = 8;

/// How far Milo's time then moves, so that the next poll and read of the tracker are due.
const INTERVAL_MS: i64 = 61_000;

/// The largest answer of the API that is read.
const ANSWER_LIMIT: usize = 64 * 1024 * 1024;

pub struct Delivery {
    ctx: Ctx,
    pub fixture: Arc<Fixture>,
    pub tracker: Arc<FlowTracker>,
    client: HttpClient,
    url: String,
    /// The team of the tracker whose ticket is delivered.
    team: &'static str,
    repository: String,
    pub project: String,
}

/// Prints what was observed.
pub fn note(what: &str) {
    println!("  {what}");
}

/// Fails with the text unless the condition holds.
pub fn require(holds: bool, otherwise: impl FnOnce() -> String) -> Result<()> {
    if !holds {
        bail!("{}", otherwise());
    }
    Ok(())
}

/// The runs of this kind in a project's state.
pub fn runs_of<'a>(state: &'a Object, kind: &str) -> Vec<&'a Value> {
    items(state.member("runs")).iter().filter(|run| text(run.member("kind")) == kind).collect()
}

/// The project's one pull request; None unless there is exactly one.
pub fn the_pull(state: &Object) -> Option<&Value> {
    match items(state.member("pulls")) {
        [pull] => Some(pull),
        _ => None,
    }
}

/// Whether the pull request is there and its tier is judged.
pub fn is_judged(state: &Object) -> bool {
    the_pull(state).is_some_and(|pull| !text(pull.member("tierJudgment").member("tier")).is_empty())
}

pub fn is_merged(state: &Object) -> bool {
    the_pull(state).is_some_and(|pull| text(pull.member("remote").member("state")) == "merged")
}

/// Whether any run is queued or executing.
fn is_working(state: &Object) -> bool {
    let is_active =
        |run: &Value| matches!(&*text(run.member("status")), "queued" | "running" | "stopping" | "retry_wait");
    items(state.member("runs")).iter().any(is_active)
}

impl Delivery {
    /// Connects a repository and its tracker as an administrator does: the repository's definition is activated, the
    /// baseline is prepared by the runtime and adopted, two members review, Milo merges by tier, and tickets come from the
    /// team's tracker.
    pub async fn connect(
        ctx: &Ctx,
        fixture: Arc<Fixture>,
        tracker: Arc<FlowTracker>,
        url: String,
        case: &Case,
    ) -> Result<Delivery> {
        let mut delivery = Delivery {
            ctx: ctx.clone(),
            fixture,
            tracker,
            client: HttpClient::new(httpc::Options { environment_proxies: false, gzip: false }),
            url,
            team: case.team,
            repository: format!("team/{}", case.name),
            project: String::new(),
        };
        let project = obj! {
            "name" => case.name, "provider" => "github", "origin" => "https://api.github.com",
            "repository" => &delivery.repository, "branch" => "main", "token" => "fixture-source-secret",
            "checks" => arr![obj! { "name" => "test", "command" => arr!["node", "--test"] }],
            "requiredCi" => arr!["test"], "ontologyEnabled" => false,
        };
        delivery.project = delivery.call(Method::POST, "/api/projects", Some(project)).await?.text("id");
        delivery.activate_definition().await?;
        delivery.adopt_baseline().await?;
        for id in REVIEWERS {
            delivery.put(&format!("/members/{id}"), obj! { "role" => "contributor" }).await?;
            delivery.put(&format!("/reviewers/{id}"), obj! { "identity" => id }).await?;
        }
        let revision = delivery.state().await?.member("project").member("revision").clone();
        delivery.post("/review-mode", obj! { "mode" => "apply", "revision" => revision }).await?;
        let connection = obj! {
            "provider" => "linear", "origin" => "https://api.linear.app", "scope" => case.team,
            "token" => "fixture-event-token",
        };
        delivery.post("/event-connections", connection).await?;
        Ok(delivery)
    }

    /// The repository's definition is a candidate until an administrator activates it.
    async fn activate_definition(&self) -> Result<()> {
        fn candidates(state: &Object) -> Vec<&Value> {
            let active = state.member("project").member("profileId");
            items(state.member("profiles")).iter().filter(|profile| profile.member("id") != active).collect()
        }
        let state =
            self.until("the repository's definition is a candidate", |state| candidates(state).len() == 1).await?;
        let id = candidates(&state).first().map(|profile| text(profile.member("id"))).unwrap_or_default();
        let revision = state.member("project").member("revision");
        self.post(&format!("/profiles/{id}/activate"), obj! { "revision" => revision }).await?;
        Ok(())
    }

    async fn adopt_baseline(&self) -> Result<()> {
        fn candidate(state: &Object) -> Option<&Value> {
            match items(state.member("baselines")) {
                [baseline] if text(baseline.member("status")) == "candidate" => Some(baseline),
                _ => None,
            }
        }
        self.post("/runs", obj! { "kind" => "baseline" }).await?;
        let state = self.until("the runtime prepared the baseline", |state| candidate(state).is_some()).await?;
        let baseline = candidate(&state).unwrap_or(&Value::Undefined);
        let path = format!("/baselines/{}/adopt", text(baseline.member("id")));
        self.post(&path, obj! { "revision" => baseline.member("revision") }).await?;
        let is_adopted = |state: &Object| !text(state.member("project").member("baselineId")).is_empty();
        self.until("the baseline is adopted", is_adopted).await?;
        Ok(())
    }

    /// One request of the API as the operator, answered with JSON.
    async fn call(&self, method: Method, path: &str, body: Option<Object>) -> Result<Object> {
        let body = body.map(|body| Bytes::from(body.to_json())).unwrap_or_default();
        let request = Request::builder()
            .method(method.clone())
            .uri(format!("{}{path}", self.url))
            .header(header::AUTHORIZATION, format!("Bearer {ADMIN_TOKEN}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(body)?;
        let answer = self.ctx.run(self.client.send(request)).await??;
        let status = answer.status();
        let answered = self.ctx.run(answer.into_body().read_all(ANSWER_LIMIT)).await??;
        if !status.is_success() {
            bail!("{method} {path} answered {status}: {}", String::from_utf8_lossy(&answered));
        }
        Ok(Raw::new(answered).object().unwrap_or_default())
    }

    async fn on_project(&self, method: Method, path: &str, body: Option<Object>) -> Result<Object> {
        self.call(method, &format!("/api/projects/{}{path}", self.project), body).await
    }

    pub async fn post(&self, path: &str, body: Object) -> Result<Object> {
        self.on_project(Method::POST, path, Some(body)).await
    }

    async fn put(&self, path: &str, body: Object) -> Result<Object> {
        self.on_project(Method::PUT, path, Some(body)).await
    }

    /// The project as its members see it.
    pub async fn state(&self) -> Result<Object> {
        self.on_project(Method::GET, "/state", None).await
    }

    /// Waits for what the project's state must come to show. Once nothing runs, Milo's time moves to its next poll, so the
    /// tracker is read again as in production.
    pub async fn until(&self, what: &str, is_reached: impl Fn(&Object) -> bool) -> Result<Object> {
        let (mut moved, mut last, mut idle) = (Instant::now(), String::new(), 0);
        loop {
            let state = self.state().await?;
            if is_reached(&state) {
                note(what);
                return Ok(state);
            }
            let shown = self.explain(&state);
            if shown != last {
                (moved, last) = (Instant::now(), shown);
            }
            if moved.elapsed() > STILL {
                bail!("never observed that {what}\n{last}");
            }
            idle = if is_working(&state) { 0 } else { idle + 1 };
            if idle >= IDLE_LOOKS {
                self.pass(1).await;
                idle = 0;
            }
            self.ctx.sleep(LOOK_EVERY).await?;
        }
    }

    /// Lets polling intervals pass, with a pass of the control loop after each.
    pub async fn pass(&self, intervals: usize) {
        for _ in 0..intervals {
            self.fixture.pass(&self.ctx, INTERVAL_MS).await;
        }
    }

    /// Where the project stands, by identities, states and codes alone.
    pub fn explain(&self, state: &Object) -> String {
        let pick = |kind: &str, members: &[&'static str]| -> Value {
            let picked = |item: &Value| members.iter().map(|name| (*name, item.member(*name).clone())).collect();
            items(state.member(kind)).iter().map(picked).collect::<Vec<Object>>().into()
        };
        let ticket = self.tracker.ticket(self.team).map(|ticket| {
            obj! { "state" => ticket.state.name(), "comments" => ticket.comments.len() as f64 }
        });
        obj! {
            "runs" => pick("runs", &["kind", "status", "stage", "phase", "failure", "errorCode"]),
            "requests" => pick("requests", &["state", "hold", "stateReason"]),
            "decisions" => pick("decisions", &["status"]),
            "pulls" => pick("pulls", &["status", "mergeState", "mergeReasons", "tierJudgment"]),
            "receipts" => items(state.member("eventReceipts")).len() as f64,
            "ticket" => Value::or_null(ticket),
        }
        .to_json()
    }

    pub fn file_ticket(&self, title: &str, body: &str) {
        self.tracker.file(self.team, title, body);
    }

    pub fn edit_ticket(&self, change: impl FnOnce(&mut Ticket)) {
        self.tracker.edit(self.team, change);
    }

    /// The ticket's state; None before it is filed.
    pub fn ticket_state(&self) -> Option<State> {
        self.tracker.ticket(self.team).map(|ticket| ticket.state)
    }

    /// Whether a comment of the ticket has the text.
    pub fn ticket_says(&self, said: &str) -> bool {
        self.tracker
            .ticket(self.team)
            .is_some_and(|ticket| ticket.comments.values().any(|text| text.contains(said)))
    }

    /// Has both reviewers approve the pull request at the head it has in this state.
    pub fn approve(&self, state: &Object) {
        let remote = the_pull(state).unwrap_or(&Value::Undefined).member("remote");
        let (id, head) = (text(remote.member("remoteId")), text(remote.member("headSha")));
        self.fixture.source.approve(&id, &head, &REVIEWERS.map(|id| format!("user:{id}")));
    }

    /// Merges the pull request at the provider, as a person does.
    pub fn merge_by_hand(&self, id: &str) -> Result<()> {
        let is_merged = self.fixture.source.merge_by_hand(&self.repository, id);
        require(is_merged, || "the provider has no pull request to merge".to_owned())
    }

    /// The guide on the repository's target branch.
    fn delivered_guide(&self) -> String {
        let guide = self.fixture.source.file(&self.repository, GUIDE_PATH);
        guide.unwrap_or_default().trim().to_owned()
    }

    /// Waits for the pull request's tier, has the reviewers approve it and waits for Milo's merge, after which the target
    /// branch holds this guide.
    pub async fn land(&self, expected: &str) -> Result<Object> {
        let state = self.until("the pull request is delivered and its tier judged", is_judged).await?;
        require(self.delivered_guide() != expected, || "the target branch changed before the merge".to_owned())?;
        self.approve(&state);
        self.until("Milo merged it once its tier's reviewers approved", is_merged).await?;
        let delivered = self.delivered_guide();
        require(delivered == expected, || format!("the target branch holds {delivered:?}"))?;
        self.until_done().await
    }

    pub async fn until_done(&self) -> Result<Object> {
        self.until("the ticket is shown as done", |_| self.ticket_state() == Some(State::Done)).await
    }
}
