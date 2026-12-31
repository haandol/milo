//! Runs a project's workspace hooks in the task workspace with the isolation of registered checks and one way out to the
//! network: the supervisor's filtering egress proxy, reached through a Unix socket bind-mounted into the hook's otherwise
//! empty network namespace.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use base::{Result, ResultExt};
use cruntime::{FactoryHooks, HookResult, HookResultHook, HookResultStatus, RuntimeError};
use ctx::Ctx;
use domain::FACTORY_HOOK_TIMEOUT_MS;
use rt_egress::{Network, Proxy};
use rt_process::{ExitResult, RuntimeFailure};

use crate::files::temporary_directory;
use crate::sandbox::{CommandOptions, Isolation, Mount, Tools, Variable};

/// How much of the end of a hook's combined output is kept.
pub const OUTPUT_BYTES: usize = 8 * 1024;

/// Where the supervisor's proxy socket appears inside the hook sandbox.
pub const PROXY_SOCKET: &str = "/run/milo/egress.sock";

/// The script that runs a hook inside its sandbox, whose network namespace has only a loopback: it listens on 127.0.0.1,
/// pipes every connection to the supervisor's proxy socket, and runs the hook script with the proxy variables set for it
/// alone and its standard error merged into standard output. Node.js and yarn 2 and later follow a proxy only by settings
/// of their own. Bun runs it with `-e`; its arguments are the socket path and the script.
pub const RUNNER: &str = include_str!("../data/hook-runner.js");

/// The public CA certificate directories mounted read-only when they exist, so tools can verify HTTPS through the proxy.
/// Private key directories such as `/etc/ssl/private` are never mounted.
pub const CERTIFICATE_ROOTS: [&str; 3] = ["/etc/ssl/certs", "/etc/ca-certificates", "/etc/pki/ca-trust/extracted"];

/// One script run with the hooks' isolation and egress.
#[derive(Clone, Default)]
pub struct Process {
    /// The directory the proxy socket's temporary directory is made in.
    pub root: PathBuf,
    /// The directory mounted as the process's workspace and working directory.
    pub workspace: PathBuf,
    /// Runs with `/bin/bash -c`.
    pub script: String,
    pub timeout: Duration,
    /// Replaces the proxy's name resolution and connection to vetted addresses; None is the system's.
    pub network: Option<Arc<dyn Network>>,
    /// The installed language tools on the script's PATH.
    pub tools: Option<Tools>,
    /// Adds variables, for the runner's own tool processes; never a credential.
    pub env: Vec<Variable>,
    /// Mounts after the proxy socket and the certificate directories.
    pub mounts: Vec<Mount>,
    /// See [`CommandOptions::dependency_cache`].
    pub dependency_cache: bool,
}

/// How a script run with egress ended and how long it took by the runner's own measurement.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outcome {
    pub result: ExitResult,
    pub duration_ms: i64,
}

/// Runs the script with `/bin/bash` in the workspace with the isolation of registered checks: the same mounts, a cleared
/// environment without credentials or gateway tokens, and an empty network namespace whose only way out is a filtering
/// proxy started for this one process. The proxy and its socket are gone when it returns.
pub async fn run_with_egress(ctx: &Ctx, isolation: &dyn Isolation, process: Process) -> Result<Outcome> {
    let directory = temporary_directory(&process.root, "egress-").context("create the proxy directory")?;
    let socket = directory.path().join("proxy.sock");
    let mut egress = rt_egress::Options::default();
    if let Some(network) = process.network {
        egress.network = network;
    }
    let proxy = Proxy::start(&socket, egress).context("start the egress proxy")?;
    let started = Instant::now();
    let certificates = CERTIFICATE_ROOTS.into_iter().filter(|root| Path::new(root).exists());
    let mut mounts = vec![Mount::writable(&socket, PROXY_SOCKET)];
    mounts.extend(certificates.map(|root| Mount::read_only(root, root)));
    mounts.extend(process.mounts);
    let command = isolation.options().bun_command(&["-e", RUNNER, PROXY_SOCKET, &process.script]);
    let options = CommandOptions {
        timeout: process.timeout,
        loopback: true,
        mounts,
        tools: process.tools,
        env: process.env,
        dependency_cache: process.dependency_cache,
        ..CommandOptions::default()
    };
    let result = isolation.command(ctx, &process.workspace, &command, options).await;
    let duration_ms = elapsed_ms(started);
    proxy.close().await;
    Ok(Outcome { result: result.context("run with egress")?, duration_ms })
}

/// The whole milliseconds since `started`, rounded up.
pub fn elapsed_ms(started: Instant) -> i64 {
    started.elapsed().as_nanos().div_ceil(1_000_000) as i64
}

/// Runs one adopted workspace hook in the task workspace with the hooks' isolation and egress ([`run_with_egress`]). It
/// passes on exit code 0 without an output overflow and times out at its deadline; its output is kept as a truncated
/// tail. A process whose end was not confirmed is `outcome_unknown`; a cancellation or a deadline is the caller's to act
/// on.
pub async fn run_hook(
    ctx: &Ctx,
    isolation: &dyn Isolation,
    hook: HookResultHook,
    process: Process,
) -> Result<HookResult> {
    let Outcome { result, duration_ms } = run_with_egress(ctx, isolation, process).await?;
    if !result.terminated {
        return Err(RuntimeFailure(RuntimeError::OutcomeUnknown).into());
    }
    let status = match result.code {
        _ if result.timed_out => HookResultStatus::TimedOut,
        Some(0) if !result.overflow => HookResultStatus::Passed,
        _ => HookResultStatus::Failed,
    };
    let output = tail(&(result.stdout + &result.stderr)).to_owned();
    Ok(HookResult { duration_ms, output, ..HookResult::new(hook, status) })
}

/// The last [`OUTPUT_BYTES`] of the output, cut at a character boundary.
pub fn tail(output: &str) -> &str {
    &output[output.ceil_char_boundary(output.len().saturating_sub(OUTPUT_BYTES))..]
}

/// A hook's time limit within what remains of the round: the declared limit, or the default one.
pub fn timeout(hooks: &FactoryHooks, remaining: Duration) -> Duration {
    let limit = hooks.timeout_ms.unwrap_or(FACTORY_HOOK_TIMEOUT_MS.default);
    Duration::from_millis(limit.try_into().unwrap_or(0)).min(remaining)
}
