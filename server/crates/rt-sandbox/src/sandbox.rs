//! Runs Codex, workspace hooks and development checks inside the task session's Linux isolation: bubblewrap on an
//! empty root filesystem with only the runtime executables and the explicit task and tool roots mounted, a cleared and
//! fixed environment, no capabilities, and new user, PID, IPC and UTS namespaces.
//!
//! Codex keeps loopback for its trusted model gateway, and the commands it generates run under the granular permission
//! profile its configuration names. Hooks and checks additionally leave the session's network through `unshare`: a hook,
//! a registered check, an evaluation probe and a preview each get a network namespace of their own whose only interface
//! is a working loopback ([`CommandOptions::loopback`]), so a test can serve and reach its own loopback server while
//! nothing outside the namespace is reachable. The argument vectors, mounts, environment and paths built here are the
//! isolation contract.

mod catalog;
mod configuration;
mod probe;

use std::ffi::{OsStr, OsString};
use std::fs::{self, OpenOptions};
use std::io::{self, ErrorKind, Write};
use std::os::fd::OwnedFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use base::{Error, Result, ResultExt};
use cruntime::{RuntimeError, RuntimeProbeReadiness};
use ctx::Ctx;
use rt_codex::appserver::Session;
use rt_process::watch::Watch;
use rt_process::{ExitResult, OnStdout, RuntimeFailure};
use serde::{Deserialize, Serialize};

use crate::files::private_directory;

pub use catalog::{MODEL_CATALOG_PATH, model_catalog, write_model_catalog};
pub use configuration::{CodexModel, Effort, bun_command};
pub use probe::FailedStep;
#[doc(hidden)]
pub use probe::prove;

/// The image's bubblewrap.
pub const BWRAP_EXECUTABLE: &str = "/usr/bin/bwrap";

/// The image's unshare, which gives hooks and checks their own network namespace.
pub const UNSHARE_EXECUTABLE: &str = "/usr/bin/unshare";

/// The image's Bun, which the isolation mounts for the hook runner, the readiness probe's scripts, the tools' library
/// check and the ontology check.
pub const BUN_EXECUTABLE: &str = "/usr/local/bin/bun";

/// The image's pinned mise. It sits outside the fixed PATH, so no hook, check or Codex command runs it by name and reads
/// the repository's tool version files with it; only the runner calls it, by this path.
pub const MISE_EXECUTABLE: &str = "/usr/local/libexec/milo/mise";

/// The permission profile Codex's generated commands run under.
pub const CODEX_PERMISSION_PROFILE: &str = "milo-task";

/// The whole home configuration file of the app-server. `codex app-server` takes a project's trust from its home
/// configuration file and not from `-c` overrides, so without this file it loads the repository's `.codex/config.toml`
/// and starts the MCP servers listed there. The file is mounted read-only into the app-server's otherwise empty Codex
/// home. The one-shot `exec` ignores it (`--ignore-user-config`) and gets the same trust from its override.
pub const CODEX_HOME_CONFIGURATION: &str = "[projects.\"/workspace\"]\ntrust_level = \"untrusted\"\n";

/// The fixed PATH of every process in the isolation; only installed language tools go before it.
pub const FIXED_COMMAND_PATH: &str = "/usr/local/bin:/usr/bin:/bin";

/// Where the session's installed language tools appear inside the isolation. mise records absolute paths in what it
/// installs, so the installation and every later process see the tools at this one place.
pub const LANGUAGE_TOOLS_ROOT: &str = "/opt/milo-tools";

/// Where a task's dependency cache appears inside its hooks and checks.
pub const DEPENDENCY_CACHE_ROOT: &str = "/cache";

/// Where the task workspace appears inside the isolation, and every process's working directory.
pub const WORKSPACE_ROOT: &str = "/workspace";

/// Where a one-shot Codex invocation's output schema appears inside the isolation.
pub const SCHEMA_PATH: &str = "/run/milo/schema.json";

/// Codex's home inside the isolation. Codex's nested filesystem helpers replace `/tmp`, so its launcher aliases must live
/// outside it.
pub const CODEX_STATE_ROOT: &str = "/codex-state";

/// The launcher symlinks Codex re-enters its sandbox through.
const CODEX_LAUNCHER_ROOT: &str = "/codex-state/tmp/arg0-linux";

/// Where the app-server's home configuration file appears.
const CODEX_HOME_MOUNT: &str = "/codex-state/config.toml";

const SYSTEM_ROOTS: [&str; 7] =
    ["/usr", "/bin", "/sbin", "/lib", "/lib64", "/etc/ld.so.cache", "/etc/alternatives"];

/// An environment variable added to a process in the isolation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Variable {
    pub name: String,
    pub value: String,
}

impl Variable {
    pub fn new(name: impl Into<String>, value: impl Into<String>) -> Variable {
        Variable { name: name.into(), value: value.into() }
    }
}

/// The package-manager configuration of a process with the dependency cache: the caches that default under HOME, which
/// every isolated process gets fresh, point into the task's dependency cache instead, so what an install hook downloads
/// is there for the offline checks after it.
pub fn dependency_cache_environment() -> Vec<Variable> {
    [
        ("XDG_CACHE_HOME", "/cache/xdg"),
        ("GOPATH", "/cache/go"),
        ("GOMODCACHE", "/cache/go/pkg/mod"),
        ("GOCACHE", "/cache/go/build"),
        ("CARGO_HOME", "/cache/cargo"),
        ("GRADLE_USER_HOME", "/cache/gradle"),
        ("MAVEN_OPTS", "-Dmaven.repo.local=/cache/m2/repository"),
        ("npm_config_cache", "/cache/npm"),
        ("YARN_CACHE_FOLDER", "/cache/yarn"),
        // yarn 4 keeps the packages a Plug'n'Play project loads at run time here.
        ("YARN_GLOBAL_FOLDER", "/cache/yarn/global"),
        ("PIP_CACHE_DIR", "/cache/pip"),
        ("UV_CACHE_DIR", "/cache/uv"),
        ("POETRY_CACHE_DIR", "/cache/poetry"),
    ]
    .map(|(name, value)| Variable::new(name, value))
    .into()
}

/// A task workspace's dependency cache: beside the workspace, in the directory the task owns.
pub fn dependency_cache_of(workspace: &Path) -> PathBuf {
    workspace.with_file_name("dependency-cache")
}

/// The installed language tools a process runs with: the session's tools directory, mounted read-only so no process
/// changes what later rounds use, and the installed versions' bin directories, put before the fixed PATH.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tools {
    /// The tools directory on the host.
    pub source: PathBuf,
    /// Directories inside the isolation, under [`LANGUAGE_TOOLS_ROOT`].
    pub path: Vec<String>,
}

/// The PATH of a process in the isolation: the installed tools' bin directories first, then the fixed one.
pub fn command_path(tools: Option<&Tools>) -> String {
    let tools = tools.map(|tools| &*tools.path).unwrap_or_default();
    tools.iter().map(String::as_str).chain([FIXED_COMMAND_PATH]).collect::<Vec<_>>().join(":")
}

/// A host path made visible inside the isolation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mount {
    pub source: PathBuf,
    pub target: String,
    /// The process may change the source.
    pub writable: bool,
    /// Without its source there is no mount: a workspace without it has nothing there to protect.
    pub optional: bool,
}

impl Mount {
    pub fn read_only(source: impl Into<PathBuf>, target: impl Into<String>) -> Mount {
        Mount { source: source.into(), target: target.into(), writable: false, optional: false }
    }

    pub fn writable(source: impl Into<PathBuf>, target: impl Into<String>) -> Mount {
        Mount { writable: true, ..Mount::read_only(source, target) }
    }
}

/// What an isolation is made of. An executable that is None is the image's. The worker is handed them in this JSON form.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Options {
    pub codex_executable: String,
    /// The Bun the isolation mounts read-only for the runner's own scripts, which Codex's commands may read; None is
    /// [`BUN_EXECUTABLE`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bun_executable: Option<String>,
    pub adr_writer_path: PathBuf,
    pub ontology_writer_path: PathBuf,
    /// Where the readiness probe makes its temporary task; None is the system's temporary directory.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub work_root: Option<PathBuf>,
    /// Additional sealed image tools only, never a user home or an operational data directory.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub runtime_read_roots: Vec<String>,
    /// None is [`BWRAP_EXECUTABLE`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bwrap_executable: Option<String>,
    /// None is [`UNSHARE_EXECUTABLE`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unshare_executable: Option<String>,
    /// The mise that installs declared language tools, as the isolation sees it; None is [`MISE_EXECUTABLE`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mise_executable: Option<String>,
    /// The session's language tools directory on the host, outside every workspace, kept between tasks so an installed
    /// version is reused; None is `language-tools` under the work root.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tools_root: Option<PathBuf>,
    /// The model's Codex catalog on the host ([`write_model_catalog`]), mounted read-only for Codex alone; with None
    /// Codex uses its own metadata.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_catalog: Option<PathBuf>,
}

/// The limits and isolation of one hook or check.
#[derive(Default)]
pub struct CommandOptions {
    pub timeout: Duration,
    /// Mounts the workspace read-only.
    pub read_only: bool,
    /// Mounts after the isolation's own.
    pub mounts: Vec<Mount>,
    /// What the command reads from its standard input.
    pub input: String,
    /// Gives the command a network namespace of its own with only a working loopback: a hook reaches its proxy socket,
    /// and a check, probe or preview its own loopback servers. Nothing beyond that loopback is reachable, the session's
    /// loopback included. Without it the namespace is empty and even its loopback is down, for the runner's own tool
    /// processes.
    pub loopback: bool,
    /// The installed language tools the command runs with.
    pub tools: Option<Tools>,
    /// Adds variables to the fixed environment, for the runner's own tool processes; never a credential. Naming a fixed
    /// variable is refused as `invalid_input`.
    pub env: Vec<Variable>,
    /// Mounts the workspace's own dependency cache ([`dependency_cache_of`]) writable, with
    /// [`dependency_cache_environment`], for a workspace hook or a check of the task, or a UI test side; never for a
    /// probe, which runs without installed dependencies.
    pub dependency_cache: bool,
    /// The command's descriptors 3, 4, … in order: only the runner's own browser pipe, never a credential. Every process
    /// the command starts inherits them unless it closes them. These copies are closed on every path; the caller keeps
    /// and closes its own ends.
    pub extra_files: Vec<OwnedFd>,
}

/// The limits and isolation of a one-shot Codex invocation.
#[derive(Default)]
pub struct CodexOptions {
    pub timeout: Duration,
    /// Tells the invocation's quiet time; a stall the conductor step orders stops it.
    pub watch: Option<Watch>,
    /// Mounts the workspace read-only.
    pub read_only: bool,
    /// The host file mounted read-only at [`SCHEMA_PATH`].
    pub schema_path: Option<PathBuf>,
    /// What Codex reads from its standard input.
    pub input: String,
    /// The installed language tools Codex's commands run with, mounted for them; [`Options::codex_configuration`] puts
    /// them on the commands' PATH. Codex itself keeps the fixed PATH, so no tool stands in for its own helpers.
    pub tools: Option<Tools>,
}

/// The limits and output of a long-lived Codex session.
pub struct SessionOptions {
    pub timeout: Duration,
    /// Receives the session's standard output as it arrives.
    pub on_stdout: OnStdout,
    /// The installed language tools Codex's commands run with, as in [`CodexOptions::tools`].
    pub tools: Option<Tools>,
}

/// The task session's isolation as what runs commands in it uses it.
#[async_trait]
pub trait Isolation: Send + Sync {
    /// What the isolation is made of. It names the executables and the directories that belong to the session.
    fn options(&self) -> &Options;

    /// Runs a hook or check inside an empty network namespace (only a loopback with [`CommandOptions::loopback`]). The
    /// added variables are for the command inside; the launcher keeps the fixed process environment.
    async fn command(
        &self,
        ctx: &Ctx,
        workspace: &Path,
        command: &[String],
        options: CommandOptions,
    ) -> Result<ExitResult>;
}

/// The task session's isolation as what runs Codex in it uses it.
#[async_trait]
pub trait CodexIsolation: Isolation {
    /// Runs the Codex CLI once with the given arguments.
    async fn codex(
        &self,
        ctx: &Ctx,
        workspace: &Path,
        args: &[String],
        options: CodexOptions,
    ) -> Result<ExitResult>;

    /// Starts a long-lived Codex process (the app-server) in exactly the isolation of a modifying invocation: the same
    /// mounts, writable workspace, cleared environment and launcher, with the read-only home configuration
    /// [`CODEX_HOME_CONFIGURATION`]. Its input stays open and its output is streamed; its standard error is discarded and
    /// never logged.
    async fn codex_session(
        &self,
        ctx: &Ctx,
        workspace: &Path,
        args: &[String],
        options: SessionOptions,
    ) -> Result<Arc<dyn Session>>;
}

/// The isolation itself.
#[derive(Clone, Debug)]
pub struct Sandbox {
    options: Options,
}

impl Sandbox {
    pub fn new(options: Options) -> Sandbox {
        Sandbox { options }
    }

    /// Runs both real isolation paths, the pinned CLI, its own sandbox and app-server, and the pinned tools; the runtime
    /// is ready for a model's key only then. A failed step is `tool_unavailable` and a [`FailedStep`]; a step whose
    /// process was not confirmed gone is `outcome_unknown`, and its temporary task is kept.
    pub async fn probe(&self, ctx: &Ctx) -> Result<RuntimeProbeReadiness> {
        self.require()?;
        prove(ctx, self).await
    }

    fn bwrap(&self) -> &str {
        self.options.bwrap_executable.as_deref().unwrap_or(BWRAP_EXECUTABLE)
    }

    fn unshare(&self) -> &str {
        self.options.unshare_executable.as_deref().unwrap_or(UNSHARE_EXECUTABLE)
    }

    /// Refuses a host that cannot provide the isolation: not Linux, running as root, or without the launchers.
    fn require(&self) -> Result<()> {
        let able = cfg!(target_os = "linux") && !rustix::process::getuid().is_root();
        if !able || ![self.bwrap(), self.unshare()].iter().all(|launcher| Path::new(launcher).exists()) {
            return Err(RuntimeFailure(RuntimeError::ToolUnavailable).into());
        }
        Ok(())
    }

    /// Where the system's roots and the explicit runtime roots are mounted, each at the same path as on the host.
    fn read_roots(&self) -> Result<Vec<OsString>> {
        let options = &self.options;
        let explicit = [options.bun(), &options.codex_executable];
        let explicit = explicit.into_iter().chain(options.runtime_read_roots.iter().map(String::as_str));
        let roots = SYSTEM_ROOTS.into_iter().map(|root| (root, false)).chain(explicit.map(|root| (root, true)));
        let mut mounted: Vec<OsString> = Vec::new();
        for (root, required) in roots {
            let canonical = match fs::canonicalize(root) {
                Ok(canonical) => canonical.into_os_string(),
                Err(error) if required => {
                    return Err(RuntimeFailure(RuntimeError::ToolUnavailable).caused_by(error));
                }
                Err(_) => continue,
            };
            let linked = canonical != root;
            let inside = Path::new(root).ancestors().skip(1).any(|above| mounted.iter().any(|root| root == above));
            // A link inside a mounted root came with it, and bubblewrap refuses to mount on a link.
            let itself = (!linked || !inside).then(|| root.into());
            for target in itself.into_iter().chain(linked.then_some(canonical)) {
                if !mounted.contains(&target) {
                    mounted.push(target);
                }
            }
        }
        Ok(mounted)
    }

    /// Bubblewrap's arguments: an empty root, the system and explicit runtime roots read-only, fresh `/proc`, `/dev` and
    /// `/tmp`, the given mounts, the fixed environment with the extra variables after it, and the command.
    fn arguments<'a>(
        &self,
        mounts: &[Mount],
        command: impl IntoIterator<Item = &'a String>,
        tools: Option<&Tools>,
        env: &[Variable],
    ) -> Result<Vec<OsString>> {
        self.require()?;
        let path = command_path(tools);
        let fixed = [
            ("PATH", &*path),
            ("LANG", "C.UTF-8"),
            ("HOME", "/tmp/home"),
            ("TMPDIR", "/tmp/task"),
            ("CODEX_HOME", CODEX_STATE_ROOT),
        ];
        // The fixed variables are never replaced: an extra variable only adds to them.
        if env.iter().any(|variable| fixed.iter().any(|(name, _)| variable.name == *name)) {
            return Err(RuntimeFailure(RuntimeError::InvalidInput).into());
        }
        let mut args = Arguments::default();
        args.add(["--unshare-user", "--unshare-pid", "--unshare-ipc", "--unshare-uts"]);
        args.add(["--new-session", "--die-with-parent", "--tmpfs", "/"]);
        for root in self.read_roots()? {
            args.add([OsStr::new("--ro-bind"), &root, &root]);
        }
        args.add(["--proc", "/proc", "--dev", "/dev", "--tmpfs", "/tmp"]);
        args.add(["--dir", "/tmp/home", "--dir", "/tmp/task", "--dir", CODEX_STATE_ROOT]);
        for mount in mounts {
            let source = match fs::canonicalize(&mount.source) {
                Ok(source) => source,
                Err(error) if mount.optional && error.kind() == ErrorKind::NotFound => continue,
                Err(error) => return Err(error).context("resolve a mount source"),
            };
            let flag = if mount.writable { "--bind" } else { "--ro-bind" };
            args.add([OsStr::new(flag), source.as_os_str(), OsStr::new(&mount.target)]);
        }
        args.add(["--clearenv"]);
        let env = env.iter().map(|variable| (&*variable.name, &*variable.value));
        for (name, value) in fixed.into_iter().chain(env) {
            args.add(["--setenv", name, value]);
        }
        args.add(["--chdir", WORKSPACE_ROOT, "--cap-drop", "ALL", "--"]);
        args.add(command);
        Ok(args.0)
    }

    /// The mounts of every process.
    fn mounts(&self, workspace: &Path, read_only: bool, tools: Option<&Tools>) -> Vec<Mount> {
        let git = Mount::read_only(workspace.join(".git"), "/workspace/.git");
        let mut mounts = vec![
            Mount { writable: !read_only, ..Mount::read_only(workspace, WORKSPACE_ROOT) },
            // Repository metadata stays read-only; a probe's copy has none, so its probe cannot tell the candidate from
            // the base by an uncommitted diff.
            Mount { optional: true, ..git },
            Mount::read_only(&self.options.adr_writer_path, "/tools/adr-writer"),
            Mount::read_only(&self.options.ontology_writer_path, "/tools/ontology-writer"),
        ];
        mounts.extend(tools.map(|tools| Mount::read_only(&tools.source, LANGUAGE_TOOLS_ROOT)));
        mounts
    }

    /// Bubblewrap's arguments for a Codex process: the model catalog and `file` are mounted besides what every process
    /// gets, and the tools are not on its own PATH.
    fn codex_arguments(
        &self,
        workspace: &Path,
        read_only: bool,
        tools: Option<&Tools>,
        file: Option<Mount>,
        args: &[String],
    ) -> Result<Vec<OsString>> {
        let mut mounts = self.mounts(workspace, read_only, tools);
        mounts.extend(self.options.model_catalog.as_ref().map(|path| Mount::read_only(path, MODEL_CATALOG_PATH)));
        mounts.extend(file);
        self.arguments(&mounts, [&self.options.codex_executable].into_iter().chain(args), None, &[])
    }
}

#[async_trait]
impl Isolation for Sandbox {
    fn options(&self) -> &Options {
        &self.options
    }

    async fn command(
        &self,
        ctx: &Ctx,
        workspace: &Path,
        command: &[String],
        options: CommandOptions,
    ) -> Result<ExitResult> {
        let mut mounts = self.mounts(workspace, options.read_only, options.tools.as_ref());
        let mut env = Vec::new();
        if options.dependency_cache {
            let cache = dependency_cache_of(workspace);
            private_directory(&cache).context("create the dependency cache")?;
            mounts.push(Mount::writable(cache, DEPENDENCY_CACHE_ROOT));
            env = dependency_cache_environment();
        }
        mounts.extend(options.mounts);
        for variable in options.env {
            set(&mut env, variable);
        }
        let mut args = Arguments::default();
        args.add(["--user", "--map-current-user", "--net", "--fork", "--kill-child=KILL", "--", self.bwrap()]);
        if options.loopback {
            args.add(["--unshare-net"]);
        }
        args.add(self.arguments(&mounts, command, options.tools.as_ref(), &env)?);
        let options = rt_process::Options {
            timeout: options.timeout,
            input: options.input,
            extra_files: options.extra_files,
            ..rt_process::Options::default()
        };
        rt_process::run(ctx, self.unshare(), args.0, options).await
    }
}

#[async_trait]
impl CodexIsolation for Sandbox {
    async fn codex(
        &self,
        ctx: &Ctx,
        workspace: &Path,
        args: &[String],
        options: CodexOptions,
    ) -> Result<ExitResult> {
        let schema = options.schema_path.map(|path| Mount::read_only(path, SCHEMA_PATH));
        let args = self.codex_arguments(workspace, options.read_only, options.tools.as_ref(), schema, args)?;
        let options = rt_process::Options {
            timeout: options.timeout,
            watch: options.watch,
            input: options.input,
            ..rt_process::Options::default()
        };
        rt_process::run(ctx, self.bwrap(), args, options).await
    }

    async fn codex_session(
        &self,
        ctx: &Ctx,
        workspace: &Path,
        args: &[String],
        options: SessionOptions,
    ) -> Result<Arc<dyn Session>> {
        // The task's own directory holds the read-only home configuration and is removed with the task.
        let home = workspace.with_file_name(".codex-home-config.toml");
        write_home_configuration(&home).context("write the Codex home configuration")?;
        let home = Mount::read_only(home, CODEX_HOME_MOUNT);
        let args = self.codex_arguments(workspace, false, options.tools.as_ref(), Some(home), args)?;
        let options = rt_process::Options {
            timeout: options.timeout,
            on_stdout: Some(options.on_stdout),
            discard_stderr: true,
            ..rt_process::Options::default()
        };
        Ok(Arc::new(rt_process::start(ctx, self.bwrap(), args, options)?))
    }
}

/// The arguments of a launcher.
#[derive(Default)]
struct Arguments(Vec<OsString>);

impl Arguments {
    fn add<T: AsRef<OsStr>>(&mut self, words: impl IntoIterator<Item = T>) {
        self.0.extend(words.into_iter().map(|word| word.as_ref().to_owned()));
    }
}

/// Gives the variable its value: in its place when it is there, otherwise as the last.
fn set(env: &mut Vec<Variable>, variable: Variable) {
    match env.iter_mut().find(|other| other.name == variable.name) {
        Some(other) => other.value = variable.value,
        None => env.push(variable),
    }
}

/// Replaces the home configuration an earlier session of the task left.
fn write_home_configuration(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    let mut file = OpenOptions::new().write(true).create_new(true).mode(0o444).open(path)?;
    file.write_all(CODEX_HOME_CONFIGURATION.as_bytes())
}

/// The installation roots of an explicitly supplied Codex executable, for a local native validation: its package root,
/// two levels above the canonical executable.
pub fn codex_installation_roots(executable: &str) -> Result<Vec<String>> {
    let canonical = fs::canonicalize(executable).context("resolve the Codex executable")?;
    let root = canonical.ancestors().nth(2).unwrap_or(Path::new("/"));
    let root = root.to_str().ok_or_else(|| Error::msg("the Codex installation's path is not text"))?;
    Ok(vec![root.to_owned()])
}
