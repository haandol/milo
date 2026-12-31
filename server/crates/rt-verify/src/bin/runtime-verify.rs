//! The native gate of the work runtime's image as a command. It prints one JSON line of what it observed and succeeds when
//! the gate passed; a failure prints fixed lines on standard error, never its cause.
//!
//! With `--expect-unavailable` it succeeds only when the actual isolation probe fails as `tool_unavailable`, for a host
//! that denies the namespaces. `MILO_NATIVE_TOOLS_ROOT` names the directory of the pinned plugins (`/opt/milo/tools` when
//! unset) and `MILO_NATIVE_CODEX_EXECUTABLE` the Codex CLI (the first `codex` on the PATH when unset or empty).

use std::process::ExitCode;

use ctx::Ctx;

#[tokio::main(worker_threads = 4)]
async fn main() -> ExitCode {
    logging::hide_panic_messages();
    let expect_unavailable = std::env::args_os().any(|argument| argument == "--expect-unavailable");
    if rt_verify::verify(&Ctx::background(), expect_unavailable).await {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
