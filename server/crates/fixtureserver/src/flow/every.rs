//! Every delivery flow, side by side.

use std::path::Path;
use std::pin::pin;
use std::process::{Output, Stdio};
use std::time::Duration;

use base::{Result, bail};
use ctx::Ctx;
use futures::StreamExt;
use futures::stream::FuturesUnordered;
use rustix::process::{Pid, Signal, kill_process};
use tokio::process::Command;
use tokio::time::Instant;

use super::cases::CASES;

/// How long a flow that was asked to stop has to delete what it made.
const STOP_WAIT: Duration = Duration::from_secs(10);

/// Delivers every flow, each in a process of its own with its own table and runtime, and prints what each observed; for
/// one that failed also what Milo logged.
pub async fn deliver_every(ctx: &Ctx) -> Result<()> {
    let executable = std::env::current_exe()?;
    let mut running: FuturesUnordered<_> = CASES
        .iter()
        .map(|case| {
            let (ctx, executable) = (ctx.clone(), executable.clone());
            async move {
                let began = Instant::now();
                (case.name, deliver_alone(&ctx, &executable, case.name).await, began.elapsed().as_secs())
            }
        })
        .collect();
    let mut failed = Vec::new();
    while let Some((name, ended, seconds)) = running.next().await {
        match ended {
            Ok(Output { status, stdout, .. }) if status.success() => {
                print!("{name} passed in {seconds}s\n{}", String::from_utf8_lossy(&stdout));
            }
            ended => {
                let (said, logged) = match &ended {
                    Ok(output) => {
                        (String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr))
                    }
                    Err(error) => (Default::default(), format!("{error}\n").into()),
                };
                print!("{name} FAILED in {seconds}s\n{said}{logged}");
                failed.push(name);
            }
        }
    }
    if !failed.is_empty() {
        bail!("flows failed: {}", failed.join(", "));
    }
    Ok(())
}

/// Runs one flow to its end. Once `ctx` ends the flow is asked to stop, and killed when it does not.
async fn deliver_alone(ctx: &Ctx, executable: &Path, name: &str) -> Result<Output> {
    let mut command = Command::new(executable);
    command.args(["-flow", name]).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let flow = command.kill_on_drop(true).spawn()?;
    let process = flow.id().and_then(|id| Pid::from_raw(id.try_into().ok()?));
    let mut ended = pin!(flow.wait_with_output());
    tokio::select! {
        ended = &mut ended => return Ok(ended?),
        _ = ctx.done() => {}
    }
    if let Some(process) = process {
        let _ = kill_process(process, Signal::TERM);
    }
    match tokio::time::timeout(STOP_WAIT, ended).await {
        Ok(ended) => Ok(ended?),
        Err(_) => bail!("it did not stop"),
    }
}
