//! The isolation of the tests' runners. Its Codex is the test's own; its commands run on the host instead of in
//! bubblewrap, a hook through the real in-sandbox runner and the real egress proxy.

use std::any::Any;
use std::collections::BTreeMap;
use std::future::Future;
use std::os::fd::OwnedFd;
use std::panic::{AssertUnwindSafe, resume_unwind};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use async_trait::async_trait;
use base::{Result, err};
use ctx::Ctx;
use futures::future::{BoxFuture, FutureExt};
use rt_codex::appserver::Session;
use rt_process::watch::Watch;
use rt_process::{ExitResult, OnStdout};
use rt_sandbox::hooks::RUNNER;
use rt_sandbox::sandbox::{
    CodexIsolation, CodexOptions, CommandOptions, Isolation, LANGUAGE_TOOLS_ROOT, Mount, Options, SessionOptions,
    Tools, Variable,
};
use serde_json::Value;

use super::app_server::{Reply, Turn, open};

/// One one-shot Codex invocation.
#[derive(Clone)]
pub struct CodexCall {
    pub workspace: PathBuf,
    pub args: Vec<String>,
    /// The prompt.
    pub input: String,
    pub timeout: Duration,
    pub read_only: bool,
    /// The JSON Schema of the answer.
    pub schema: Value,
    pub tools: Option<Tools>,
    pub watch: Option<Watch>,
}

/// One app-server session.
#[derive(Clone)]
pub struct SessionCall {
    pub workspace: PathBuf,
    pub args: Vec<String>,
    pub timeout: Duration,
    pub tools: Option<Tools>,
}

/// One command.
#[derive(Clone)]
pub struct Command {
    pub workspace: PathBuf,
    pub argv: Vec<String>,
    pub timeout: Duration,
    pub loopback: bool,
    pub mounts: Vec<Mount>,
    pub tools: Option<Tools>,
    pub env: Vec<Variable>,
    pub input: String,
    pub dependency_cache: bool,
}

impl Command {
    /// The script of a hook or a tool installation; None for any other command.
    pub fn hook(&self) -> Option<&str> {
        self.argv.get(4).filter(|script| *script == RUNNER).map(|_| &*self.argv[6])
    }

    /// The source of the mount at a target.
    pub fn mounted(&self, target: &str) -> Option<&Path> {
        self.mounts.iter().find(|mount| mount.target == target).map(|mount| &*mount.source)
    }
}

type Handler<T> = Arc<dyn Fn(Arc<Host>, Ctx, T) -> BoxFuture<'static, Result<ExitResult>> + Send + Sync>;
type Opener = Arc<
    dyn Fn(Arc<Host>, Ctx, SessionCall, OnStdout) -> BoxFuture<'static, Result<Arc<dyn Session>>> + Send + Sync,
>;

/// What the runner's processes run in. Each kind of process is answered by the handler the test set last.
pub struct Host {
    me: Weak<Host>,
    options: Options,
    on_codex: Mutex<Handler<CodexCall>>,
    on_session: Mutex<Opener>,
    on_command: Mutex<Handler<(Command, Vec<OwnedFd>)>>,
    codex_calls: Mutex<Vec<CodexCall>>,
    sessions: Mutex<Vec<SessionCall>>,
    commands: Mutex<Vec<Command>>,
    asked: Mutex<Vec<Turn>>,
    events: Mutex<Vec<String>>,
    /// The assertion that failed in an answer to a turn.
    panic: Mutex<Option<Box<dyn Any + Send>>>,
}

impl Host {
    /// A host that expects no Codex and runs every command.
    pub fn new(options: Options) -> Arc<Host> {
        Arc::new_cyclic(|me| Host {
            me: me.clone(),
            options,
            on_codex: Mutex::new(Arc::new(|_, _, _| {
                Box::pin(async { Err(err!("no one-shot invocation is expected")) })
            })),
            on_session: Mutex::new(Arc::new(|_, _, _, _| Box::pin(async { Err(err!("no session is expected")) }))),
            on_command: Mutex::new(Arc::new(|host, ctx, (command, files)| {
                Box::pin(async move { host.run(&ctx, command, files).await })
            })),
            codex_calls: Mutex::default(),
            sessions: Mutex::default(),
            commands: Mutex::default(),
            asked: Mutex::default(),
            events: Mutex::default(),
            panic: Mutex::default(),
        })
    }

    /// Answers one-shot invocations.
    pub fn on_codex<R>(&self, handle: impl Fn(Arc<Host>, Ctx, CodexCall) -> R + Send + Sync + 'static)
    where
        R: Future<Output = Result<ExitResult>> + Send + 'static,
    {
        *self.on_codex.lock().unwrap() = Arc::new(move |host, ctx, call| Box::pin(handle(host, ctx, call)));
    }

    /// Starts sessions.
    pub fn on_session<R>(&self, handle: impl Fn(Arc<Host>, Ctx, SessionCall, OnStdout) -> R + Send + Sync + 'static)
    where
        R: Future<Output = Result<Arc<dyn Session>>> + Send + 'static,
    {
        *self.on_session.lock().unwrap() =
            Arc::new(move |host, ctx, call, on_stdout| Box::pin(handle(host, ctx, call, on_stdout)));
    }

    /// Answers each turn of the sessions, which are in-process app-servers. An error fails the turn.
    pub fn on_turn<R>(&self, answer: impl Fn(Arc<Host>, Turn) -> R + Send + Sync + 'static)
    where
        R: Future<Output = Result<Reply>> + Send + 'static,
    {
        let answer = Arc::new(answer);
        self.on_session(move |host, ctx, call, on_stdout| {
            let answer = answer.clone();
            let answer = move |turn| {
                let (host, answer) = (host.clone(), answer.clone());
                Box::pin(async move {
                    // The turn runs in a task of its own; the test fails when the round ends.
                    let answered = async { answer(host.clone(), turn).await };
                    AssertUnwindSafe(answered).catch_unwind().await.unwrap_or_else(|panic| {
                        *host.panic.lock().unwrap() = Some(panic);
                        Err(err!("the test's answer to the turn failed"))
                    })
                }) as BoxFuture<'static, _>
            };
            let session = open(ctx, call, on_stdout, Box::new(answer));
            async { Ok(session) }
        });
    }

    /// Answers commands, with the descriptors a command is started with. [`Host::run`] is what it does without a
    /// handler.
    pub fn on_command<R>(&self, handle: impl Fn(Arc<Host>, Ctx, Command, Vec<OwnedFd>) -> R + Send + Sync + 'static)
    where
        R: Future<Output = Result<ExitResult>> + Send + 'static,
    {
        *self.on_command.lock().unwrap() =
            Arc::new(move |host, ctx, (command, files)| Box::pin(handle(host, ctx, command, files)));
    }

    /// What answers commands now, for a handler that takes some of them itself.
    pub fn command_handler(&self) -> Handler<(Command, Vec<OwnedFd>)> {
        self.on_command.lock().unwrap().clone()
    }

    pub fn codex_calls(&self) -> Vec<CodexCall> {
        self.codex_calls.lock().unwrap().clone()
    }

    pub fn sessions(&self) -> Vec<SessionCall> {
        self.sessions.lock().unwrap().clone()
    }

    /// Every command the runner ran, in order.
    pub fn commands(&self) -> Vec<Command> {
        self.commands.lock().unwrap().clone()
    }

    /// Notes what a model was asked, for a handler that answers turns and one-shot invocations alike.
    pub fn ask(&self, turn: &Turn) {
        self.asked.lock().unwrap().push(turn.clone());
    }

    /// The turns and one-shot invocations noted with [`Host::ask`], in order.
    pub fn asked(&self) -> Vec<Turn> {
        self.asked.lock().unwrap().clone()
    }

    /// Notes something in the order of the round.
    pub fn event(&self, event: impl Into<String>) {
        self.events.lock().unwrap().push(event.into());
    }

    pub fn events(&self) -> Vec<String> {
        self.events.lock().unwrap().clone()
    }

    /// Fails the test with the assertion that failed in an answer to a turn, if one did.
    pub fn raise(&self) {
        if let Some(panic) = self.panic.lock().unwrap().take() {
            resume_unwind(panic);
        }
    }

    /// Runs a command on the host. What the isolation maps is mapped here too: a mounted file the command names, such as
    /// the proxy's socket, and the tools' place, in mise's data directory and on the command's PATH.
    pub async fn run(&self, ctx: &Ctx, command: Command, extra_files: Vec<OwnedFd>) -> Result<ExitResult> {
        let tools = |place: &str, source: &Path| place.replace(LANGUAGE_TOOLS_ROOT, source.to_str().unwrap());
        let own = command.tools.iter().flat_map(|own| own.path.iter().map(|at| tools(at, &own.source)));
        let path: Vec<_> = own.chain([std::env::var("PATH").unwrap()]).collect();
        let mut env = BTreeMap::from([("PATH".to_owned(), path.join(":"))]);
        for Variable { name, value } in &command.env {
            let value = command.mounted(LANGUAGE_TOOLS_ROOT).map_or(value.clone(), |source| tools(value, source));
            env.insert(name.clone(), value);
        }
        let named =
            |word: &String| command.mounted(word).map_or(word.clone(), |file| file.to_str().unwrap().to_owned());
        let argv: Vec<_> = command.argv.iter().map(named).collect();
        let options = rt_process::Options {
            dir: Some(command.workspace),
            timeout: command.timeout,
            env,
            extra_files,
            ..rt_process::Options::default()
        };
        rt_process::run(ctx, &argv[0], &argv[1..], options).await
    }

    fn me(&self) -> Arc<Host> {
        self.me.upgrade().expect("the host is called through its Arc")
    }
}

#[async_trait]
impl Isolation for Host {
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
        let command = Command {
            workspace: workspace.to_owned(),
            argv: command.to_owned(),
            timeout: options.timeout,
            loopback: options.loopback,
            mounts: options.mounts,
            tools: options.tools,
            env: options.env,
            input: options.input,
            dependency_cache: options.dependency_cache,
        };
        self.commands.lock().unwrap().push(command.clone());
        self.command_handler()(self.me(), ctx.clone(), (command, options.extra_files)).await
    }
}

#[async_trait]
impl CodexIsolation for Host {
    async fn codex(
        &self,
        ctx: &Ctx,
        workspace: &Path,
        args: &[String],
        options: CodexOptions,
    ) -> Result<ExitResult> {
        let schema = options.schema_path.map(|path| std::fs::read(path).unwrap());
        let call = CodexCall {
            workspace: workspace.to_owned(),
            args: args.to_owned(),
            input: options.input,
            timeout: options.timeout,
            read_only: options.read_only,
            schema: schema.map_or(Value::Null, |schema| serde_json::from_slice(&schema).unwrap()),
            tools: options.tools,
            watch: options.watch,
        };
        self.codex_calls.lock().unwrap().push(call.clone());
        let handle = self.on_codex.lock().unwrap().clone();
        handle(self.me(), ctx.clone(), call).await
    }

    async fn codex_session(
        &self,
        ctx: &Ctx,
        workspace: &Path,
        args: &[String],
        options: SessionOptions,
    ) -> Result<Arc<dyn Session>> {
        let call = SessionCall {
            workspace: workspace.to_owned(),
            args: args.to_owned(),
            timeout: options.timeout,
            tools: options.tools,
        };
        self.sessions.lock().unwrap().push(call.clone());
        let handle = self.on_session.lock().unwrap().clone();
        handle(self.me(), ctx.clone(), call, options.on_stdout).await
    }
}
