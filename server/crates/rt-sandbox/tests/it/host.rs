//! An isolation that runs commands on the host instead of in bubblewrap: a hook through the real in-sandbox runner and
//! the real egress proxy, everything else as it is.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use async_trait::async_trait;
use base::Result;
use ctx::Ctx;
use rt_process::ExitResult;
use rt_sandbox::hooks::{PROXY_SOCKET, RUNNER};
use rt_sandbox::sandbox::{CommandOptions, Isolation, LANGUAGE_TOOLS_ROOT, Mount, Options, Tools, Variable};

/// The host's Bun, which the repository's development needs.
pub fn bun() -> String {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let bun = std::env::split_paths(&path).map(|directory| directory.join("bun")).find(|bun| bun.is_file());
    bun.expect("the hook runner needs Bun on the PATH").into_os_string().into_string().unwrap()
}

#[derive(Default)]
pub struct Host {
    pub options: Options,
    /// How mise's resolution ends instead of being run.
    pub bin_paths: Option<ExitResult>,
    calls: Mutex<Vec<Call>>,
}

/// One command that was run.
#[derive(Clone, Debug)]
pub struct Call {
    pub workspace: PathBuf,
    pub command: Vec<String>,
    pub timeout: Duration,
    pub loopback: bool,
    pub mounts: Vec<Mount>,
    pub tools: Option<Tools>,
    pub env: Vec<Variable>,
}

impl Call {
    pub fn is_runner(&self) -> bool {
        self.command.get(4).is_some_and(|script| script == RUNNER)
    }

    /// The source of the mount at a target.
    pub fn mounted(&self, target: &str) -> Option<&Path> {
        self.mounts.iter().find(|mount| mount.target == target).map(|mount| &*mount.source)
    }
}

impl Host {
    pub fn new(options: Options) -> Host {
        Host { options: Options { bun_executable: Some(bun()), ..options }, ..Host::default() }
    }

    pub fn calls(&self) -> Vec<Call> {
        self.calls.lock().unwrap().clone()
    }
}

#[async_trait]
impl Isolation for Host {
    fn options(&self) -> &Options {
        &self.options
    }

    /// What the isolation maps is mapped here too: the proxy's socket to the one on the host, and the tools' place to
    /// their host directory, in mise's data directory and on the command's PATH.
    async fn command(
        &self,
        ctx: &Ctx,
        workspace: &Path,
        command: &[String],
        options: CommandOptions,
    ) -> Result<ExitResult> {
        let call = Call {
            workspace: workspace.to_owned(),
            command: command.to_owned(),
            timeout: options.timeout,
            loopback: options.loopback,
            mounts: options.mounts,
            tools: options.tools,
            env: options.env,
        };
        self.calls.lock().unwrap().push(call.clone());
        if let Some(resolved) = self.bin_paths.as_ref().filter(|_| !call.is_runner()) {
            return Ok(resolved.clone());
        }
        let tools = |place: &str, source: &Path| place.replace(LANGUAGE_TOOLS_ROOT, source.to_str().unwrap());
        let mut path: Vec<_> =
            call.tools.iter().flat_map(|own| own.path.iter().map(|at| tools(at, &own.source))).collect();
        path.push(std::env::var("PATH").unwrap());
        let mut env = BTreeMap::from([("PATH".to_owned(), path.join(":"))]);
        for Variable { name, value } in &call.env {
            let value = call.mounted(LANGUAGE_TOOLS_ROOT).map_or(value.clone(), |source| tools(value, source));
            env.insert(name.clone(), value);
        }
        let mut command = call.command.clone();
        if call.is_runner() {
            let socket = command.iter_mut().find(|word| *word == PROXY_SOCKET).unwrap();
            *socket = call.mounted(PROXY_SOCKET).unwrap().to_str().unwrap().to_owned();
        }
        let options = rt_process::Options {
            dir: Some(call.workspace),
            timeout: call.timeout,
            env,
            ..rt_process::Options::default()
        };
        rt_process::run(ctx, &command[0], &command[1..], options).await
    }
}

/// An isolation whose process end is never confirmed.
pub struct Unconfirmed(pub Options);

#[async_trait]
impl Isolation for Unconfirmed {
    fn options(&self) -> &Options {
        &self.0
    }

    async fn command(&self, _: &Ctx, _: &Path, _: &[String], _: CommandOptions) -> Result<ExitResult> {
        Ok(ExitResult { timed_out: true, ..ExitResult::default() })
    }
}
