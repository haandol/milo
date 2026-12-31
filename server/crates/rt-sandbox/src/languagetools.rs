//! Installs a profile's declared language tools with the image's pinned mise, with the workspace hooks' isolation and
//! egress, into the session's tools directory outside every workspace, and resolves the bin directories later processes
//! put on their PATH.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use base::{Result, ResultExt};
use cruntime::{HookResult, HookResultHook, HookResultStatus, RuntimeError};
use ctx::Ctx;
use rt_egress::Network;
use rt_process::RuntimeFailure;
use schemaset::Record;

use crate::files::{private_directory, temporary_directory};
use crate::hooks::{self, Process, elapsed_ms, run_hook, run_with_egress};
use crate::sandbox::{
    CommandOptions, Isolation, LANGUAGE_TOOLS_ROOT, MISE_EXECUTABLE, Mount, Options, Tools, Variable,
};
use crate::shell_word;

/// The mise release the image pins at [`MISE_EXECUTABLE`]; the native runtime gate checks the image carries it.
pub const MISE_VERSION: &str = "2026.11.16";

/// The most bin directories the installed tools may put on PATH.
const BIN_PATHS_MAX: usize = 50;

/// Executables only the runtime image provides: Codex and the sandbox helpers its commands find by name. A tool that
/// brought one would put its own program in their place on the PATH of Codex's commands, outside the pinned permission
/// profile, so such an installation fails.
const RESERVED_EXECUTABLES: [&str; 3] = ["codex", "codex-linux-sandbox", "bwrap"];

/// The environment of the runner's own mise processes. Their data directory is the session's tools directory; cache,
/// state and configuration are the process's scratch files, which go with it. No configuration file exists for them to
/// read: the global and system files point at nothing, and they run in an empty directory where the search for project
/// files stops, so a repository's `.mise.toml` or `.tool-versions` never reaches them. They answer mise's confirmation
/// prompts themselves, as no one else can.
pub fn mise_environment() -> Vec<Variable> {
    [
        ("MISE_DATA_DIR", LANGUAGE_TOOLS_ROOT),
        ("MISE_CACHE_DIR", "/tmp/task/mise/cache"),
        ("MISE_STATE_DIR", "/tmp/task/mise/state"),
        ("MISE_CONFIG_DIR", "/tmp/task/mise/config"),
        ("MISE_GLOBAL_CONFIG_FILE", "/tmp/task/mise/config/config.toml"),
        ("MISE_SYSTEM_CONFIG_FILE", "/tmp/task/mise/system.toml"),
        ("MISE_CEILING_PATHS", "/workspace"),
        ("MISE_YES", "1"),
    ]
    .map(|(name, value)| Variable::new(name, value))
    .into()
}

/// One declared language tool: its mise registry name and version.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tool {
    pub name: String,
    pub version: String,
}

/// A definition's tools in the order the definition declares them, which is also their order on PATH.
pub fn declared(tools: &Record<String>) -> Vec<Tool> {
    tools.iter().map(|(name, version)| Tool { name: name.clone(), version: version.clone() }).collect()
}

/// `name@version` of each tool, in the given order.
pub fn requests(tools: &[Tool]) -> Vec<String> {
    tools.iter().map(|tool| format!("{}@{}", tool.name, tool.version)).collect()
}

/// The session's tools directory on the host: outside every workspace, so no tool file enters a candidate.
pub fn directory(options: &Options) -> PathBuf {
    options
        .tools_root
        .clone()
        .unwrap_or_else(|| options.work_root.clone().unwrap_or_else(std::env::temp_dir).join("language-tools"))
}

/// One installation of declared tools.
#[derive(Clone, Default)]
pub struct Installation {
    /// The directory the empty working directory and the proxy socket's directory are made in.
    pub root: PathBuf,
    pub tools: Vec<Tool>,
    /// The installation's and the resolution's time together: the hooks' time limit.
    pub timeout: Duration,
    /// See [`Process::network`].
    pub network: Option<Arc<dyn Network>>,
}

/// The installation's step record and, when it passed, the tools later processes run with.
#[derive(Clone, Debug, PartialEq)]
pub struct Installed {
    pub result: HookResult,
    pub tools: Option<Tools>,
}

/// Installs exactly the declared language tools with mise and resolves their bin directories. The installation has the
/// workspace hooks' isolation and network rules: no secrets, egress only through the filtering proxy to public addresses.
/// It runs in an empty directory instead of the workspace and writes only the session's tools directory; a version
/// installed there before is reused. The resolution has no network. The step's record ends with the resolved bin
/// directories, which name the installed versions.
///
/// A failure or timeout, a bin directory outside the tools root or a tool that brings one of the image's reserved
/// executables answers no tools, and the caller ends the round before Codex. An unconfirmed termination is
/// `outcome_unknown`, as for a hook.
pub async fn install(ctx: &Ctx, isolation: &dyn Isolation, installation: Installation) -> Result<Installed> {
    let Installation { root, tools, timeout, network } = installation;
    let options = isolation.options();
    let source = directory(options);
    private_directory(&source).context("create the tools directory")?;
    let neutral = temporary_directory(&root, "tools-").context("create the installation directory")?;
    let started = Instant::now();
    let record = |status, output: &str, tools| {
        let result = HookResult {
            duration_ms: elapsed_ms(started),
            output: hooks::tail(output).to_owned(),
            ..HookResult::new(HookResultHook::InstallTools, status)
        };
        Ok(Installed { result, tools })
    };

    let mise = options.mise_executable.as_deref().unwrap_or(MISE_EXECUTABLE);
    let mise = |verb: &str| [&[mise.to_owned(), verb.to_owned()], &*requests(&tools)].concat();
    let words: Vec<String> = mise("install").iter().map(|word| shell_word(word)).collect();
    let mounts = vec![Mount::writable(&source, LANGUAGE_TOOLS_ROOT)];
    let process = Process {
        root,
        workspace: neutral.path().to_owned(),
        script: format!("exec {}", words.join(" ")),
        timeout,
        network,
        env: mise_environment(),
        mounts: mounts.clone(),
        ..Process::default()
    };
    let installed = run_with_egress(ctx, isolation, process).await?.result;
    if !installed.terminated {
        return Err(RuntimeFailure(RuntimeError::OutcomeUnknown).into());
    }
    let log = installed.stdout + &installed.stderr;
    if installed.timed_out {
        return record(HookResultStatus::TimedOut, &log, None);
    }
    if installed.code != Some(0) || installed.overflow {
        return record(HookResultStatus::Failed, &log, None);
    }
    let remaining = Duration::from_millis(timeout.saturating_sub(started.elapsed()).as_millis() as u64);
    if remaining.is_zero() {
        return record(HookResultStatus::TimedOut, &log, None);
    }

    // The resolution needs no network: it reads what the installation left.
    let limits =
        CommandOptions { timeout: remaining, env: mise_environment(), mounts, ..CommandOptions::default() };
    let resolved = isolation.command(ctx, neutral.path(), &mise("bin-paths"), limits).await;
    let resolved = resolved.context("resolve the language tools")?;
    if !resolved.terminated {
        return Err(RuntimeFailure(RuntimeError::OutcomeUnknown).into());
    }
    let path: Vec<String> =
        resolved.stdout.split('\n').filter(|line| !line.is_empty()).map(str::to_owned).collect();
    let listed = resolved.code == Some(0) && !resolved.overflow && (1..=BIN_PATHS_MAX).contains(&path.len());
    if !listed || !path.iter().all(|line| is_bin_path(line)) {
        let status = if resolved.timed_out { HookResultStatus::TimedOut } else { HookResultStatus::Failed };
        return record(status, &(log + &resolved.stdout + &resolved.stderr), None);
    }
    let log = log + &path.join("\n") + "\n";
    if let Some(reserved) = reserved_executable(&source, &path) {
        let refusal = format!("A declared tool provides {reserved}, which only the runtime image provides.\n");
        return record(HookResultStatus::Failed, &(log + &refusal), None);
    }
    record(HookResultStatus::Passed, &log, Some(Tools { source, path }))
}

/// Whether the line is a bin directory mise may report: under the tools root, without a PATH separator, a space or a
/// current or parent step.
fn is_bin_path(line: &str) -> bool {
    below_tools_root(line).is_some_and(|below| {
        below.split('/').all(|step| {
            let named = |byte: u8| byte.is_ascii_alphanumeric() || b"._+@~=,-".contains(&byte);
            (1..=255).contains(&step.len()) && step.bytes().all(named) && step != "." && step != ".."
        })
    })
}

fn below_tools_root(line: &str) -> Option<&str> {
    line.strip_prefix(LANGUAGE_TOOLS_ROOT)?.strip_prefix('/')
}

/// The first reserved executable that one of the bin directories holds.
fn reserved_executable(source: &Path, path: &[String]) -> Option<&'static str> {
    path.iter().filter_map(|directory| below_tools_root(directory)).find_map(|directory| {
        let directory = source.join(directory);
        RESERVED_EXECUTABLES.into_iter().find(|name| directory.join(name).symlink_metadata().is_ok())
    })
}

/// The `before_remove` hook of a cached workspace a request leaves behind.
#[derive(Clone, Default)]
pub struct Removal {
    /// See [`Process::root`].
    pub root: PathBuf,
    pub workspace: PathBuf,
    pub script: String,
    /// The hook's time limit; the installation, when there is one, gets it as well.
    pub timeout: Duration,
    /// The profile's declared language tools.
    pub tools: Vec<Tool>,
    /// See [`Process::network`].
    pub network: Option<Arc<dyn Network>>,
}

/// Runs the `before_remove` hook of a cached workspace a request leaves behind as a round runs it: after the profile's
/// declared language tools were installed, within the hook's time limit, with them on its PATH. When the installation
/// fails the hook does not run and the installation's record is the answer; the removal follows either way, as a failed
/// `before_remove` never stops it.
pub async fn run_removal_hook(ctx: &Ctx, isolation: &dyn Isolation, removal: Removal) -> Result<HookResult> {
    let Removal { root, workspace, script, timeout, tools, network } = removal;
    let mut on_path = None;
    if !tools.is_empty() {
        let installation = Installation { root: root.clone(), tools, timeout, network: network.clone() };
        let installed = install(ctx, isolation, installation).await?;
        if installed.tools.is_none() {
            return Ok(installed.result);
        }
        on_path = installed.tools;
    }
    let process = Process { root, workspace, script, timeout, network, tools: on_path, ..Process::default() };
    run_hook(ctx, isolation, HookResultHook::BeforeRemove, process).await
}
