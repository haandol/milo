use std::time::Duration;

use cruntime::RuntimeError;
use ctx::Ctx;
use rt_process::RuntimeFailure;

use super::git;

/// The end of the round, by its deadline or a cancellation, is no fault of Git's.
#[tokio::test]
async fn a_git_the_end_of_the_round_stopped_is_cancelled_and_one_that_failed_is_an_unavailable_tool() {
    let directory = tempfile::tempdir().unwrap();
    let code = async |ctx: &Ctx, command: &str| {
        let alias = format!("alias.run=!{command}");
        let error = git(ctx, directory.path(), &["-c", &alias, "run"]).await.unwrap_err();
        RuntimeFailure::code_of(&error)
    };
    let ctx = Ctx::background();
    assert_eq!(code(&ctx, "exit 3").await, Some(RuntimeError::ToolUnavailable));
    let ending = ctx.with_timeout(Duration::from_millis(300));
    assert_eq!(code(&ending, "sleep 60").await, Some(RuntimeError::Cancelled));
}
