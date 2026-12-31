use std::time::Duration;

use bytes::Bytes;
use http::Request;
use tokio::process::Command;

/// The time an invocation has.
pub const TIME: Duration = Duration::from_millis(500);

/// Runs the ignored test `function` of this program as a Lambda function that gets `events`, until no event is left.
/// Answers what it told the Runtime API, in order, and what it printed.
pub async fn invoked(function: &str, events: &[&str]) -> (Vec<Request<Bytes>>, String) {
    let mut program = Command::new(std::env::current_exe().unwrap());
    program.args(["--exact", function, "--ignored", "--nocapture"]);
    let (told, output) = lambda::testing::invoke(&mut program, events, TIME).await;
    let printed = String::from_utf8(output.stdout).unwrap();
    assert!(output.status.success(), "{printed}\n{}", String::from_utf8_lossy(&output.stderr));
    (told, printed)
}
