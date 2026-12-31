//! The requests that reviews of a pull request discover.

use cstore::{ReviewDefect, WorkRequest, WorkRequestOrigin, WorkRequestState};
use requests::{CanaryInput, discover_pre_existing};
use store::atomic;

use crate::support::{ACTOR, Harness};

/// A recorded state with one request, which is ready.
const READY: usize = 2;
const PARENT: &str = "58e52c64-3e19-43f3-b122-677767bbe5b9";

fn pre_existing(title: &str) -> ReviewDefect {
    ReviewDefect {
        summary: format!("summary of {title}"),
        title: Some(title.to_owned()),
        path: Some("app/orders.go".to_owned()),
        pre_existing: Some(true),
        ..ReviewDefect::default()
    }
}

async fn discover(harness: &Harness, request_id: &str, titles: &[&str]) {
    let defects = &titles.iter().map(|title| pre_existing(title)).collect::<Vec<_>>();
    let context = &harness.context;
    let discovered = atomic(&*harness.store, &harness.ctx, |ctx| async move {
        discover_pre_existing(&ctx, context, request_id, defects).await
    });
    discovered.await.expect("the discoveries");
}

async fn discovered(harness: &Harness) -> Vec<WorkRequest> {
    let requests = harness.list::<WorkRequest>().await.into_iter().map(|request| request.value);
    requests.filter(|request| request.origin.get() == Some(&WorkRequestOrigin::Discovery)).collect()
}

fn titles(requests: &[WorkRequest]) -> Vec<&str> {
    let mut titles: Vec<&str> = requests.iter().map(|request| request.title.as_str()).collect();
    titles.sort_unstable();
    titles
}

/// One request per title whatever its case and spacing, at most three over all reviews of the request, and none for
/// a discovered request.
#[tokio::test]
async fn confirmed_pre_existing_defects_become_discovered_requests() {
    let Some(harness) = Harness::of(READY, "").await else { return };
    discover(&harness, PARENT, &["Old bug", "  old   BUG "]).await;
    let found = discovered(&harness).await;
    let [child] = found.as_slice() else { panic!("{:?}", titles(&found)) };
    assert_eq!(child.parent_id.as_deref(), Some(PARENT));
    assert_eq!((child.title.as_str(), child.state), ("Old bug", WorkRequestState::Received));
    assert!(child.source.object_id.contains(":review-discovery:"), "{}", child.source.object_id);
    assert!(child.body.contains("summary of Old bug (app/orders.go)"), "{}", child.body);

    discover(&harness, PARENT, &["old bug"]).await;
    assert_eq!(discovered(&harness).await.len(), 1, "a review of a new head confirmed the same defect");

    discover(&harness, PARENT, &["Second", "Third", "Fourth"]).await;
    assert_eq!(titles(&discovered(&harness).await), ["Old bug", "Second", "Third"]);

    discover(&harness, &child.id, &["Found by the child"]).await;
    assert_eq!(discovered(&harness).await.len(), 3);
}

#[tokio::test]
async fn a_defect_without_a_title_or_of_a_canary_discovers_nothing() {
    let Some(harness) = Harness::of(READY, "").await else { return };
    discover(&harness, PARENT, &[" "]).await;
    let canary = CanaryInput {
        day: "2026-01-02".to_owned(),
        title: "Canary".to_owned(),
        body: "Change the canary file.".to_owned(),
        deadline: 5.0,
    };
    let project_id = harness.project_id().await;
    let created = harness.requests.create_canary(&harness.ctx, ACTOR, &project_id, &canary).await;
    let (canary, _) = created.expect("a canary request");
    discover(&harness, &canary.value.id, &["Old bug"]).await;
    assert_eq!(titles(&discovered(&harness).await), [""; 0]);
}
