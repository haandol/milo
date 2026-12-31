use connectors::source::{BranchPull, Port};
use cstore::Provider;
use domain::Code;
use http::Method;
use jsjson::{arr, obj};

use crate::fake::{Fake, credential, ctx, refusal, sha};
use crate::wire::{KINDS, Wire, base};

#[tokio::test]
async fn a_branch_reads_as_its_commit_and_a_missing_one_as_none() {
    for provider in KINDS {
        let wire = Wire::new(provider);
        let read = async |branch: &str| {
            wire.connector.read_branch(&ctx(), &wire.connection, &credential(), branch).await.unwrap()
        };
        assert_eq!(read("main").await, Some(base()));
        let path = if provider == Provider::Github {
            wire.state().branch_deleted = true;
            assert_eq!(read("milo/gone").await, None);
            "/repos/team/repository/branches/main"
        } else {
            "/api/v4/projects/team%2Frepository/repository/branches/main"
        };
        assert_eq!(wire.sent()[0].path, path);
        assert!(wire.writes().is_empty());
    }
}

#[tokio::test]
async fn a_branch_without_a_commit_id_is_no_answer() {
    let fake = Fake::github(|_| Some(obj! { "commit" => obj! { "sha" => "main" } }.into()));
    let read = fake.connector.read_branch(&ctx(), &fake.connection, &credential(), "main").await;
    assert_eq!(refusal(read), Code::ProviderUnavailable);
}

#[tokio::test]
async fn history_is_answered_from_githubs_comparisons() {
    let wire = Wire::new(Provider::Github);
    let landed = sha("landed");
    let (later, earlier, other, unknown) = (sha("later"), sha("earlier"), sha("other"), sha("unknown"));
    wire.state().comparisons = [
        (format!("{landed}...{later}"), "ahead"),
        (format!("{landed}...{earlier}"), "behind"),
        (format!("{landed}...{other}"), "diverged"),
        (format!("{landed}...{}", base()), "identical"),
    ]
    .into();
    let contains = async |version: &str, commit: &str| {
        wire.connector.contains_commit(&ctx(), &wire.connection, &credential(), version, commit).await
    };
    assert_eq!(contains(&later, &landed).await.unwrap(), Some(true));
    assert_eq!(contains(&earlier, &landed).await.unwrap(), Some(false));
    assert_eq!(contains(&other, &landed).await.unwrap(), Some(false));
    assert_eq!(contains(&base(), &landed).await.unwrap(), Some(true));
    assert_eq!(contains(&later, &unknown).await.unwrap(), None);
    // A commit is in its own history without a question.
    assert_eq!(contains(&landed, &landed).await.unwrap(), Some(true));
    let compared =
        [(&landed, &later), (&landed, &earlier), (&landed, &other), (&landed, &base()), (&unknown, &later)]
            .map(|(commit, version)| format!("GET /repos/team/repository/compare/{commit}...{version}"));
    assert_eq!(wire.lines(), compared);
    assert_eq!(refusal(contains("main", &landed).await), Code::InvalidInput);

    let gitlab = Wire::new(Provider::Gitlab);
    let answered =
        gitlab.connector.contains_commit(&ctx(), &gitlab.connection, &credential(), &later, &landed).await;
    assert_eq!(answered.unwrap(), None);
    assert!(gitlab.sent().is_empty());
}

#[tokio::test]
async fn gitlab_lists_every_merge_request_of_a_branch_and_which_are_milos() {
    let wire = Wire::new(Provider::Gitlab);
    let pulls = async |branch: &str| {
        wire.connector.branch_pulls(&ctx(), &wire.connection, &credential(), branch).await.unwrap()
    };
    let listed = [("2", false), ("1", true)].map(|(id, milo)| BranchPull { remote_id: id.into(), milo });
    assert_eq!(pulls("milo/test").await, listed);
    assert_eq!(pulls("milo/other").await, []);
}

#[tokio::test]
async fn a_pull_request_listed_from_another_branch_is_not_the_branchs() {
    let fake = Fake::github(|sent| {
        assert_eq!(sent.method, Method::GET);
        Some(match &*sent.path {
            "/user" => obj! { "id" => 7 }.into(),
            _ => arr![obj! { "number" => 1, "head" => obj! { "ref" => "other" }, "user" => obj! { "id" => 7 } }],
        })
    });
    let found = fake.connector.find_pull(&ctx(), fake.target(), &credential(), "milo/task").await;
    assert_eq!(found.unwrap(), None);
    let pulls = fake.connector.branch_pulls(&ctx(), &fake.connection, &credential(), "milo/task").await;
    assert_eq!(pulls.unwrap(), []);
    assert_eq!(fake.sent()[0].parameter("head"), "team:milo/task");
    assert_eq!(fake.sent()[0].parameter("state"), "all");
}
