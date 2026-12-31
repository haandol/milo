//! Rules that no recorded call reaches. Each test starts from the records of a recorded call, changed as the rule's
//! situation needs.

use std::sync::{Arc, Mutex, PoisonError};

use async_trait::async_trait;
use base::Result;
use cstore::{Pull, PullMergeState, RemotePullState, WorkRequest};
use domain::{Code, RequestHeld, code_of};
use jsjson::{Object, Value, obj, parse};
use records::{Entry, required};
use replaytest::ports::{Answer, Bystander, Case, Question, World, without_provider_order};
use store::{Kind, atomic};

use crate::concurrency::first_publication;
use crate::support::{FIXTURE, Services};

/// A recorded call that read an unclear integration or CI repair commit back and recorded it, with the head the read
/// confirmed.
fn read_back_of_a_commit() -> (&'static Case, String) {
    let confirmed = |case: &'static Case| {
        let is_read_back = case.call == "settleCommit" && case.failure.is_none() && !case.result.is_null();
        let receipt = (is_read_back && !case.met_changes()).then(|| receipt(case, case.after))?;
        let head = parse(receipt.text("result")).ok()?.as_object()?.text("headSha");
        (receipt.text("state") == "confirmed" && !head.is_empty()).then_some((case, head))
    };
    FIXTURE.cases.iter().find_map(confirmed).expect("a recorded read-back of a commit")
}

/// The receipt the call is about, as the state holds it.
fn receipt(case: &Case, state: usize) -> Object {
    FIXTURE.records(state).object(Kind::Operations, &case.args.text("operationId"))
}

/// Changes the receipt the call is about into one the provider confirmed with `head`.
async fn confirm(world: &World, case: &Case, head: &str, change: impl Fn(&mut Object)) {
    let id = case.args.text("operationId");
    world
        .edit(|kind, record| {
            if kind == Kind::Operations && record.text("id") == id {
                record.set("state", "confirmed").set("result", obj! { "headSha" => head }.to_json());
                change(record);
            }
        })
        .await;
}

/// A confirmed commit whose head its pull request does not record yet, because the record was lost, is read back and
/// recorded as Milo's head, exactly as the read-back of an unclear one records it. The receipt keeps its result.
#[tokio::test]
async fn a_confirmed_commit_its_pull_request_lacks_is_recorded() {
    let (case, head) = read_back_of_a_commit();
    let Some(world) = World::start(&FIXTURE, case).await else { return };
    confirm(&world, case, &head, |_| {}).await;
    let before = world.records().await;

    let recorded = Services::of(&world, case).call(case).await.expect("the read-back");
    assert!(matches!(recorded, Answer::Record(Kind::Pulls, _)));
    let after = world.records().await;
    let wanted = FIXTURE.records(case.after).map(without_provider_order);
    let differences = after.clone().map(without_provider_order).differences(&wanted, &[Kind::Pulls]);
    assert_eq!(differences, Vec::<String>::new());
    assert_eq!(after.differences(&before, &[Kind::Operations]), Vec::<String>::new());
}

/// Reads the commit back over a provider that answers nothing: nothing may be asked or written, and no pull request is
/// answered.
async fn assert_left_alone(case: &Case, world: &World) {
    let before = world.records().await;
    let answered = Services::of(world, case).call(case).await.expect("an answer");
    assert!(matches!(answered, Answer::Value(Value::Null)));
    assert_eq!(world.recording.unexpected(), Vec::<String>::new());
    assert_eq!(world.records().await, before);
}

/// An administrator's settlement is a confirmed commit's outcome.
#[tokio::test]
async fn a_confirmed_commit_an_administrator_settled_is_not_read_back() {
    let (case, head) = read_back_of_a_commit();
    let case = &Case { source: Vec::new(), ..case.clone() };
    let Some(world) = World::start(&FIXTURE, case).await else { return };
    let settlement = obj! { "actorId" => "admin", "at" => 1, "reason" => "checked", "outcome" => "unidentified" };
    confirm(&world, case, &head, |receipt| {
        receipt.set("settlement", settlement.clone());
    })
    .await;
    assert_left_alone(case, &world).await;
}

#[tokio::test]
async fn a_confirmed_commit_its_pull_request_records_is_not_read_back() {
    let (case, head) = read_back_of_a_commit();
    let case = &Case { source: Vec::new(), ..case.clone() };
    let Some(world) = World::start(&FIXTURE, case).await else { return };
    confirm(&world, case, &head, |_| {}).await;
    let pull = receipt(case, case.before).text("targetId");
    world
        .edit(|kind, record| {
            if kind == Kind::Pulls && record.text("id") == pull {
                let mut heads = record.array("publishedHeads").unwrap_or_default().to_vec();
                heads.push(head.as_str().into());
                record.set("publishedHeads", heads);
            }
        })
        .await;
    assert_left_alone(case, &world).await;
}

/// The head the commit was written onto shows that it changed nothing.
#[tokio::test]
async fn a_confirmed_commit_onto_its_own_head_is_not_read_back() {
    let (case, head) = read_back_of_a_commit();
    let case = &Case { source: Vec::new(), ..case.clone() };
    let Some(world) = World::start(&FIXTURE, case).await else { return };
    confirm(&world, case, &head, |receipt| {
        let head = receipt.object("intent").map(|intent| intent.text("head")).expect("the commit's intent");
        receipt.set("result", obj! { "headSha" => head }.to_json());
    })
    .await;
    assert_left_alone(case, &world).await;
}

/// A provider that shows a pull request as the test sets it.
struct Shown(Mutex<Value>);

impl Shown {
    fn set(&self, remote: Object) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = remote.into();
    }
}

#[async_trait]
impl Bystander for Shown {
    async fn asked(&self, question: Question<'_>) -> Option<Result<Value>> {
        let shown = self.0.lock().unwrap_or_else(PoisonError::into_inner).clone();
        (question.operation == "pull").then_some(Ok(shown))
    }
}

/// Milo's closed pull request that a later one of the same logical change superseded keeps its closed record when a person
/// reopens it, so it never becomes the logical change's open pull request beside the later one. A merge of it is recorded
/// as any read records it, and followed up until its record says who merged it.
#[tokio::test]
async fn a_superseded_pull_request_stays_closed_until_it_is_merged() {
    let published = first_publication();
    let case = &Case { before: published.after, source: Vec::new(), ..published.clone() };
    let [earlier] = FIXTURE.records(case.before).objects(Kind::Pulls).try_into().expect("one pull request");
    let (id, remote) = (&earlier.text("id"), earlier.object("remote").expect("its remote").clone());
    let Some(world) = World::start(&FIXTURE, case).await else { return };
    world
        .edit(|kind, record| {
            if kind == Kind::Pulls {
                record.set("remote", remote.clone().with("state", "closed")).set("mergeState", "not_requested");
            }
        })
        .await;
    // The later pull request of the same logical change.
    let created_at = earlier.number("createdAt").expect("its creation");
    let later = &earlier
        .clone()
        .with("id", "later-pull")
        .with("revision", 0)
        .with("createdAt", created_at + 1.0)
        .with("remote", remote.clone().with("state", "open").with("remoteId", "later-remote"));
    let (ctx, store) = (&world.ctx, &*world.context.store);
    let written =
        atomic(store, ctx, |ctx| async move { records::put::<Pull>(&ctx, store, later.clone(), 0.0).await });
    written.await.expect("the later pull request");

    let services = Services::of(&world, case);
    let shown = Arc::new(Shown(Mutex::new(Value::Null)));
    world.recording.watch(shown.clone());
    let actor = &world.user(&case.args.text("actor")).await;
    let project = &case.args.text("projectId");
    let refresh = || services.delivery.refresh(ctx, actor, project, id);

    shown.set(remote.clone().with("state", "open"));
    let before = world.records().await;
    let reopened = refresh().await.expect("the pull request").value;
    assert_eq!(reopened.remote.state, RemotePullState::Closed);
    assert_eq!(world.records().await, before);

    shown.set(remote.clone().with("state", "merged"));
    let merged = refresh().await.expect("the pull request").value;
    assert_eq!((merged.remote.state, merged.merge_state), (RemotePullState::Merged, PullMergeState::Merged));
    assert_eq!(merged.merge_reasons, Vec::<String>::new());
    // What follows the merge failed before it recorded who merged: the next read follows it again, and later ones do not.
    refresh().await.expect("the pull request");
    world
        .edit(|kind, record| {
            if kind == Kind::Pulls && record.text("id") == *id {
                record.set(
                    "mergedBy",
                    obj! { "by" => "person", "required" => Value::Null, "approved" => Value::Null },
                );
            }
        })
        .await;
    refresh().await.expect("the pull request");
    let followed = world.hooks.all().into_iter().filter(|hook| hook.text("hook") == "onMerged");
    let followed: Vec<Object> = followed.collect();
    let follow =
        |is_first: bool| obj! { "hook" => "onMerged", "args" => obj! { "pull" => id, "first" => is_first } };
    assert_eq!(followed, [follow(true), follow(false)]);

    let later: Entry<Pull> = required(ctx, store, "later-pull").await.expect("the later pull request");
    assert_eq!(later.value.remote.state, RemotePullState::Open);
}

/// Holds the request for the reason, or releases it.
async fn hold(world: &World, request: &str, reason: Option<&str>) {
    let hold = || reason.map(|reason| obj! { "reason" => reason, "since" => 1 });
    world
        .edit(|kind, record| {
            if kind == Kind::Requests && record.text("id") == request {
                record.set("hold", Value::or_null(hold()));
            }
        })
        .await;
}

/// Publishes the run while nothing may be published for its request: nothing is asked or written, and the caller learns
/// that the hold is why.
async fn assert_held_back(case: &Case, world: &World) {
    let before = world.records().await;
    let refused = Services::of(world, case).call(case).await.map(drop).expect_err("a publication under a hold");
    assert_eq!((code_of(&refused), refused.has::<RequestHeld>()), (Code::Conflict, true));
    assert_eq!(world.recording.unexpected(), Vec::<String>::new());
    assert_eq!(world.records().await, before);
}

/// Whatever holds the request, its finished change waits, and is published as ever once the hold ended.
#[tokio::test]
async fn nothing_is_published_for_a_request_while_it_is_held() {
    let case = first_publication();
    let run = FIXTURE.records(case.before).object(Kind::Runs, &case.args.text("runId"));
    let request = &run.text("requestId");
    let Some(world) = World::start(&FIXTURE, case).await else { return };
    for reason in ["inactive", "unroutable", "missing", "review"] {
        hold(&world, request, Some(reason)).await;
        assert_held_back(case, &world).await;
    }
    hold(&world, request, None).await;
    let published = Services::of(&world, case).call(case).await.expect("the publication");
    assert!(matches!(published, Answer::Record(Kind::Pulls, _)));
    // The provider was asked what the recorded publication asked, and nothing before it.
    assert_eq!(world.recording.differences(), Vec::<String>::new());
}

/// The hold of a request is that of the subtasks split from it, until it is cancelled.
#[tokio::test]
async fn nothing_is_published_for_a_subtask_while_the_request_it_was_split_from_is_held() {
    let case = first_publication();
    let records = FIXTURE.records(case.before);
    let run = records.object(Kind::Runs, &case.args.text("runId"));
    let subtask = records.object(Kind::Requests, &run.text("requestId"));
    let Some(world) = World::start(&FIXTURE, case).await else { return };
    let parent = &subtask
        .clone()
        .with("id", "split-parent")
        .with("logicalKey", "split-parent")
        .with("revision", 0)
        .with("state", "split")
        .with("hold", obj! { "reason" => "inactive", "since" => 1 });
    let (ctx, store) = (&world.ctx, &*world.context.store);
    let written =
        atomic(
            store,
            ctx,
            |ctx| async move { records::put::<WorkRequest>(&ctx, store, parent.clone(), 0.0).await },
        );
    written.await.expect("the parent");
    world
        .edit(|kind, record| {
            if kind == Kind::Requests && record.text("id") == subtask.text("id") {
                record.set("origin", "subtask").set("parentId", "split-parent");
            }
        })
        .await;
    assert_held_back(case, &world).await;

    hold(&world, "split-parent", None).await;
    let published = Services::of(&world, case).call(case).await.expect("the publication");
    assert!(matches!(published, Answer::Record(Kind::Pulls, _)));
}

/// The newest input revision of the request was closed with its ticket, or its review found no change needed: the change made
/// for an earlier one is not published, whoever asks.
#[tokio::test]
async fn nothing_is_published_for_a_request_whose_newest_revision_wants_no_change() {
    let case = first_publication();
    let records = FIXTURE.records(case.before);
    let run = records.object(Kind::Runs, &case.args.text("runId"));
    let request = records.object(Kind::Requests, &run.text("requestId"));
    for state in ["no_change", "cancelled"] {
        let Some(world) = World::start(&FIXTURE, case).await else { return };
        let (ctx, store) = (&world.ctx, &*world.context.store);
        let newest = &request.clone().with("id", "newest").with("predecessorId", request.text("id"));
        let newest = &newest.clone().with("revision", 0).with("state", state);
        let written =
            atomic(
                store,
                ctx,
                |ctx| async move { records::put::<WorkRequest>(&ctx, store, newest.clone(), 0.0).await },
            );
        written.await.expect("the newest revision");
        let before = world.records().await;
        let refused = Services::of(&world, case).call(case).await.map(drop).expect_err("an unwanted publication");
        assert_eq!(code_of(&refused), Code::Cancelled, "{state}");
        assert_eq!(world.recording.unexpected(), Vec::<String>::new());
        assert_eq!(world.records().await, before);
    }
}
