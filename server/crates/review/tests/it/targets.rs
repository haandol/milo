//! The reviews that follow finished work.

use cstore::{Review, ReviewStatus};
use ctx::Ctx;
use domain::Code;
use platform::{Context, Dependencies};
use records::{Entry, listed};
use replaytest::failure;
use review::sync_review_targets;
use store::{Kind, guard};
use storetest::Table;

use crate::recording::{RECORDING, Sync};
use crate::world::{KINDS, World, replayed};

/// The sessions and processing iterations that ended become reviews with frozen inputs, code, checks and signals.
/// Feedback, comments on pull requests and ended pull requests are attached as observations, a queued review whose run
/// ended is incomplete, only a receipt's revision moving keeps a completed review, and an adopted evolution records what
/// a later change under it showed.
#[tokio::test(flavor = "multi_thread")]
async fn a_scan_writes_the_recorded_reviews_and_a_second_one_nothing() {
    let differences = replayed(&RECORDING.syncs, scan_twice).await;
    assert!(differences.is_empty(), "{}", differences.join("\n"));
}

async fn scan_twice(table: &Table, sync: &Sync) -> Vec<String> {
    assert!(sync.stable, "{}: the recorded second scan wrote", sync.name);
    let world = World::before(table, &sync.before).await;
    let project_id = sync.project_id.as_deref();
    sync_review_targets(&world.ctx, &world.context, project_id).await.expect("a scan");
    let after = world.records().await;
    let mut differences = after.differences(&RECORDING.after(sync), &KINDS);
    sync_review_targets(&world.ctx, &world.context, project_id).await.expect("a second scan");
    differences.extend(world.records().await.differences(&after, &KINDS));
    differences.into_iter().map(|difference| format!("{}: {difference}", sync.name)).collect()
}

/// So a scan never holds a write transaction without need.
#[tokio::test]
async fn a_scan_with_nothing_to_change_writes_nothing() {
    let Some(table) = Table::create().await else { return };
    let world = World::before(&table, &RECORDING.sync("unchanged").before).await;
    let before = table.everything().await;
    sync_review_targets(&world.ctx, &world.context, None).await.expect("a scan");
    assert_eq!(table.everything().await, before);
}

#[tokio::test]
async fn a_scan_without_control_is_refused() {
    let Some(table) = Table::create().await else { return };
    let dependencies = Dependencies {
        control_guard: Some(guard(|_| async { Err(Code::NotReady.error()) })),
        ..Dependencies::new(apitest::store(&table))
    };
    let context = Context::new(dependencies).expect("a context");
    let refused = sync_review_targets(&Ctx::background(), &context, None).await.expect_err("a refusal");
    assert_eq!(failure(&refused), Code::NotReady.to_string());
}

/// The same scan then gives the review its new evidence, so the end of the queued one is seen in the review's history.
#[tokio::test]
async fn a_queued_review_whose_run_ended_is_incomplete_with_the_run_s_reason() {
    let Some(table) = Table::create().await else { return };
    let reasons = [
        ("queued review whose run failed", "The review tool failed."),
        ("queued review whose run ended without a reason", "리뷰 도구 또는 근거를 확인해야 합니다."),
    ];
    for (name, reason) in reasons {
        let world = World::before(&table, &RECORDING.sync(name).before).await;
        let reviews = listed::<Review>(&world.ctx, &*world.store, None).await.expect("the reviews");
        let is_queued = |review: &&Entry<Review>| review.value.status == ReviewStatus::Queued;
        let queued = &reviews.iter().find(is_queued).expect("a queued review").value;
        sync_review_targets(&world.ctx, &world.context, None).await.expect("a scan");

        let after = queued.revision as i64;
        let next = world.store.revisions(&world.ctx, Kind::Reviews, &queued.id, &queued.project_id, after, 1).await;
        let next = next.expect("the review's history").pop().expect("the next revision");
        let next = Entry::<Review>::read(next).expect("a review").value;
        assert_eq!((next.status, next.reason.as_deref()), (ReviewStatus::Incomplete, Some(reason)), "{name}");
        assert_eq!(next.run_id, queued.run_id, "{name}");
    }
}
