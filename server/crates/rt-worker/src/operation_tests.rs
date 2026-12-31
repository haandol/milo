use std::fmt::Debug;
use std::path::Path;

use cruntime::{
    CODEX_VERSION, CandidateAnalysisImportance, Kind, PullReview, RuntimeCheckResult, RuntimeError, RuntimeInput,
    RuntimeNStatus, RuntimeReviewEvidenceSessionProfileStage, RuntimeReviewResult, RuntimeWorkInput,
    RuntimeWorkInputProject, RuntimeWorkInputProjectStatus, RuntimeWorkInputRun, RuntimeWorkResult,
};
use rt_process::RuntimeFailure;
use rt_runner::{IMAGE_ONTOLOGY_VALIDATOR, RoundResult};
use serde::de::DeserializeOwned;

use crate::operation::{leave, round_error, runtime_result};

fn work_result() -> RuntimeWorkResult {
    let result = format!(
        r#"{{"candidate":{{"kind":"change","changes":[],"checks":[],"summary":"Done.","scopeChanged":false}},"model":"fixture-model","toolVersion":"{CODEX_VERSION}","usage":null}}"#
    );
    jsjson::decode(result.as_bytes()).unwrap()
}

/// An input of a change run that may work for this long.
fn perform(remaining_ms: f64) -> RuntimeInput {
    let project = RuntimeWorkInputProject::new(RuntimeWorkInputProjectStatus::Active);
    let run = RuntimeWorkInputRun::new(RuntimeReviewEvidenceSessionProfileStage::Change, RuntimeNStatus::Running);
    let work = RuntimeWorkInput { remaining_ms, ..RuntimeWorkInput::new(project, run) };
    RuntimeInput { work: Some(work), ..RuntimeInput::new(Kind::Perform) }
}

#[test]
fn a_rounds_error_tells_its_cancellation_its_spent_allowance_or_its_interruption() {
    let check = |remaining_ms| RuntimeInput { remaining_ms, ..RuntimeInput::new(Kind::Check) };
    let work = |interrupted| RoundResult::Work(RuntimeWorkResult { interrupted, ..work_result() });
    let interrupted = work(Some(true));
    let checked = RoundResult::Check(RuntimeCheckResult::default());
    for (case, stopped, active_ms, input, result, error) in [
        ("cancelled first", true, 500, perform(50.0), &interrupted, Some(RuntimeError::Cancelled)),
        ("a change's allowance", false, 50, perform(50.0), &interrupted, Some(RuntimeError::BudgetExhausted)),
        ("a check's allowance", false, 100, check(Some(100.0)), &checked, Some(RuntimeError::BudgetExhausted)),
        ("interrupted work", false, 49, perform(50.0), &interrupted, Some(RuntimeError::InvalidInput)),
        ("completed work", false, 49, perform(50.0), &work(None), None),
        ("a check within its allowance", false, 99, check(Some(100.0)), &checked, None),
        ("a check without an allowance", false, 1 << 40, check(None), &checked, None),
    ] {
        assert_eq!(round_error(stopped, active_ms, &input, result), error, "{case}");
    }
}

/// Reads what the channel carries for a round's result as that result again.
fn carried<T: Clone + PartialEq + Debug + DeserializeOwned>(result: T, round: fn(T) -> RoundResult) {
    let carried = runtime_result(&round(result.clone())).unwrap();
    assert_eq!(jsjson::from_value::<T>(jsjson::to_value(&carried).unwrap()).unwrap(), result);
}

#[test]
fn the_channel_carries_a_result_as_the_round_answered_it() {
    carried(work_result(), RoundResult::Work);
    let result = RuntimeWorkResult { interrupted: Some(true), usage: Some(Default::default()), ..work_result() };
    carried(result, RoundResult::Work);
    carried(RuntimeReviewResult::new(PullReview::new(CandidateAnalysisImportance::Low)), RoundResult::Review);
    carried(RuntimeCheckResult { hooks: Some(Vec::new()), ..RuntimeCheckResult::default() }, RoundResult::Check);
}

/// The image has the repository's files of the runtime below /opt/milo.
#[test]
fn the_ontology_validator_is_a_file_of_the_repository_at_its_path_in_the_image() {
    let path = IMAGE_ONTOLOGY_VALIDATOR.strip_prefix("/opt/milo/").unwrap();
    let repository = Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().nth(3).unwrap();
    assert!(repository.join(path).is_file(), "{path}");
}

#[test]
fn a_task_directory_stays_only_when_something_may_still_run_in_it() {
    for (case, ended, stays) in [
        ("a proven end", Ok(()), false),
        ("a failure", Err(RuntimeFailure(RuntimeError::ToolUnavailable).into()), false),
        ("an unknown end", Err(RuntimeFailure(RuntimeError::OutcomeUnknown).into()), true),
    ] {
        let parent = tempfile::tempdir().unwrap();
        let root = tempfile::tempdir_in(&parent).unwrap();
        let path = root.path().to_owned();
        leave(root, &ended);
        assert_eq!(path.exists(), stays, "{case}");
    }
}
