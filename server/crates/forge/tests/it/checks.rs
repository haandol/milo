use base::err;
use connectors::source::{Authority, CiFailure, Port};
use cstore::Provider;
use ctx::Ctx;
use domain::{Code, Failure};
use http::Method;
use jsjson::{Object, Value, arr, obj};

use crate::fake::{Counted, Fake, credential, ctx, pull_at, refusal, sha};
use crate::wire::Wire;

/// A GitHub with these check runs at the head `sha("head")`, and annotations of check run 7.
fn github(check_runs: Value) -> Fake {
    Fake::github(move |sent| {
        if sent.method == Method::POST {
            return Some(Object::new().into());
        }
        let runs = format!("/repos/team/repository/commits/{}/check-runs", sha("head"));
        if sent.path == runs {
            return Some(obj! { "check_runs" => &check_runs }.into());
        }
        (sent.path == "/repos/team/repository/check-runs/7/annotations").then(annotations)
    })
}

fn annotations() -> Value {
    let annotation = |line: i64, level: &str, message: &str| {
        obj! { "path" => "src/order.ts", "start_line" => line, "annotation_level" => level, "message" => message }
    };
    arr![annotation(3, "failure", "expected 2, got 1"), annotation(9, "warning", "unused value")]
}

/// A check run of GitHub Actions, of the workflow run `run`.
fn action(id: i64, name: &str, conclusion: impl Into<Value>, run: i64) -> Object {
    obj! {
        "id" => id,
        "name" => name,
        "conclusion" => conclusion,
        "app" => obj! { "id" => 15368, "slug" => "github-actions" },
        "details_url" => format!("https://github.com/team/repository/actions/runs/{run}/job/{id}"),
        "output" => obj! { "title" => format!("{name} ended"), "annotations_count" => 0 },
    }
}

impl Fake {
    async fn rerun(&self, names: &[&str], authority: &dyn Authority) -> base::Result<Vec<String>> {
        let names: Vec<String> = names.iter().map(|name| (*name).into()).collect();
        let pull = pull_at(&sha("head"));
        self.connector.rerun_checks(&ctx(), &self.connection, &credential(), &pull, &names, authority).await
    }

    async fn failures(&self, names: &[&str]) -> Vec<CiFailure> {
        let names: Vec<String> = names.iter().map(|name| (*name).into()).collect();
        let pull = pull_at(&sha("head"));
        self.connector.ci_failures(&ctx(), &self.connection, &credential(), &pull, &names).await.unwrap()
    }
}

fn reruns(runs: &[i64]) -> Vec<String> {
    let path = |run| format!("POST /repos/team/repository/actions/runs/{run}/rerun-failed-jobs");
    runs.iter().map(path).collect()
}

#[tokio::test]
async fn the_failure_text_is_that_of_the_named_failed_check_runs() {
    let fake = github(arr![
        obj! {
            "id" => 7, "name" => "test", "conclusion" => "failure",
            "output" => obj! {
                "title" => "Tests failed", "summary" => "1 failing", "text" => Value::Null, "annotations_count" => 2,
            },
        },
        action(8, "lint", "failure", 1),
        action(9, "build", "success", 1),
    ]);
    // A warning is no failure text.
    let text = "Tests failed\n1 failing\nsrc/order.ts:3 expected 2, got 1";
    assert_eq!(fake.failures(&["test", "build"]).await, [CiFailure { name: "test".into(), text: text.into() }]);
    let sent: Vec<_> = fake.sent().iter().map(|sent| format!("{}?{}", sent.path, sent.query)).collect();
    assert_eq!(
        sent,
        [
            format!("/repos/team/repository/commits/{}/check-runs?per_page=100", sha("head")),
            "/repos/team/repository/check-runs/7/annotations?per_page=20".into(),
        ]
    );
}

#[tokio::test]
async fn the_failed_jobs_behind_the_named_checks_run_again() {
    let external = obj! {
        "id" => 13, "name" => "external", "conclusion" => "failure", "app" => obj! { "id" => 9, "slug" => "other-ci" },
        "details_url" => "https://ci.example.test/actions/runs/13",
    };
    let fake = github(arr![
        action(11, "test", "failure", 500),
        action(12, "lint", "failure", 600),
        external,
        action(14, "build", "success", 700),
        action(15, "unnamed", "failure", 800),
        // Of the same workflow run as `test`, which runs again once.
        action(16, "types", "failure", 500),
    ]);
    let authority = Counted::default();
    let names = ["test", "lint", "external", "build", "types"];
    assert_eq!(fake.rerun(&names, &authority).await.unwrap(), ["types", "lint"]);
    assert_eq!(fake.written_lines(), reruns(&[500, 600]));
    assert_eq!(fake.writes()[0].body, Object::new().into());
    assert_eq!(authority.count(), 2);
}

#[tokio::test]
async fn nothing_runs_again_without_authority() {
    let fake = github(arr![action(11, "test", "failure", 500)]);
    let refused = |_: Ctx| async { domain::fail(Code::Forbidden) };
    assert_eq!(refusal(fake.rerun(&["test"], &refused).await), Code::Forbidden);
    // An authority that could not be checked is told as it is: nothing was sent, so no outcome is unknown.
    let broken = |_: Ctx| async { Err(err!("the store is away")) };
    assert!(!fake.rerun(&["test"], &broken).await.unwrap_err().has::<Failure>());
    assert!(fake.writes().is_empty());
}

#[tokio::test]
async fn a_skipped_or_neutral_check_neither_runs_again_nor_has_failure_text() {
    let fake = github(arr![
        action(21, "docs", "skipped", 800),
        action(22, "lint", "neutral", 900),
        action(23, "test", "failure", 950),
    ]);
    let names = ["docs", "lint", "test"];
    assert_eq!(fake.rerun(&names, &Counted::default()).await.unwrap(), ["test"]);
    assert_eq!(fake.written_lines(), reruns(&[950]));
    assert_eq!(fake.failures(&names).await, [CiFailure { name: "test".into(), text: "test ended".into() }]);
}

#[tokio::test]
async fn a_cancelled_or_timed_out_check_runs_again_and_one_still_running_does_not() {
    let fake = github(arr![
        action(31, "test", "cancelled", 1100),
        action(32, "lint", "timed_out", 1200),
        action(33, "build", Value::Null, 1300),
    ]);
    let again = fake.rerun(&["test", "lint", "build"], &Counted::default()).await.unwrap();
    assert_eq!(again, ["test", "lint"]);
    assert_eq!(fake.written_lines(), reruns(&[1100, 1200]));
}

#[tokio::test]
async fn checks_are_read_only_from_github_and_a_full_commit_id() {
    let gitlab = Wire::new(Provider::Gitlab);
    assert_eq!(refusal(gitlab.rerun(&["test"], &Counted::default()).await), Code::NotReady);
    assert_eq!(gitlab.failures(&["test"]).await, []);
    let fake = github(arr![]);
    let pull = pull_at("main");
    let (connector, connection) = (&fake.connector, &fake.connection);
    let rerun = connector.rerun_checks(&ctx(), connection, &credential(), &pull, &[], &Counted::default()).await;
    assert_eq!(refusal(rerun), Code::NotReady);
    assert_eq!(connector.ci_failures(&ctx(), connection, &credential(), &pull, &[]).await.unwrap(), []);
    assert!(gitlab.sent().is_empty() && fake.sent().is_empty());
}
