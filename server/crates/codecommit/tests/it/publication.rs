use base64::Engine;
use base64::prelude::BASE64_STANDARD;
use connectors::source::{BranchPull, CommitLimitExceeded, Port, PublishInput};
use cstore::{EChangeEncoding, FileChange, RemotePull, RemotePullState};
use domain::Code;
use sha2::{Digest, Sha256};

use crate::aws::{ALICE, EXECUTABLE, NORMAL, Pull};
use crate::harness::{
    Counted, Harness, ORIGIN, TASK, change, credential, ctx, guide, is_task_pull, paths, refusal,
};

/// Where a person finds the first pull request.
const URL: &str = "https://ap-northeast-1.console.aws.amazon.com/codesuite/codecommit/repositories/orders/pull-requests/1/details?region=ap-northeast-1";

impl Harness {
    async fn found(&self) -> RemotePull {
        self.source.find_pull(&ctx(), self.target(), &credential(), TASK).await.unwrap().unwrap()
    }

    /// The update of a published head on the current base.
    fn update(&self, pull: &RemotePull, changes: Vec<FileChange>) -> PublishInput {
        let base_sha = self.aws().branches["main"].clone();
        PublishInput { base_sha, expected_head: Some(pull.head_sha.clone()), changes, ..self.input() }
    }

    /// Closes Milo's pull request and opens one of a person's from the same branch.
    fn replace_pull(&self) {
        let mut aws = self.aws();
        aws.pulls["1"].status = "CLOSED";
        let theirs = Pull { status: "OPEN", token: String::new(), author: ALICE.into(), ..aws.pulls["1"].clone() };
        aws.pulls.insert("2".into(), theirs);
    }

    /// Whether the refused publication left the repository as it was made.
    fn is_untouched(&self) -> bool {
        self.task_writes().is_empty() && self.aws().branches.len() == 1 && self.aws().pulls.is_empty()
    }
}

/// A file one byte larger than a commit takes.
fn large() -> FileChange {
    FileChange {
        path: "assets/large.bin".into(),
        content: Some(BASE64_STANDARD.encode(vec![0; 6 * 1024 * 1024 + 1])),
        ..FileChange::new(EChangeEncoding::Base64)
    }
}

/// 101 new files, one more than a commit takes.
fn many() -> Vec<FileChange> {
    let file = |n| change(&format!("src/generated-{n}.ts"), Some(&format!("export const value = {n}\n")));
    (0..101).map(file).collect()
}

#[track_caller]
fn assert_past_limits(answered: base::Result<RemotePull>) {
    let error = answered.unwrap_err();
    assert!(error.has::<CommitLimitExceeded>());
    assert_eq!(domain::code_of(&error), Code::InvalidInput);
}

#[tokio::test]
async fn a_candidate_is_one_conditional_commit_and_its_pull_request() {
    let harness = Harness::new();
    let authority = Counted::default();
    let first = harness.publish(&harness.input(), &authority).await.unwrap();
    assert_eq!(harness.task_writes(), ["CreateBranch", "CreateCommit", "CreatePullRequest"]);
    assert_eq!(authority.count(), 3);
    assert_eq!(
        (first.remote_id.as_str(), first.title.as_str(), first.url.as_str()),
        ("1", "Draft: Fix total", URL)
    );
    assert_eq!((first.branch.as_str(), first.base_branch.as_str(), first.draft), (TASK, "main", true));
    assert!(first.labels.is_empty() && first.checks.is_empty() && first.complete);
    let files: Vec<_> = first.files.iter().map(|file| (&*file.path, file.additions, file.deletions)).collect();
    assert_eq!(files, [("README.md", 0.0, 1.0), ("src/order.ts", 1.0, 1.0)]);

    let commit = harness.sent("CreateCommit").pop().unwrap();
    assert_eq!(commit.text("parentCommitId"), harness.base());
    assert_eq!(commit.text("commitMessage"), "Milo task task-1");
    // A second creation for the same head of the task is taken for this one.
    let creation = harness.sent("CreatePullRequest").into_iter().find(is_task_pull).unwrap();
    let token = Sha256::digest(format!("task-1:milo/task-1:{}", first.head_sha));
    assert_eq!(creation.text("clientRequestToken"), hex::encode(token));
    assert_eq!(harness.base(), harness.aws().branches["main"]);

    let commits = harness.aws().commits.len();
    let ready = PublishInput { expected_head: Some(first.head_sha.clone()), draft: false, ..harness.input() };
    let again = harness.published(&ready).await;
    assert_eq!((again.head_sha, again.draft, again.title.as_str()), (first.head_sha, false, "Fix total"));
    let aws = harness.aws();
    assert_eq!((aws.commits.len(), aws.pulls.len()), (commits, 1));
}

#[tokio::test]
async fn the_authority_is_asked_right_before_each_write() {
    let harness = Harness::new();
    // How many writes were sent each time the authority was asked.
    let sent = std::sync::Mutex::new(Vec::new());
    let authority = |_| {
        sent.lock().unwrap().push(harness.task_writes().len());
        std::future::ready(Ok(()))
    };
    harness.publish(&harness.input(), &authority).await.unwrap();
    assert_eq!(*sent.lock().unwrap(), [0, 1, 2]);
    let refused = Harness::new();
    let answered = refused.publish(&refused.input(), &Counted::refusing(Code::Forbidden)).await;
    assert_eq!(refusal(answered), Code::Forbidden);
    assert!(refused.is_untouched());
}

#[tokio::test]
async fn an_update_starts_from_the_tested_base_and_keeps_no_earlier_edit() {
    let harness = Harness::new();
    let first = harness.published(&harness.input()).await;
    let next = harness.published(&harness.update(&first, guide("Guide\n"))).await;
    assert_eq!(paths(&next), ["docs/guide.md"]);
    let aws = harness.aws();
    assert_eq!(aws.text(&next.head_sha, "README.md"), Some("# Orders\n"));
    assert_eq!(aws.text(&next.head_sha, "src/order.ts"), Some("export const total = 1\n"));
    assert_eq!(aws.text(&next.head_sha, "docs/guide.md"), Some("Guide\n"));
}

#[tokio::test]
async fn a_changed_file_keeps_the_mode_of_the_base_unless_the_change_states_one() {
    let harness = Harness::new();
    let stated = |path, executable| FileChange { executable: Some(executable), ..change(path, Some("echo\n")) };
    let changes = vec![
        change("scripts/run.sh", Some("echo\n")),
        stated("scripts/new.sh", true),
        FileChange { executable: Some(true), ..change("README.md", Some("# Orders\n")) },
    ];
    let first = harness.published(&PublishInput { changes, ..harness.input() }).await;
    let mode = |commit: &str, path: &str| harness.aws().commits[commit][path].mode;
    for path in ["scripts/run.sh", "scripts/new.sh", "README.md"] {
        assert_eq!(mode(&first.head_sha, path), EXECUTABLE, "{path}");
    }
    let commit = harness.sent("CreateCommit").pop().unwrap();
    let modes = commit.array("setFileModes").unwrap();
    assert_eq!((commit.array("putFiles").unwrap().len(), modes.len()), (2, 1));
    let next = harness.published(&harness.update(&first, vec![stated("scripts/run.sh", false)])).await;
    assert_eq!(mode(&next.head_sha, "scripts/run.sh"), NORMAL);
    assert_eq!(mode(&next.head_sha, "README.md"), NORMAL);
}

#[tokio::test]
async fn an_update_on_a_moved_base_first_merges_the_base_into_the_branch() {
    let harness = Harness::new();
    let first = harness.published(&harness.input()).await;
    let moved = harness.aws().land("other.txt", "merged elsewhere\n");
    harness.forget();
    let authority = Counted::default();
    let next = harness.publish(&harness.update(&first, guide("Guide\n")), &authority).await.unwrap();
    assert_eq!(
        harness.task_writes(),
        ["CreateUnreferencedMergeCommit", "MergeBranchesByFastForward", "CreateCommit"]
    );
    assert_eq!((authority.count(), &next.remote_id, &next.base_sha), (3, &first.remote_id, &moved));
    // The diff starts at the current base: the change merged elsewhere is not in it.
    assert_eq!(paths(&next), ["docs/guide.md"]);
    {
        let aws = harness.aws();
        let merge = &aws.parents[&next.head_sha][0];
        assert_eq!(aws.parents[merge], [first.head_sha.clone(), moved.clone()]);
        assert!(aws.is_ancestor(&first.head_sha, &next.head_sha));
        assert_eq!((aws.branch("main"), aws.pulls.len()), (Some(&*moved), 1));
        for (path, text) in [
            ("other.txt", "merged elsewhere\n"),
            ("README.md", "# Orders\n"),
            ("src/order.ts", "export const total = 1\n"),
            ("docs/guide.md", "Guide\n"),
        ] {
            assert_eq!(aws.text(&next.head_sha, path), Some(text));
        }
    }
    harness.forget();
    let third = harness.published(&harness.update(&next, guide("Guide 2\n"))).await;
    assert_eq!(harness.task_writes(), ["CreateCommit"]);
    assert_eq!(harness.aws().parents[&third.head_sha], [next.head_sha]);
}

#[tokio::test]
async fn a_merged_update_whose_commit_answer_was_lost_reads_back_whole() {
    let harness = Harness::new();
    let first = harness.published(&harness.input()).await;
    harness.aws().land("other.txt", "merged elsewhere\n");
    harness.forget();
    harness.aws().lost.insert("CreateCommit");
    let answered = harness.publish(&harness.update(&first, guide("Guide\n")), &Counted::default()).await;
    assert_eq!(refusal(answered), Code::OutcomeUnknown);
    assert_eq!(harness.task_writes().iter().filter(|name| *name == "CreateCommit").count(), 1);
    let found = harness.found().await;
    assert_eq!((&found.remote_id, &found.head_sha), (&first.remote_id, &harness.aws().branches[TASK].clone()));
    assert_eq!(paths(&found), ["docs/guide.md"]);
    let snapshot =
        harness.source.snapshot(&ctx(), &harness.connection, &credential(), &found.head_sha).await.unwrap();
    let file = snapshot.files.iter().find(|file| file.path == "docs/guide.md").unwrap();
    assert_eq!(file.content.as_deref(), Some("Guide\n"));
}

#[tokio::test]
async fn a_commit_a_person_makes_meanwhile_refuses_the_merge_of_the_base() {
    let harness = Harness::new();
    let first = harness.published(&harness.input()).await;
    harness.aws().land("other.txt", "merged elsewhere\n");
    harness.forget();
    let head = first.head_sha.clone();
    harness.aws().hook = Some(Box::new(move |aws, name, input| {
        if name == "MergeBranchesByFastForward" && aws.commits.contains_key(&input.text("sourceCommitSpecifier")) {
            let pushed = aws.commit_on(&head, "human.txt", "human\n");
            aws.branches[TASK] = pushed;
        }
        None
    }));
    let answered = harness.publish(&harness.update(&first, guide("Guide\n")), &Counted::default()).await;
    assert_eq!(refusal(answered), Code::Conflict);
    assert_eq!(harness.task_writes(), ["CreateUnreferencedMergeCommit", "MergeBranchesByFastForward"]);
    let aws = harness.aws();
    assert_eq!(aws.text(&aws.branches[TASK], "human.txt"), Some("human\n"));
}

#[tokio::test]
async fn an_update_on_a_moved_base_sends_nothing_when_merging_is_denied() {
    for denied in ["CreateUnreferencedMergeCommit", "MergeBranchesByFastForward"] {
        let harness = Harness::new();
        let first = harness.published(&harness.input()).await;
        harness.aws().land("other.txt", "merged elsewhere\n");
        harness.aws().denied.insert(denied);
        harness.forget();
        let authority = Counted::default();
        let answered = harness.publish(&harness.update(&first, guide("Guide\n")), &authority).await;
        assert_eq!(refusal(answered), Code::ProviderDenied);
        assert_eq!((authority.count(), harness.task_writes().len()), (0, 0));
        assert_eq!(harness.aws().branches[TASK], first.head_sha);
    }
}

#[tokio::test]
async fn a_first_publication_goes_on_from_a_branch_left_at_the_base() {
    let harness = Harness::new();
    let base = harness.base();
    harness.aws().branches.insert(TASK.into(), base.clone());
    let authority = Counted::default();
    let pull = harness.publish(&harness.input(), &authority).await.unwrap();
    assert_eq!(harness.task_writes(), ["CreateCommit", "CreatePullRequest"]);
    assert_eq!(harness.sent("CreateCommit").pop().unwrap().text("parentCommitId"), base);
    assert_eq!((authority.count(), pull.remote_id.as_str()), (2, "1"));
    assert_eq!(pull.head_sha, harness.aws().branches[TASK]);
}

#[tokio::test]
async fn a_first_publication_is_refused_while_the_branch_holds_another_commit() {
    let harness = Harness::new();
    let base = harness.base();
    let other = harness.aws().commit_on(&base, "human.txt", "human\n");
    harness.aws().branches.insert(TASK.into(), other.clone());
    let authority = Counted::default();
    assert_eq!(refusal(harness.publish(&harness.input(), &authority).await), Code::Conflict);
    assert_eq!((authority.count(), harness.task_writes().len()), (0, 0));
    let aws = harness.aws();
    assert_eq!((&aws.branches[TASK], aws.pulls.len()), (&other, 0));
}

#[tokio::test]
async fn a_candidate_that_changes_nothing_opens_no_branch() {
    let harness = Harness::new();
    let changes = vec![change("src/order.ts", Some("export const total = 1\n")), change("absent.txt", None)];
    let authority = Counted::default();
    let answered = harness.publish(&PublishInput { changes, ..harness.input() }, &authority).await;
    assert_eq!(refusal(answered), Code::NotReady);
    assert!(authority.count() == 0 && harness.is_untouched());
}

#[tokio::test]
async fn a_replaced_repository_and_a_role_that_may_not_publish_receive_nothing() {
    let mut harness = Harness::new();
    let authority = Counted::default();
    harness.aws().denied.insert("CreateCommit");
    assert_eq!(refusal(harness.publish(&harness.input(), &authority).await), Code::ProviderDenied);
    harness.aws().denied.clear();
    harness.connection.repository_id = format!("codecommit:{ORIGIN}:replaced-uuid");
    assert_eq!(refusal(harness.publish(&harness.input(), &authority).await), Code::ProviderDenied);
    assert!(authority.count() == 0 && harness.is_untouched());
}

#[tokio::test]
async fn a_moved_base_and_an_unexpected_head_receive_nothing() {
    let harness = Harness::new();
    let authority = Counted::default();
    let moved = PublishInput { base_sha: "a".repeat(40), ..harness.input() };
    let unexpected = PublishInput { expected_head: Some("b".repeat(40)), ..harness.input() };
    for input in [moved, unexpected] {
        assert_eq!(refusal(harness.publish(&input, &authority).await), Code::Conflict);
    }
    assert!(authority.count() == 0 && harness.is_untouched());
}

#[tokio::test]
async fn branches_commits_pull_requests_and_paths_that_are_none_receive_nothing() {
    let harness = Harness::new();
    let authority = Counted::default();
    let named = [
        PublishInput { branch: "main".into(), ..harness.input() },
        PublishInput { branch: "milo/a/b".into(), ..harness.input() },
        PublishInput { base_sha: "main".into(), ..harness.input() },
        PublishInput { expected_pull: Some("../1".into()), ..harness.input() },
    ];
    for input in named {
        assert_eq!(refusal(harness.publish(&input, &authority).await), Code::InvalidInput);
    }
    assert_eq!((harness.call_count(), harness.aws().assumed.len()), (0, 0));
    let git = PublishInput { changes: vec![change(".git/config", Some("x"))], ..harness.input() };
    assert_eq!(refusal(harness.publish(&git, &authority).await), Code::InvalidInput);
    for path in ["../outside", "/etc/passwd", "a//b", "a\\b", ""] {
        let input = PublishInput { changes: vec![change(path, Some("x"))], ..harness.input() };
        assert_eq!(refusal(harness.publish(&input, &authority).await), Code::InternalError, "{path}");
    }
    assert!(authority.count() == 0 && harness.is_untouched());
}

#[tokio::test]
async fn every_pull_request_of_a_branch_is_listed_with_whether_milo_opened_it() {
    let harness = Harness::new();
    harness.published(&harness.input()).await;
    harness.replace_pull();
    let list = async |branch| {
        harness.source.branch_pulls(&ctx(), &harness.connection, &credential(), branch).await.unwrap()
    };
    let theirs = BranchPull { remote_id: "2".into(), milo: false };
    let own = BranchPull { remote_id: "1".into(), milo: true };
    assert_eq!(list(TASK).await, [theirs, own]);
    assert!(list("milo/other").await.is_empty());
}

#[tokio::test]
async fn an_update_goes_to_the_recorded_pull_request_whatever_else_the_branch_shows() {
    for status in ["OPEN", "CLOSED"] {
        let harness = Harness::new();
        let first = harness.published(&harness.input()).await;
        let theirs = {
            let mut aws = harness.aws();
            let base = aws.base.clone();
            aws.branches.insert("release".into(), base);
            // CodeCommit lists open pull requests first and newer ones before older ones.
            let theirs = Pull {
                destination: "release".into(),
                title: "Their own".into(),
                description: "Theirs.".into(),
                status,
                token: String::new(),
                author: ALICE.into(),
                ..aws.pulls["1"].clone()
            };
            aws.pulls.insert("2".into(), theirs.clone());
            theirs
        };
        harness.forget();
        let input = PublishInput {
            expected_pull: Some(first.remote_id.clone()),
            title: "Fix again".into(),
            ..harness.update(&first, guide("Guide\n"))
        };
        let updated = harness.published(&input).await;
        assert_eq!((updated.remote_id.as_str(), updated.state), ("1", RemotePullState::Open), "{status}");
        assert_eq!(updated.title, "Draft: Fix again");
        assert_ne!(updated.head_sha, first.head_sha);
        assert_eq!(harness.task_writes(), ["CreateCommit", "UpdatePullRequestTitle"]);
        assert_eq!(harness.sent("UpdatePullRequestTitle")[0].text("pullRequestId"), "1");
        let aws = harness.aws();
        assert_eq!((&aws.branches[TASK], &aws.pulls["2"]), (&updated.head_sha, &theirs));
    }
}

#[tokio::test]
async fn an_update_is_refused_once_a_person_closed_the_pull_request_and_opened_their_own() {
    let harness = Harness::new();
    let first = harness.published(&harness.input()).await;
    harness.replace_pull();
    harness.forget();
    let authority = Counted::default();
    let own = PublishInput {
        expected_head: Some(first.head_sha.clone()),
        expected_pull: Some(first.remote_id.clone()),
        ..harness.input()
    };
    assert_eq!(refusal(harness.publish(&own, &authority).await), Code::Conflict);
    assert_eq!((authority.count(), harness.task_writes().len()), (0, 0));
    assert_eq!(harness.aws().branches[TASK], first.head_sha);
}

#[tokio::test]
async fn a_lost_answer_of_the_pull_request_is_unknown_and_one_pull_request_reads_back() {
    let harness = Harness::new();
    harness.aws().lost.insert("CreatePullRequest");
    let answered = harness.publish(&harness.input(), &Counted::default()).await;
    assert_eq!(refusal(answered), Code::OutcomeUnknown);
    assert_eq!(harness.sent("CreatePullRequest").iter().filter(|input| is_task_pull(input)).count(), 1);
    let found = harness.found().await;
    assert_eq!((found.remote_id.as_str(), found.draft), ("1", true));
    let aws = harness.aws();
    assert_eq!((&found.head_sha, aws.pulls.len()), (&aws.branches[TASK], 1));
}

#[tokio::test]
async fn a_publication_that_cannot_be_read_back_is_unknown_once_it_wrote_something() {
    // The first one writes everything, and the second one, of the same candidate, nothing.
    for (writes, expected) in [(true, Code::OutcomeUnknown), (false, Code::ProviderUnavailable)] {
        let harness = Harness::new();
        let mut input = harness.input();
        let mut reads_left = 0;
        if !writes {
            input.expected_head = Some(harness.published(&input).await.head_sha);
            harness.forget();
            harness.published(&input).await;
            // Only the last read of such a publication fails.
            reads_left = harness.sent("GetPullRequest").len() - 1;
        }
        harness.forget();
        let mut is_open = !writes;
        harness.aws().hook = Some(Box::new(move |_, name, input| {
            is_open |= name == "CreatePullRequest" && is_task_pull(input);
            if name != "GetPullRequest" || !is_open {
                return None;
            }
            if reads_left > 0 {
                reads_left -= 1;
                return None;
            }
            Some(Err("ServiceUnavailableException"))
        }));
        assert_eq!(refusal(harness.publish(&input, &Counted::default()).await), expected);
        assert_eq!(harness.task_writes().is_empty(), !writes);
        assert_eq!(harness.aws().pulls.len(), 1);
    }
}

#[tokio::test]
async fn a_lost_answer_of_the_commit_is_unknown_and_the_commit_is_sent_once() {
    let harness = Harness::new();
    harness.aws().lost.insert("CreateCommit");
    let answered = harness.publish(&harness.input(), &Counted::default()).await;
    assert_eq!(refusal(answered), Code::OutcomeUnknown);
    assert_eq!(harness.task_writes(), ["CreateBranch", "CreateCommit"]);
    assert_ne!(harness.base(), harness.aws().branches[TASK]);
    assert!(harness.aws().pulls.is_empty());
}

#[tokio::test]
async fn a_candidate_past_the_limits_of_a_commit_is_refused_before_anything_is_written() {
    let harness = Harness::new();
    let authority = Counted::default();
    for changes in [many(), vec![large()]] {
        assert_past_limits(harness.publish(&PublishInput { changes, ..harness.input() }, &authority).await);
    }
    assert!(authority.count() == 0 && harness.is_untouched());
}

#[tokio::test]
async fn an_update_past_the_limits_is_refused_before_the_base_is_merged_into_the_branch() {
    let harness = Harness::new();
    let first = harness.published(&harness.input()).await;
    harness.aws().land("other.txt", "merged elsewhere\n");
    harness.forget();
    let authority = Counted::default();
    assert_past_limits(harness.publish(&harness.update(&first, many()), &authority).await);
    // Alone the candidate would be within them, and with the paths the branch changed it is not.
    let mut most = many();
    most.truncate(99);
    assert_past_limits(harness.publish(&harness.update(&first, most), &authority).await);
    assert_past_limits(harness.publish(&harness.update(&first, vec![large()]), &authority).await);
    assert_eq!((authority.count(), harness.task_writes().len()), (0, 0));
    assert_eq!(harness.aws().branches[TASK], first.head_sha);
    let updated = harness.published(&harness.update(&first, harness.input().changes)).await;
    assert_ne!(updated.head_sha, first.head_sha);
}

#[tokio::test]
async fn a_commit_codecommit_refuses_for_its_limits_is_a_certain_refusal() {
    for code in [
        "MaximumFileEntriesExceededException",
        "FileContentSizeLimitExceededException",
        "MaximumFileContentToLoadExceededException",
    ] {
        let harness = Harness::new();
        harness.aws().hook = Some(Box::new(move |_, name, _| (name == "CreateCommit").then_some(Err(code))));
        assert_past_limits(harness.publish(&harness.input(), &Counted::default()).await);
        assert!(harness.aws().pulls.is_empty());
    }
}

#[tokio::test]
async fn a_text_that_is_cut_inside_a_character_is_not_written_again() {
    let harness = Harness::new();
    // The limits are 150 and 10240 UTF-16 units, and each of these characters takes two.
    let input = PublishInput {
        title: format!("a{}", "😀".repeat(80)),
        body: format!("b{}", "😀".repeat(6000)),
        draft: false,
        ..harness.input()
    };
    let first = harness.published(&input).await;
    assert_eq!(first.title, format!("a{}\u{fffd}", "😀".repeat(74)));
    assert_eq!(harness.aws().pulls["1"].description, format!("b{}\u{fffd}", "😀".repeat(5119)));
    harness.forget();
    harness.published(&PublishInput { expected_head: Some(first.head_sha), ..input }).await;
    assert!(harness.task_writes().is_empty());
}

#[tokio::test]
async fn an_answer_without_the_id_of_what_was_written_is_unknown() {
    let nothing = || jsjson::Object::new().into();
    for name in ["CreateCommit", "CreatePullRequest"] {
        let harness = Harness::new();
        harness.aws().hook = Some(Box::new(move |_, called, input| {
            let real = input.text("branchName") == TASK || is_task_pull(input);
            (called == name && real).then(|| Ok(nothing()))
        }));
        let answered = harness.publish(&harness.input(), &Counted::default()).await;
        assert_eq!(refusal(answered), Code::OutcomeUnknown, "{name}");
    }
}
