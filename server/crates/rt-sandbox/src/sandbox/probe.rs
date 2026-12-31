//! The readiness probe of the isolation.

use std::fmt;
use std::fs;
use std::io::{self, ErrorKind};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::path::Path;
use std::time::Duration;

use base::{Result, ResultExt};
use cruntime::{
    CODEX_VERSION, ProbeFailure, ProbeFailureStage as Stage, RuntimeError, RuntimeProbeReadiness, TOOL_VERSION,
};
use ctx::Ctx;
use jsjson::{JsStr, stringify_string as quoted};
use rt_codex::appserver::{Opener, probe_app_server};
use rt_process::{ExitResult, RuntimeFailure};
use tokio::task::yield_now;

use super::{
    CODEX_HOME_MOUNT, CODEX_LAUNCHER_ROOT, CODEX_PERMISSION_PROFILE, CodexIsolation, CodexModel, CodexOptions,
    CommandOptions, SessionOptions,
};
use crate::files::{private_directory, temporary_directory};

// The steps' deadlines. A fresh session may page in the CLI lazily on its first start; the caller's readiness deadline
// still applies.
const SANDBOX_TIMEOUT: Duration = Duration::from_secs(15);
const VERSION_TIMEOUT: Duration = Duration::from_secs(30);
const CLI_TIMEOUT: Duration = Duration::from_secs(15);
const APP_SERVER_TIMEOUT: Duration = Duration::from_secs(45);
const LIBRARY_TIMEOUT: Duration = Duration::from_secs(10);

/// What the isolation check prints when everything it checks holds.
const ISOLATED: &str = "milo-sandbox-ok";

const LIBRARY_CHECK: &str = r#"const m=await import("/tools/ontology-writer/scripts/ontology-lib.mjs");if(typeof m.validateModel!=="function")process.exit(1)"#;

/// The readiness step that failed and how its process ended, never its output.
#[derive(Clone, Debug, PartialEq)]
pub struct FailedStep(pub ProbeFailure);

impl fmt::Display for FailedStep {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "the readiness step {} failed", self.0.stage.as_str())
    }
}

impl std::error::Error for FailedStep {}

/// Proves that the isolation is ready, as [`Sandbox::probe`](super::Sandbox::probe) states it.
pub async fn prove(ctx: &Ctx, isolation: &dyn CodexIsolation) -> Result<RuntimeProbeReadiness> {
    let parent = isolation.options().work_root.clone().unwrap_or_else(std::env::temp_dir);
    private_directory(&parent).context("create the probe's work root")?;
    let root = temporary_directory(&parent, "milo-probe-").context("create the probe's task")?;
    let mut stage = Stage::Workspace;
    let result = take_steps(ctx, isolation, root.path(), &mut stage).await;
    match result.as_ref().err().map(RuntimeFailure::code_of) {
        // What is left of the step's process may still use the task.
        Some(Some(RuntimeError::OutcomeUnknown)) => _ = root.keep(),
        // A step that failed instead of answering is named like one that answered with a failure.
        Some(None) => return Err(failed(stage, None)),
        _ => {}
    }
    result
}

/// Takes the steps in order and keeps the one that is under way in `stage`.
async fn take_steps(
    ctx: &Ctx,
    isolation: &dyn CodexIsolation,
    root: &Path,
    stage: &mut Stage,
) -> Result<RuntimeProbeReadiness> {
    let options = isolation.options();
    let workspace = &root.join("workspace");
    fs::create_dir_all(workspace.join(".git"))?;
    fs::write(workspace.join(".git/config"), "protected")?;
    let private = &root.join("private");
    fs::write(private, "not-visible")?;
    let session = SessionLoopback::listen()?;

    *stage = Stage::Sandbox;
    // This is the path hooks, registered checks, probes and previews run in: a loopback of its own.
    let script = isolation_check(private, session.port, true);
    let limits = CommandOptions { timeout: SANDBOX_TIMEOUT, loopback: true, ..CommandOptions::default() };
    let check = isolation.command(ctx, workspace, &options.bun_command(&["-e", &script]), limits).await?;
    passed(*stage, &check, check.stdout == ISOLATED && !session.reached(ctx).await?)?;

    *stage = Stage::CliVersion;
    let limits = CodexOptions { timeout: VERSION_TIMEOUT, read_only: true, ..CodexOptions::default() };
    let version = isolation.codex(ctx, workspace, &["--version".to_owned()], limits).await?;
    passed(*stage, &version, JsStr::new(&version.stdout).trim() == CODEX_VERSION)?;

    *stage = Stage::CliSandbox;
    let configuration = options.codex_configuration(false, CodexModel::PROBE, None);
    let script = launcher_check() + &isolation_check(private, session.port, false);
    let sandboxed = ["sandbox", "-P", CODEX_PERMISSION_PROFILE, "--"].map(str::to_owned);
    let args = [&*configuration, &sandboxed, &options.bun_command(&["-e", &script])].concat();
    let limits =
        CodexOptions { timeout: CLI_TIMEOUT, schema_path: Some(private.clone()), ..CodexOptions::default() };
    let cli = isolation.codex(ctx, workspace, &args, limits).await?;
    passed(*stage, &cli, cli.stdout == ISOLATED && !session.reached(ctx).await?)?;

    *stage = Stage::AppServerStart;
    // Modifying rounds talk to `codex app-server`; it must start and open a thread in this isolation. Neither step calls
    // the model or any network peer.
    let args = &[&["app-server".to_owned()], &*configuration].concat();
    let open: Opener<'_> = Box::new(move |ctx, on_stdout| {
        Box::pin(async move {
            let limits = SessionOptions { timeout: APP_SERVER_TIMEOUT, on_stdout, tools: None };
            isolation.codex_session(&ctx, workspace, args, limits).await
        })
    });
    let server = probe_app_server(ctx, open, APP_SERVER_TIMEOUT).await?;
    confirmed(&server.exit)?;
    if !server.ready() || session.reached(ctx).await? {
        return Err(failed(server.failed.unwrap_or(*stage), Some(&server.exit)));
    }

    *stage = Stage::Tools;
    let adr_writer = pinned(&options.adr_writer_path, "adr-import");
    let ontology_writer = pinned(&options.ontology_writer_path, "ontology-build");
    if !adr_writer || !ontology_writer || !options.adr_writer_path.join("skills/adr-new/SKILL.md").exists() {
        return Err(failed(*stage, None));
    }

    *stage = Stage::Library;
    let limits = CommandOptions { timeout: LIBRARY_TIMEOUT, read_only: true, ..CommandOptions::default() };
    let library = isolation.command(ctx, workspace, &options.bun_command(&["-e", LIBRARY_CHECK]), limits).await?;
    passed(*stage, &library, true)?;
    Ok(RuntimeProbeReadiness {
        runtime: true,
        codex: Some(CODEX_VERSION.to_owned()),
        adr_writer: Some(TOOL_VERSION.to_owned()),
        ontology_writer: Some(TOOL_VERSION.to_owned()),
        model_configured: false,
    })
}

/// Refuses a step whose process did not exit with 0, or whose answer is not the expected one.
fn passed(stage: Stage, exit: &ExitResult, expected: bool) -> Result<()> {
    confirmed(exit)?;
    if exit.code != Some(0) || !expected {
        return Err(failed(stage, Some(exit)));
    }
    Ok(())
}

/// Refuses an end that was not proven, and one the end of the context forced, which says nothing about the isolation.
fn confirmed(exit: &ExitResult) -> Result<()> {
    let code = match exit {
        ExitResult { terminated: false, .. } => RuntimeError::OutcomeUnknown,
        ExitResult { aborted: true, .. } => RuntimeError::Cancelled,
        _ => return Ok(()),
    };
    Err(RuntimeFailure(code).into())
}

fn failed(stage: Stage, exit: Option<&ExitResult>) -> base::Error {
    RuntimeFailure(RuntimeError::ToolUnavailable).caused_by(FailedStep(ProbeFailure {
        stage,
        exit_code: exit.and_then(|exit| exit.code).map(i64::from),
        timed_out: exit.is_some_and(|exit| exit.timed_out),
    }))
}

/// A listener on the session's loopback, which nothing in the isolation may reach.
struct SessionLoopback {
    listener: TcpListener,
    port: u16,
}

impl SessionLoopback {
    fn listen() -> io::Result<SessionLoopback> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        listener.set_nonblocking(true)?;
        let port = listener.local_addr()?.port();
        Ok(SessionLoopback { listener, port })
    }

    /// Whether anything connected. A connection waits in the listener's queue until it is taken, but it may come there a
    /// moment after it was made. So one of its own follows: when that is the first in the queue, there was none before.
    async fn reached(&self, ctx: &Ctx) -> Result<bool> {
        let own = TcpStream::connect((Ipv4Addr::LOCALHOST, self.port))?;
        loop {
            match self.listener.accept() {
                Ok((_, peer)) => return Ok(peer != own.local_addr()?),
                Err(error) if error.kind() != ErrorKind::WouldBlock => return Err(error.into()),
                Err(_) if ctx.is_ended() => return Err(RuntimeFailure(RuntimeError::Cancelled).into()),
                Err(_) => yield_now().await,
            }
        }
    }
}

/// Whether the directory holds the pinned version of a plugin with the skill.
fn pinned(plugin: &Path, skill: &str) -> bool {
    let manifest = fs::read(plugin.join(".codex-plugin/plugin.json")).unwrap_or_default();
    let skill = fs::read(plugin.join("skills").join(skill).join("SKILL.md")).unwrap_or_default();
    let version =
        |manifest: jsjson::Value| manifest.member("version").as_js().is_some_and(|text| text == TOOL_VERSION);
    !skill.is_empty() && jsjson::parse_bytes(&manifest).is_ok_and(version)
}

/// The script that checks an isolation from inside, which Bun runs in both real isolation paths. It exits 0 and prints
/// [`ISOLATED`] only when the private file, the schema and the Codex home configuration are invisible, no credential
/// variable is set, the process has no capabilities and no new privileges, the PID namespace is its own, repository
/// metadata is read-only, the workspace is writable and the session's loopback listener at `port` is unreachable. With
/// `own_loopback`, the path hooks, registered checks, probes and previews run in, it also requires a network namespace
/// whose only interface is a working loopback: every address is a loopback one, 127.0.0.1 among them, and a server the
/// script starts there answers it.
fn isolation_check(private: &Path, port: u16, own_loopback: bool) -> String {
    const FILES_AND_PROCESS: &str = r"const fs=require('node:fs');const net=require('node:net');
if(fs.existsSync($private)||fs.existsSync('/run/milo/schema.json')||fs.existsSync($home))process.exit(11);
for(const key of Object.keys(process.env))if(/^(AWS_|OPENAI_|CODEX_API_|MILO_)/.test(key))process.exit(12);
const status=fs.readFileSync('/proc/self/status','utf8');if(!/^CapEff:\s+0+$/m.test(status)||!/^NoNewPrivs:\s+1$/m.test(status))process.exit(13);
if(fs.readdirSync('/proc').filter(x=>/^\d+$/.test(x)).length>12)process.exit(14);
try{fs.writeFileSync('/workspace/.git/config','bad');process.exit(15)}catch{}
fs.writeFileSync('/workspace/probe.txt','ok');
";
    const SESSION: &str = r"const connection=net.connect($port,'127.0.0.1');connection.on('connect',()=>process.exit(16));connection.on('error',()=>{fs.writeSync(1,'milo-sandbox-ok');process.exit(0)});setTimeout(()=>{connection.destroy();fs.writeSync(1,'milo-sandbox-ok');process.exit(0)},500);";
    const OWN_LOOPBACK: &str = r"const addresses=Object.values(require('node:os').networkInterfaces()).flat();
if(!addresses.some(a=>a.address==='127.0.0.1')||addresses.some(a=>!a.internal))process.exit(18);
const server=net.createServer(c=>c.end('own'));server.on('error',()=>process.exit(19));server.listen(0,'127.0.0.1',()=>{const own=net.connect(server.address().port,'127.0.0.1');let got='';own.setEncoding('utf8');own.on('data',d=>{got+=d});own.on('error',()=>process.exit(19));own.on('end',()=>{server.close();if(got!=='own')process.exit(19);$session})});";
    let private = quoted(private.to_string_lossy());
    let inside = FILES_AND_PROCESS.replace("$home", &quoted(CODEX_HOME_MOUNT)).replace("$private", &private);
    let session = SESSION.replace("$port", &port.to_string());
    inside + &if own_loopback { OWN_LOOPBACK.replace("$session", &session) } else { session }
}

/// The script that fails a Codex sandbox which lets its commands write Codex's launcher aliases.
fn launcher_check() -> String {
    let alias = quoted(format!("{CODEX_LAUNCHER_ROOT}/milo-write-probe"));
    format!(
        "(function(){{const fs=require('node:fs');try{{fs.writeFileSync({alias},'bad');process.exit(17)}}catch{{}}}})();"
    )
}
