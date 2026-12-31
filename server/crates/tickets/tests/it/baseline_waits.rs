//! When a baseline waits for an administrator to adopt it.

use cstore::{Baseline, BaselineStatus, Run, RunKind, RunStatus};
use tickets::baseline_awaits_adoption;

/// The baseline waits once it no longer holds and the preparation of the current version that started since then ended
/// without renewing it.
#[test]
fn a_baseline_awaits_its_adoption_after_its_preparation_ended() {
    let baseline = |status| Baseline { updated_at: 100.0, ..Baseline::new(status) };
    let (stale, adopted) = (baseline(BaselineStatus::Stale), baseline(BaselineStatus::Adopted));
    let refresh = |status, created_at| Run { created_at, ..Run::new(RunKind::Baseline, status) };
    let ended = refresh(RunStatus::Completed, 200.0);
    let of_a_request = Run { request_id: Some("r".to_owned()), ..ended.clone() };

    assert!(baseline_awaits_adoption(Some(&stale), &[&ended]), "a finished preparation");
    assert!(baseline_awaits_adoption(Some(&stale), &[&refresh(RunStatus::Failed, 200.0)]), "a failed preparation");

    assert!(!baseline_awaits_adoption(None, &[&ended]), "no baseline");
    assert!(!baseline_awaits_adoption(Some(&adopted), &[&ended]), "an adopted baseline");
    assert!(!baseline_awaits_adoption(Some(&stale), &[]), "no preparation yet");
    let under_way = refresh(RunStatus::Running, 300.0);
    assert!(!baseline_awaits_adoption(Some(&stale), &[&ended, &under_way]), "a preparation under way");
    let queued = refresh(RunStatus::Queued, 200.0);
    assert!(!baseline_awaits_adoption(Some(&stale), &[&queued]), "a queued preparation");
    let earlier = refresh(RunStatus::Completed, 50.0);
    assert!(!baseline_awaits_adoption(Some(&stale), &[&earlier]), "a preparation from before it stopped holding");
    assert!(!baseline_awaits_adoption(Some(&stale), &[&of_a_request]), "a request's own baseline run");
}
