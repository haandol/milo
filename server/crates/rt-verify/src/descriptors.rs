//! The descriptors a command of the isolation inherits, as the browser of the UI test lane does.

use std::fs::DirBuilder;
use std::io::{Write, pipe};
use std::os::unix::fs::DirBuilderExt;
use std::path::Path;
use std::time::Duration;

use base::Result;
use ctx::Ctx;
use rt_sandbox::sandbox::{CommandOptions, Isolation};
use tokio::io::AsyncReadExt;
use tokio::net::unix::pipe::Receiver;

use crate::expectation::ensure;

/// What goes through the command's descriptor 3 and comes back on its descriptor 4.
const PING: &str = "milo-descriptor-ping";

/// Lists the descriptors the command sees inside the isolation, then copies descriptor 3 to descriptor 4.
const SCRIPT: &str = r"ls -1 /proc/self/fd | tr '\n' ' '; cat <&3 >&4";

const LIMIT: Duration = Duration::from_secs(30);

/// Runs one command in the isolation with two pipes as its descriptors 3 and 4, and proves that both reach the command
/// through unshare and bwrap: the command lists them and copies what the gate writes on the one to the other. Answers the
/// descriptors the command saw.
pub async fn pass_descriptors(ctx: &Ctx, isolation: &dyn Isolation, tasks: &Path) -> Result<String> {
    let workspace = tasks.join("descriptors").join("workspace");
    DirBuilder::new().recursive(true).mode(0o700).create(&workspace)?;
    let (command_input, mut ping) = pipe()?;
    let (reply, command_output) = pipe()?;
    // The pipe holds it all, so nothing waits for the command.
    ping.write_all(PING.as_bytes())?;
    drop(ping);
    let command = ["bash", "-c", SCRIPT].map(str::to_owned);
    let options = CommandOptions {
        timeout: LIMIT,
        extra_files: vec![command_input.into(), command_output.into()],
        ..CommandOptions::default()
    };
    let result = isolation.command(ctx, &workspace, &command, options).await?;
    ensure(result.terminated, "The descriptor command must terminate.")?;
    ensure(result.code == Some(0), "The descriptor command must copy descriptor 3 to descriptor 4.")?;
    let mut received = Vec::new();
    let mut reply = Receiver::from_owned_fd(reply.into())?.take(1024);
    ctx.with_timeout(LIMIT).run(reply.read_to_end(&mut received)).await??;
    ensure(received == PING.as_bytes(), "Descriptor 4 must carry back what descriptor 3 received.")?;
    let seen: Vec<&str> = result.stdout.split_whitespace().collect();
    ensure(
        seen.contains(&"3") && seen.contains(&"4"),
        "Descriptors 3 and 4 must reach the command inside the isolation.",
    )?;
    Ok(seen.join(" "))
}
