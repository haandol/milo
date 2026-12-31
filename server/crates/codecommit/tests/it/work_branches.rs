//! The adapter under a role that may write only Milo's work branches, as the installation's role does.

use std::sync::{Arc, Mutex};

use connectors::source::{Port, PublishInput};

use crate::harness::{Counted, Harness, TASK, credential, ctx, guide};

/// The setting that names the branch a call writes; None for a call that writes none.
fn written_branch(name: &str) -> Option<&'static str> {
    match name {
        "CreateBranch" | "CreateCommit" | "DeleteBranch" | "PutFile" | "DeleteFile" => Some("branchName"),
        "MergeBranchesByFastForward" | "MergeBranchesBySquash" | "MergeBranchesByThreeWay" => Some("targetBranch"),
        _ => None,
    }
}

impl Harness {
    /// Denies every write of a branch that is no work branch or is not named, as IAM judges `codecommit:References`, and
    /// answers what was denied.
    fn refuse_other_branches(&self) -> Arc<Mutex<Vec<String>>> {
        let refused = Arc::new(Mutex::new(Vec::new()));
        let seen = refused.clone();
        self.aws().hook = Some(Box::new(move |_, name, input| {
            let branch = input.text(written_branch(name)?);
            if branch.starts_with("milo/") {
                return None;
            }
            seen.lock().unwrap().push(format!("{name} {branch}"));
            Some(Err("AccessDeniedException"))
        }));
        refused
    }
}

#[tokio::test]
async fn probes_and_publications_write_work_branches_alone() {
    let harness = Harness::new();
    let refused = harness.refuse_other_branches();
    let capabilities = harness.probe().await.capabilities;
    assert_eq!([capabilities.publish, capabilities.merge], [Some(true); 2]);

    let first = harness.published(&harness.input()).await;
    let moved = harness.aws().land("other.txt", "merged elsewhere\n");
    let update = PublishInput {
        base_sha: moved.clone(),
        expected_head: Some(first.head_sha.clone()),
        changes: guide("Guide\n"),
        ..harness.input()
    };
    let next = harness.published(&update).await;
    assert_eq!(next.remote_id, first.remote_id);
    assert!(harness.aws().is_ancestor(&first.head_sha, &next.head_sha));
    assert_eq!(harness.aws().branch("main"), Some(&*moved));
    assert!(refused.lock().unwrap().is_empty());
    let aws = harness.aws();
    let written = aws.calls.iter().filter_map(|call| Some(call.input.text(written_branch(&call.name)?)));
    assert!(written.into_iter().all(|branch| branch.starts_with("milo/")));
}

#[tokio::test]
async fn the_base_branch_moves_only_by_the_merge_of_a_pull_request() {
    let harness = Harness::new();
    let ready = harness.ready().await;
    let refused = harness.refuse_other_branches();
    harness.aws().build("orders-ci", &ready.head_sha, "SUCCEEDED");
    harness.merge(&harness.pull(&ready.remote_id).await, &Counted::default()).await.unwrap();
    assert_eq!(harness.aws().branch("main"), Some(&*ready.head_sha));
    assert!(refused.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_pull_request_is_closed_and_its_work_branch_deleted() {
    let harness = Harness::new();
    let ready = harness.ready().await;
    let refused = harness.refuse_other_branches();
    let (connection, authority) = (&harness.connection, Counted::default());
    let gone = harness.source.close_pull(&ctx(), connection, &credential(), &ready, &authority).await;
    assert!(gone.unwrap());
    assert!(refused.lock().unwrap().is_empty());
    let aws = harness.aws();
    assert_eq!((aws.branch(TASK), aws.branch("main")), (None, Some(&*aws.base)));
}
