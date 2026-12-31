//! Ending a request with everything that came from it.

use std::collections::BTreeMap;

use cstore::{Run, WorkRequest, WorkRequestState};
use records::required;
use requests::end_work;
use store::atomic;

use crate::support::{Harness, recorded_case};

#[tokio::test]
async fn ending_a_request_cancels_what_was_split_or_discovered_from_it() {
    let Some(harness) = Harness::before(recorded_case("settle: nothing ended")).await else { return };
    let states = async || -> BTreeMap<String, WorkRequestState> {
        let requests = harness.list::<WorkRequest>().await;
        requests.into_iter().map(|request| (request.value.id, request.value.state)).collect()
    };
    let before = states().await;
    let split = harness.list::<WorkRequest>().await;
    let parent =
        split.iter().find(|request| request.value.id != "parent-2" && request.value.title == "Order history");
    let parent = parent.expect("a split request").value.id.clone();
    let runs = harness.list::<Run>().await;

    let (context, parent_id) = (&*harness.context, parent.as_str());
    let ended = atomic(&*harness.store, &harness.ctx, |ctx| async move {
        let request = required::<WorkRequest>(&ctx, &*context.store, parent_id).await?;
        end_work(&ctx, context, &request.value).await
    });
    ended.await.expect("an ended request");

    let is_ending = |request: &WorkRequest| request.id == parent || request.parent_id.as_deref() == Some(&parent);
    let after = states().await;
    for request in &split {
        let id = &request.value.id;
        let expected = if is_ending(&request.value) { WorkRequestState::Cancelled } else { before[id] };
        assert_eq!(after[id], expected, "{} {id}", request.value.title);
    }
    for run in runs {
        let request = split.iter().find(|request| Some(&request.value.id) == run.value.request_id.as_ref());
        let is_stopped = request.is_some_and(|request| is_ending(&request.value))
            && run.value.status == cstore::RunStatus::Queued;
        let now = harness.record::<Run>(&run.value.id).await;
        assert_eq!(now.value.cancel_requested, run.value.cancel_requested || is_stopped, "{}", run.value.id);
        assert_eq!(now.value.revision > run.value.revision, is_stopped, "{}", run.value.id);
    }
}
