//! The `run.cost` line of the operational log: what an ended run's line has, and what it leaves out.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use cstore::Run;
use jsjson::{Object, Value, arr, obj};
use observability::FactoryTelemetry;
use platform::{Context, Dependencies, RunEndObserver};
use rules::run_cost::Prices;
use rules::telemetry::run_trace_id;
use store::Kind;
use storetest::Document;

use crate::support::World;

/// The world with its change run queued again after spending tokens and half an hour, and a factory telemetry that is
/// told of the runs that end and writes its lines to `lines`.
struct Installation {
    world: World,
    context: Arc<Context>,
    telemetry: Arc<FactoryTelemetry>,
    lines: Arc<Mutex<Vec<String>>>,
}

impl Installation {
    async fn start(prices: Prices) -> Option<Installation> {
        let world = World::start().await?;
        let usage = obj! { "inputTokens" => 1_000_000, "outputTokens" => 250_000, "cachedInputTokens" => 500_000 };
        let change = |run: Object| run.with("status", "queued").with("usage", usage).with("activeMs", 1_800_000);
        world.edit(Kind::Runs, &world.run_id, change).await;
        let lines: Arc<Mutex<Vec<String>>> = Arc::default();
        let log = lines.clone();
        let context = Arc::new(
            Context::new(Dependencies {
                prices,
                operations_log: Some(Arc::new(move |entry| log.lock().unwrap().push(entry.line()))),
                ..world.dependencies()
            })
            .expect("a context"),
        );
        let telemetry = Arc::new(FactoryTelemetry::new(context.clone()));
        let observer: Arc<dyn RunEndObserver> = telemetry.clone();
        context.observe_run_ends(Arc::downgrade(&observer));
        Some(Installation { world, context, telemetry, lines })
    }

    /// Ends the run as a feature does, through the context's store, and answers its line.
    async fn end(&self) -> Object {
        let world = &self.world;
        let run = world.record(Kind::Runs, &world.run_id).await;
        let revision = run.number("revision").expect("a revision") as i64;
        world.put(&*self.context.store, Kind::Runs, run.with("status", "cancelled"), revision).await;
        self.line()
    }

    /// The line of the world's run, as if it had been the request's and ended now.
    async fn line_of(&self, request_id: &str) -> Object {
        let world = &self.world;
        let run = world.record(Kind::Runs, &world.run_id).await.with("requestId", request_id);
        let run: Run = cstore::decode(run.to_json().as_bytes()).expect("a run");
        self.telemetry.run_ended(&world.ctx, &run).await;
        self.line()
    }

    /// The one line written since the last look.
    fn line(&self) -> Object {
        let lines = std::mem::take(&mut *self.lines.lock().unwrap());
        let [line] = &lines[..] else { panic!("not one line: {lines:?}") };
        let line = jsjson::parse(line.trim_end()).expect("a JSON line");
        line.as_object().expect("an object").clone()
    }
}

fn prices(input: f64, cached: f64, output: f64, runtime: Option<f64>) -> Prices {
    Prices {
        input_per_million: Some(input),
        cached_input_per_million: Some(cached),
        output_per_million: Some(output),
        runtime_per_hour: runtime,
    }
}

#[tokio::test]
async fn an_ended_run_logs_its_use_its_prices_and_the_estimate_its_end_froze() {
    let Some(installation) = Installation::start(prices(2.0, 0.5, 8.0, Some(0.5))).await else { return };
    let world = &installation.world;
    let line = installation.end().await;
    // Half a million new input tokens cost 1, as many cached ones 0.25, the output 2, and half an hour 0.25.
    let wanted = obj! {
        "log" => "milo_operations",
        "event" => "run.cost",
        "at" => world.time.now(),
        "projectId" => &world.project_id,
        "requestId" => &world.request_id,
        "runId" => &world.run_id,
        "kind" => "change",
        "model" => "fixture-only",
        "inputTokens" => 1_000_000,
        "cachedInputTokens" => 500_000,
        "outputTokens" => 250_000,
        "activeMs" => 1_800_000,
        "inputPricePerMillion" => 2,
        "cachedInputPricePerMillion" => 0.5,
        "outputPricePerMillion" => 8,
        "runtimePricePerHour" => 0.5,
        "estimatedUsd" => 3.5,
        "canary" => false,
        "adrPaths" => arr![],
        "traceId" => run_trace_id(&world.run_id),
    };
    // Nothing else is on the line, so neither the request's text nor a secret is.
    assert_eq!(line.to_json(), wanted.to_json());

    // An estimate is of the prices of its own end, whatever they are now.
    let estimate =
        world.record(Kind::Runs, &world.run_id).await.object("costEstimate").expect("an estimate").clone();
    let frozen = estimate.object("prices").expect("its prices").clone().with("outputPerMillion", 16);
    let later = |run: Object| run.with("costEstimate", estimate.with("prices", frozen).with("usd", 5.5));
    world.edit(Kind::Runs, &world.run_id, later).await;
    let line = installation.line_of(&world.request_id).await;
    assert_eq!((line.number("outputPricePerMillion"), line.number("estimatedUsd")), (Some(16.0), Some(5.5)));
}

#[tokio::test]
async fn without_every_price_there_is_a_line_and_no_estimate() {
    let Some(installation) = Installation::start(prices(2.0, 0.5, 8.0, None)).await else { return };
    let line = installation.end().await;
    assert_eq!(line.get("estimatedUsd"), Some(&Value::Null));
    assert_eq!(
        (line.number("inputPricePerMillion"), line.get("runtimePricePerHour")),
        (Some(2.0), Some(&Value::Null))
    );
    assert_eq!((line.number("inputTokens"), line.number("activeMs")), (Some(1_000_000.0), Some(1_800_000.0)));
}

/// The ticket a request came from.
fn ticket(identifier: &str) -> Object {
    obj! {
        "createdAt" => Value::Null,
        "identifier" => identifier,
        "labels" => arr![],
        "observedAt" => 0,
        "priority" => Value::Null,
        "state" => Value::Null,
    }
}

/// Stores a decision of the request, owned by the ADR of this path.
async fn put_decision(world: &World, id: &str, request_id: &str, status: &str, path: &str) {
    let owner = obj! {
        "path" => path,
        "question" => "q",
        "boundary" => "b",
        "mode" => "amend",
        "rationale" => Value::Null,
        "branchOf" => Value::Null,
    };
    let decision = obj! {
        "id" => id,
        "projectId" => &world.project_id,
        "revision" => 1,
        "createdAt" => 1,
        "updatedAt" => 1,
        "requestId" => request_id,
        "title" => "Decision title",
        "body" => "Decision body",
        "verification" => arr![],
        "prerequisites" => arr![],
        "basis" => "basis",
        "status" => status,
        "approvedBy" => Value::Null,
        "approvedPrerequisites" => arr![],
        "scope" => obj! {
            "contextIds" => arr![],
            "ruleIds" => arr![],
            "handoffIds" => arr![],
            "scenarioIds" => arr![],
            "owner" => owner,
        },
    };
    world.put(&*world.store, Kind::Decisions, decision, 0).await;
}

#[tokio::test]
async fn the_line_names_the_ticket_and_the_plain_paths_of_approved_decisions() {
    let Some(installation) = Installation::start(Prices::default()).await else { return };
    let world = &installation.world;
    world.edit(Kind::Requests, &world.request_id, |request| request.with("ticket", ticket("ABC-123"))).await;
    let decisions = [
        ("decision-1", &*world.request_id, "approved", "docs/adr/orders/0001-order.md"),
        ("decision-2", &*world.request_id, "proposed", "docs/adr/drafts/0001-draft.md"),
        ("decision-3", &*world.request_id, "approved", "docs/adr/주문/0001.md"),
        ("decision-4", "another-request", "approved", "docs/adr/other/0001-other.md"),
    ];
    for (id, request_id, status, path) in decisions {
        put_decision(world, id, request_id, status, path).await;
    }
    let line = installation.end().await;
    assert_eq!(line.text("ticket"), "ABC-123");
    assert_eq!(line.member("adrPaths").to_json(), r#"["docs/adr/orders/0001-order.md"]"#);
}

#[tokio::test]
async fn work_split_or_discovered_from_a_canary_is_canary_work() {
    let Some(installation) = Installation::start(Prices::default()).await else { return };
    let world = &installation.world;
    let canary = obj! {
        "day" => "2026-12-08",
        "deadline" => 1_900_000_100_000_i64,
        "outcome" => "running",
        "judgedAt" => Value::Null,
        "cleanedAt" => Value::Null,
    };
    // Each request and the one it was split from or discovered in; "loop-1" and "loop-2" name each other.
    let parents = [
        ("part", "canary"),
        ("found-in-part", "part"),
        ("plain", world.request_id.as_str()),
        ("loop-1", "loop-2"),
        ("loop-2", "loop-1"),
        ("orphan", "nowhere"),
    ];
    let store = async |id: &str, change: &dyn Fn(Object) -> Object| {
        world.copy(Kind::Requests, &world.request_id, id, |request| change(request.with("logicalKey", id))).await;
    };
    store("canary", &|request| request.with("canary", canary.clone())).await;
    for (id, parent) in parents {
        store(id, &|request| request.with("parentId", parent)).await;
    }
    let mut canary_work = Vec::new();
    for id in ["canary", "part", "found-in-part", "plain", "loop-1", "orphan", "nowhere"] {
        if installation.line_of(id).await.bool("canary") == Some(true) {
            canary_work.push(id);
        }
    }
    assert_eq!(canary_work, ["canary", "part", "found-in-part"]);
}

#[tokio::test]
async fn what_cannot_be_read_is_left_out_of_the_line() {
    let Some(installation) = Installation::start(prices(2.0, 0.5, 8.0, Some(0.5))).await else { return };
    let world = &installation.world;
    let broken = |kind: Kind, id: &str| Document::new(kind.as_str(), id, &world.project_id, 9, r#"{"id":7}"#);
    world.table.write(&[broken(Kind::Requests, &world.request_id), broken(Kind::Decisions, "decision-1")]).await;
    let line = installation.end().await;
    assert_eq!((line.text("runId"), line.text("requestId")), (world.run_id.clone(), world.request_id.clone()));
    assert_eq!((line.number("estimatedUsd"), line.bool("canary")), (Some(3.5), Some(false)));
    assert_eq!(line.member("adrPaths").to_json(), "[]");
    assert!(!line.has("ticket"));
}

/// The rows a query of the operating guide answers from these lines of the log, oldest first, as CloudWatch Logs Insights
/// reads them: each member of a line is a field, and so is the line itself.
fn rows(query: &str, lines: &[String]) -> Vec<Object> {
    let fields = |line: &String| {
        let line = line.trim_end();
        let parsed = jsjson::parse(line).expect("a JSON line").as_object().expect("an object").clone();
        parsed.with("@message", line)
    };
    let mut rows: Vec<Object> = lines.iter().map(fields).collect();
    for command in query.split("\n| ") {
        let (command, rest) = command.split_once(' ').expect("a command and its arguments");
        match command {
            "fields" | "sort" => {}
            "filter" => {
                for condition in rest.split(" and ") {
                    rows.retain(|row| holds(condition, row));
                }
            }
            "stats" => rows = stats(rest, &rows),
            command => panic!("an unknown command {command}"),
        }
    }
    rows
}

fn holds(condition: &str, row: &Object) -> bool {
    if let Some((field, text)) = condition.split_once(" not like ") {
        return !row.text(field).contains(text.trim_matches('\''));
    }
    if let Some((field, text)) = condition.split_once(" like ") {
        return row.text(field).contains(text.trim_matches('\''));
    }
    let (field, text) = condition.split_once(" = ").expect("a comparison");
    row.text(field) == text.trim_matches('"')
}

/// The functions' values for each group of the rows; a row that lacks a field they read fails the test.
fn stats(functions: &str, rows: &[Object]) -> Vec<Object> {
    let (functions, group) = functions.split_once(" by ").unwrap_or((functions, ""));
    let mut groups: BTreeMap<String, Vec<&Object>> = BTreeMap::new();
    for row in rows {
        groups.entry(row.text(group)).or_default().push(row);
    }
    let of = |(of_group, rows): (String, Vec<&Object>)| {
        let mut answer = Object::new();
        if !group.is_empty() {
            answer.set(group, of_group);
        }
        for function in functions.split(", ") {
            let (call, name) = function.split_once(" as ").expect("a name");
            let (call, field) = call.trim_end_matches(')').split_once('(').expect("a function");
            let numbers =
                || rows.iter().map(|row| row.number(field).unwrap_or_else(|| panic!("no number {field}")));
            let value: Value = match call {
                "count" => rows.len().into(),
                "sum" => numbers().sum::<f64>().into(),
                "latest" => rows[rows.len() - 1].get(field).unwrap_or_else(|| panic!("no {field}")).clone(),
                call => panic!("an unknown function {call}"),
            };
            answer.set(name, value);
        }
        answer
    };
    groups.into_iter().map(of).collect()
}

/// The queries of the operating guide that add the cost of runs up, by what each is for.
fn guide_queries() -> [String; 3] {
    let guide = std::fs::read_to_string(apitest::repository().join("docs/operations.md")).expect("the guide");
    ["\nBy ticket:", "\nBy ADR path", "\nBy project:"].map(|title| {
        let (_, after) = guide.split_once(title).unwrap_or_else(|| panic!("no query {title:?}"));
        after.split("```\n").nth(1).expect("a query").trim_end().to_owned()
    })
}

#[tokio::test]
async fn the_guides_queries_add_up_each_runs_last_line_without_canary_work() {
    let Some(installation) = Installation::start(Prices::default()).await else { return };
    let world = &installation.world;
    let canary = obj! {
        "day" => "2026-12-08",
        "deadline" => 1_900_000_100_000_i64,
        "outcome" => "running",
        "judgedAt" => Value::Null,
        "cleanedAt" => Value::Null,
    };
    let requests = [
        ("first", obj! { "ticket" => ticket("ABC-1") }),
        ("second", obj! { "ticket" => ticket("ABC-2"), "projectId" => "refunds" }),
        ("canary", obj! { "ticket" => ticket("ABC-1"), "canary" => canary }),
        ("canary-part", obj! { "ticket" => ticket("ABC-1"), "parentId" => "canary" }),
    ];
    for (id, change) in requests {
        let request = |mut request: Object| {
            request.extend(change);
            request.with("logicalKey", id)
        };
        world.copy(Kind::Requests, &world.request_id, id, request).await;
        let path = if id == "second" { "docs/adr/refunds/0001-refund.md" } else { "docs/adr/orders/0001-order.md" };
        put_decision(world, &format!("decision-{id}"), id, "approved", path).await;
    }
    let price = obj! {
        "inputPerMillion" => 1, "cachedInputPerMillion" => 1, "outputPerMillion" => 1, "runtimePerHour" => 1,
    };
    // The first run ended, was resumed and ended again at a higher cost.
    for (id, request_id, project_id, usd) in [
        ("run-1", "first", &*world.project_id, 1.0),
        ("run-2", "first", &world.project_id, 0.5),
        ("run-3", "second", "refunds", 2.0),
        ("run-4", "canary", &world.project_id, 64.0),
        ("run-5", "canary-part", &world.project_id, 128.0),
        ("run-1", "first", &world.project_id, 3.0),
    ] {
        let estimate = obj! { "usd" => usd, "prices" => price.clone(), "at" => 1 };
        let run = world.record(Kind::Runs, &world.run_id).await.with("id", id).with("projectId", project_id);
        let run = run.with("requestId", request_id).with("costEstimate", estimate);
        let run: Run = cstore::decode(run.to_json().as_bytes()).expect("a run");
        installation.telemetry.run_ended(&world.ctx, &run).await;
    }

    let lines = installation.lines.lock().unwrap().clone();
    let [by_ticket, by_path, by_project] = guide_queries().map(|query| rows(&query, &lines));
    let total = |usd: f64, runs: usize| obj! { "estimatedUsd" => usd, "runs" => runs };
    let of = |name: &str, group: &str, usd, runs| {
        let mut row = obj! { name => group };
        row.extend(total(usd, runs));
        row
    };
    assert_eq!(by_ticket, [of("ticket", "ABC-1", 3.5, 2), of("ticket", "ABC-2", 2.0, 1)]);
    assert_eq!(by_path, [total(3.5, 2)]);
    let mut projects = [of("project", &world.project_id, 3.5, 2), of("project", "refunds", 2.0, 1)];
    projects.sort_by_key(|row| row.text("project"));
    assert_eq!(by_project, projects);
}
