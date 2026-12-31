use std::sync::Mutex;

use async_trait::async_trait;
use base::{Result, err};
use cstore::{EChangeEncoding, Evolution, FileChange, Pull, Run, RunImprovement, RunKind, RunStatus};
use domain::Code;
use factory_loop_domain::*;
use jsjson::{Object, Value, obj};

use crate::support::*;

fn run() -> Run {
    Run::new(RunKind::Change, RunStatus::Queued)
}

fn committing(changes: Vec<FileChange>) -> Run {
    Run { improvement: Some(RunImprovement { commit: Some(changes), ..RunImprovement::default() }), ..run() }
}

/// The members a recorded run leaves out and its record always has.
fn unstated() -> Object {
    obj! { "kind" => "change", "status" => "queued" }
}

#[test]
fn a_batchs_definition_is_read_from_what_its_build_and_its_commit_wrote() {
    for case in cases(&FACTORY_LOOP, "definitions") {
        let encoding: EChangeEncoding = decode(case.member("encoding"));
        let content = Some(case.member("content")).filter(|content| !content.is_null()).map(text);
        let definition = FileChange { content, encoding, ..remove("MILO.md") };
        let run = Run {
            changes: vec![write("docs/a.md", "x"), definition.clone()],
            ..committing(vec![definition, write("MILO.md", "second")])
        };
        let built = Value::or_null(built_definition(&run));
        assert_eq!(built.to_json(), case.member("built").to_json(), "built from {}", case.to_json());
        let written = Value::from(written_definitions(&run));
        assert_eq!(written.to_json(), case.member("written").to_json(), "written by {}", case.to_json());
        assert!(changes_definition(&run));
    }
}

#[test]
fn a_batch_that_leaves_the_definition_alone_wrote_none() {
    let none = FACTORY_LOOP.member("noDefinition");
    let run = committing(vec![write("docs/a.md", "x")]);
    assert_eq!(built_definition(&run), None);
    assert_eq!(Value::from(written_definitions(&run)), *none.member("written"));
    assert_eq!(Value::from(changes_definition(&run)), *none.member("changes"));
}

#[test]
fn a_removal_of_the_definition_changes_it_without_writing_one() {
    let run = Run { changes: vec![remove("MILO.md")], ..committing(vec![remove("MILO.md")]) };
    assert_eq!(Value::from(changes_definition(&run)), *FACTORY_LOOP.member("changes"));
    assert_eq!(built_definition(&run), None);
    assert!(written_definitions(&run).is_empty());
}

#[test]
fn every_point_of_a_batch_may_be_left_out() {
    let leavable = FACTORY_LOOP.member("leavable");
    let batch: Run = completed(leavable.member("run"), unstated());
    assert_eq!(Value::from(leavable_out(&batch)), *leavable.member("out"));
    assert_eq!(Value::from(leavable_out(&run())), *leavable.member("none"));
}

#[test]
fn a_comparison_claims_its_batch_until_it_can_record_nothing_any_more() {
    for case in cases(&FACTORY_LOOP, "claims") {
        let improvement: Option<RunImprovement> = decode(case.member("improvement"));
        let now = case.member("now").as_number().expect("a time");
        let claimed = improvement.is_some_and(|improvement| comparison_claimed(&improvement, now));
        assert_eq!(Value::from(claimed), *case.member("claimed"), "{}", case.to_json());
    }
}

#[test]
fn a_batch_stands_where_its_run_bundle_and_pull_request_say() {
    let bundles: Vec<Evolution> = cases(&FACTORY_LOOP, "bundles").iter().map(decode).collect();
    for case in cases(&FACTORY_LOOP, "states") {
        let run: Run = completed(case.member("run"), unstated());
        let pulls = case.member("pulls").as_array().expect("the pull requests");
        let pulls: Vec<Pull> =
            pulls.iter().map(|pull| completed(pull, obj! { "mergeState" => "blocked" })).collect();
        let state = state_of_batch(&run, &pulls, &bundles);
        assert_eq!(state.as_str(), text(case.member("state")), "{}", case.to_json());
        let pull = Value::or_null(batch_pull(&run, &pulls).map(|pull| &pull.id));
        assert_eq!(pull, *case.member("pull"), "{}", case.to_json());
    }
}

#[test]
fn a_definition_held_by_its_batch_is_not_ready_with_the_reason_people_read() {
    let error = base::Error::from(BatchDefinitionHeld);
    assert_eq!(domain::safe(&error).code, Code::NotReady);
    assert_eq!(error.to_string(), BATCH_DEFINITION_HELD_REASON);
}

/// A provider that knows the commits `held`, `free` and nothing of any other.
#[derive(Default)]
struct Provider {
    asked: Mutex<Vec<String>>,
}

#[async_trait]
impl CommitAncestry for Provider {
    async fn contains(&self, version: &str, commit: &str) -> Result<Option<bool>> {
        self.asked.lock().unwrap().push(format!("{version}:{commit}"));
        match commit {
            "held" => Ok(Some(true)),
            "free" => Ok(Some(false)),
            "failing" => Err(err!("the provider failed")),
            _ => Ok(None),
        }
    }
}

#[tokio::test]
async fn merges_are_asked_about_until_one_is_held_or_unknown() {
    for case in cases(&FACTORY_LOOP, "merges") {
        let merges: Vec<Option<String>> = decode(case.member("merges"));
        let merges: Vec<Option<&str>> = merges.iter().map(Option::as_deref).collect();
        let provider = Provider::default();
        let lacks = lacks_merges("commit-1", &merges, &provider).await.unwrap();
        assert_eq!(Value::from(lacks), *case.member("lacks"), "{}", case.to_json());
        assert_eq!(Value::from(provider.asked.into_inner().unwrap()), *case.member("asked"), "{}", case.to_json());
    }
}

#[tokio::test]
async fn a_failed_question_about_a_merge_fails_the_answer() {
    let error = lacks_merges("commit-1", &[Some("free"), Some("failing")], &Provider::default()).await.unwrap_err();
    assert_eq!(error.to_string(), "the provider failed");
}
