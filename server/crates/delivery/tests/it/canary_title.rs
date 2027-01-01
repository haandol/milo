use cstore::{Project, Run};
use jsjson::{Value, obj, parse};
use records::required;
use replaytest::ports::{Answer, World};
use store::Kind;

use crate::concurrency::first_publication;
use crate::support::{FIXTURE, Services};

const TITLE: &str = "팩토리 카나리 · 2026-12-08";

/// Gives the world's request the title and the mark of a canary, and its run the basis of work on that request.
async fn mark_canary(world: &World, run: &str) {
    let canary = obj! {
        "day" => "2026-12-08",
        "deadline" => 1,
        "outcome" => "running",
        "judgedAt" => Value::Null,
        "cleanedAt" => Value::Null,
    };
    let of_kind = |wanted: Kind, name: &'static str, value: Value| {
        world.edit(move |kind, record| {
            if kind == wanted {
                record.set(name, value.clone());
            }
        })
    };
    of_kind(Kind::Requests, "title", TITLE.into()).await;
    of_kind(Kind::Requests, "canary", canary.into()).await;
    let (ctx, store) = (&world.ctx, &*world.context.store);
    let run: Run = required(ctx, store, run).await.expect("the run").value;
    let project: Project = required(ctx, store, &run.project_id).await.expect("the project").value;
    let basis = world.context.run_basis(ctx, &project, &run).await.expect("the basis");
    of_kind(Kind::Runs, "basis", basis.into()).await;
}

#[tokio::test]
async fn the_pull_request_of_a_canary_has_the_title_of_its_request() {
    let mut case = first_publication().clone();
    let [request] = FIXTURE.records(case.before).objects(Kind::Requests).try_into().expect("one request");
    let titled = |value: &Value| parse(value.to_json().replace(&request.text("title"), TITLE)).expect("JSON");
    for call in &mut case.source {
        (call.input, call.answer) = (titled(&call.input), titled(&call.answer));
    }
    let Some(world) = World::start(&FIXTURE, &case).await else { return };
    mark_canary(&world, &case.args.text("runId")).await;

    let published = Services::of(&world, &case).call(&case).await.expect("the publication");
    let Answer::Record(Kind::Pulls, pull) = published else { panic!("no pull request") };
    assert_eq!(pull.object("remote").expect("its remote").text("title"), TITLE);
    assert_eq!(world.recording.differences(), Vec::<String>::new());
}
