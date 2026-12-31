//! Runs git.

use std::ffi::OsString;
use std::fmt;
use std::path::Path;
use std::pin::pin;
use std::process::Stdio;
use std::time::Duration;

use base::Result;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use ctx::Ctx;
use domain::{Code, Failure};
use rustix::process::{Pid, Signal, kill_process_group};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, Command};

/// Git, and the bounds of each of its commands.
pub(crate) struct Git {
    /// Where git is looked up, and what it finds its own programs in.
    pub path: OsString,
    /// How long a command may take; it is killed past it.
    pub timeout: Duration,
    /// How many bytes a command may write; it is killed past them.
    pub max_output: usize,
}

impl Default for Git {
    fn default() -> Git {
        Git {
            path: std::env::var_os("PATH").unwrap_or_default(),
            timeout: Duration::from_secs(120),
            max_output: 64 * 1024 * 1024,
        }
    }
}

/// Who a command says it is to the remote.
pub(crate) struct Login<'a> {
    pub username: &'static str,
    pub token: &'a str,
}

/// What git says of a server that does not serve a commit by its id, or no shallow history. Any other failure, such as one
/// of the network or a refused credential, is final.
const REFUSALS: [&str; 3] =
    ["not our ref", "server does not allow request for unadvertised object", "does not support shallow"];

/// How much of git's diagnostics is read for a refusal. They are never logged or answered.
const DIAGNOSTICS_BYTES: usize = 64 * 1024;

/// The remote refused what was asked as a request it does not serve. It is a `provider_unavailable` failure for whoever
/// has nothing else to ask.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Refused;

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(Code::ProviderUnavailable.message())
    }
}

impl std::error::Error for Refused {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        static CAUSE: Failure = Failure { code: Code::ProviderUnavailable };
        Some(&CAUSE)
    }
}

impl Git {
    /// Runs git in `dir` and answers what it wrote.
    ///
    /// Its environment is fixed: `PATH` and `LANG`, no configuration but the repository's, no prompt, hooks looked for in
    /// `/dev/null` and, with a login, its HTTP basic authorization as an extra header. A git that cannot start is
    /// `tool_unavailable`; a failure, a timeout, a `ctx` that ended or too much output is `provider_unavailable`.
    pub async fn run(
        &self,
        ctx: &Ctx,
        dir: &Path,
        args: &[&str],
        login: Option<&Login<'_>>,
        input: &[u8],
    ) -> Result<Vec<u8>> {
        if ctx.is_ended() {
            return Err(Code::ProviderUnavailable.error());
        }
        let mut child = self.command(dir, args, login).spawn().map_err(|_| Code::ToolUnavailable)?;
        let limited = ctx.with_timeout(self.timeout);
        let run = finish(&limited, &mut child, input, self.max_output).await;
        match run.output.filter(|_| run.succeeded && !limited.is_ended()) {
            Some(output) => Ok(output),
            None if !ctx.is_ended() && is_refusal(&run.diagnostics) => Err(Refused.into()),
            None => Err(Code::ProviderUnavailable.error()),
        }
    }

    fn command(&self, dir: &Path, args: &[&str], login: Option<&Login<'_>>) -> Command {
        let mut command = Command::new("git");
        command
            .args(["-c", "protocol.file.allow=never", "-c", "http.followRedirects=false"])
            .args(args)
            .current_dir(dir)
            .env_clear()
            .env("PATH", &self.path)
            .env("LANG", "C.UTF-8")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_CONFIG_COUNT", if login.is_some() { "2" } else { "1" })
            .env("GIT_CONFIG_KEY_0", "core.hooksPath")
            .env("GIT_CONFIG_VALUE_0", "/dev/null");
        if let Some(Login { username, token }) = login {
            let basic = STANDARD.encode(format!("{username}:{token}"));
            command
                .env("GIT_CONFIG_KEY_1", "http.extraHeader")
                .env("GIT_CONFIG_VALUE_1", format!("Authorization: Basic {basic}"));
        }
        // It leads a group of its own, so what it started to talk to the remote is killed with it.
        command.process_group(0).kill_on_drop(true);
        command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        command
    }
}

/// What a command left once it and what it started had ended.
struct Run {
    succeeded: bool,
    /// None when it wrote more than it may.
    output: Option<Vec<u8>>,
    /// The start of what it said beside its output.
    diagnostics: Vec<u8>,
}

/// Feeds and reads a command to its end, which is a killed one's when `ctx` ends or it writes more than `max_output`
/// bytes.
async fn finish(ctx: &Ctx, child: &mut Child, input: &[u8], max_output: usize) -> Run {
    let group = child.id().and_then(|id| Pid::from_raw(id as i32));
    let kill = || {
        if let Some(group) = group {
            // One that ended meanwhile needs no signal.
            let _ = kill_process_group(group, Signal::KILL);
        }
    };
    let (stdin, stdout, stderr) = (child.stdin.take(), child.stdout.take(), child.stderr.take());
    let feed = async {
        if let Some(mut stdin) = stdin {
            // A command that reads no more says itself whether it failed.
            let _ = stdin.write_all(input).await;
        }
    };
    let output = async {
        let output = read_all(stdout, max_output).await;
        if output.is_none() {
            kill();
        }
        output
    };
    let mut end = pin!(async {
        let ((), output, diagnostics) = tokio::join!(feed, output, read_start(stderr, DIAGNOSTICS_BYTES));
        let succeeded = child.wait().await.is_ok_and(|status| status.success());
        Run { succeeded, output, diagnostics }
    });
    tokio::select! {
        biased;
        run = &mut end => run,
        _ = ctx.done() => {
            // The pipes close once all that held them is gone, so nothing writes to the repository after this.
            kill();
            end.await
        }
    }
}

/// Everything a pipe brings; None as soon as that is more than `limit` bytes.
async fn read_all(pipe: Option<impl AsyncRead + Unpin>, limit: usize) -> Option<Vec<u8>> {
    let mut read = Vec::new();
    // One byte more than the limit tells that there are more.
    pipe?.take(limit as u64 + 1).read_to_end(&mut read).await.ok()?;
    (read.len() <= limit).then_some(read)
}

/// The first `limit` bytes a pipe brings. It is read to its end, so its writer never waits for a reader.
async fn read_start(pipe: Option<impl AsyncRead + Unpin>, limit: usize) -> Vec<u8> {
    let mut start = Vec::new();
    let Some(mut pipe) = pipe else { return start };
    let _ = (&mut pipe).take(limit as u64).read_to_end(&mut start).await;
    let _ = tokio::io::copy(&mut pipe, &mut tokio::io::sink()).await;
    start
}

fn is_refusal(diagnostics: &[u8]) -> bool {
    let text = String::from_utf8_lossy(diagnostics).to_lowercase();
    REFUSALS.iter().any(|refusal| text.contains(refusal))
}
