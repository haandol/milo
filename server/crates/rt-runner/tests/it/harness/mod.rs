//! Runners over the tests' own isolation, and the work they carry.
//!
//! [`Setup`] makes a [`Harness`]: the real runner over a [`Host`], whose commands run on this machine and whose Codex the
//! test answers. [`Harness::follow`] is the usual way: the model's invocations, turns and one-shot ones alike, follow the
//! test's actions in order, [`Host::asked`] has what each was asked, and [`Host::events`] tells them and every command by
//! its part in the work. A test that needs more sets the host's handlers itself.
//!
//! `work` has the fixture inputs and answers, `phases` the ledger whose build is planned and evaluated, `ui` that
//! ledger's application with a stand-in browser on each side, and `network` what hooks reach through their proxy.

pub mod app_server;
pub mod host;
pub mod json;
pub mod network;
pub mod phases;
pub mod ui;
pub mod work;

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use base::err;
use cruntime::{
    CODEX_VERSION, Kind, RuntimeError, RuntimeInput, RuntimeProbeReadiness, RuntimeWorkInput, RuntimeWorkResult,
    TOOL_VERSION,
};
use ctx::Ctx;
use rt_egress::Network;
use rt_process::watch::Watch;
use rt_process::{ExitResult, RuntimeFailure};
use rt_runner::{Hooks, Options, PREVIEW_OUTPUT, RoundResult, Runner};
use rt_sandbox::sandbox;
use serde_json::Value;
use tempfile::TempDir;

use app_server::{Reply, Turn};
use host::{Command, Host};
use json::plain;
use work::one_shot;

pub const GATEWAY: &str = "http://127.0.0.1:1/v1";
pub const MODEL: &str = "fixture-model";

/// The stand-in for mise, which "installs" what it is asked for.
pub const MISE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/testdata/mise");

/// This machine's Bun, which the in-sandbox hook runner runs with.
static BUN: LazyLock<String> = LazyLock::new(|| {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let bun = std::env::split_paths(&path).map(|directory| directory.join("bun")).find(|bun| bun.is_file());
    bun.expect("the runner's tests need Bun on the PATH").into_os_string().into_string().unwrap()
});

/// A clock the test sets, in milliseconds.
#[derive(Clone, Default)]
pub struct Clock(Arc<Mutex<f64>>);

impl Clock {
    pub fn set(&self, time: f64) {
        *self.0.lock().unwrap() = time;
    }

    fn now(&self) -> f64 {
        *self.0.lock().unwrap()
    }
}

/// What a harness is made with.
#[derive(Default)]
pub struct Setup {
    /// The session storage of the runner.
    pub workspace_cache: Option<PathBuf>,
    /// The network behind the hooks' egress proxy.
    pub network: Option<Arc<dyn Network>>,
    pub verification_check_timeout: Option<Duration>,
    /// Replaces the runner's own clock.
    pub clock: Option<Clock>,
}

/// A runner with a work root of its own.
pub struct Harness {
    /// Where the runner makes its task roots.
    pub root: TempDir,
    pub host: Arc<Host>,
    pub runner: Runner,
    pub watch: Watch,
    /// How many rounds told that they started.
    pub started: Arc<AtomicUsize>,
    _validator: TempDir,
}

/// A new directory by its real and short path: the path of the proxy's socket in it must fit a Unix socket's address.
pub fn directory() -> TempDir {
    let temporary = Path::new("/tmp").canonicalize().unwrap();
    tempfile::Builder::new().prefix("milo-").tempdir_in(temporary).unwrap()
}

/// Every file below a directory but Git's own, in order.
pub fn files(directory: &Path) -> Vec<String> {
    let mut files = Vec::new();
    for entry in directory.read_dir().unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name().into_string().unwrap();
        if entry.file_type().unwrap().is_dir() {
            let below = if name == ".git" { Vec::new() } else { self::files(&entry.path()) };
            files.extend(below.into_iter().map(|file| format!("{name}/{file}")));
        } else {
            files.push(name);
        }
    }
    files.sort();
    files
}

impl Setup {
    pub fn build(self) -> Harness {
        let (root, assets) = (directory(), directory());
        let validator = assets.path().join("ontology-check.mjs");
        std::fs::write(&validator, "console.log('{\"valid\":true}')\n").unwrap();
        let host = Host::new(sandbox::Options {
            bun_executable: Some(BUN.clone()),
            adr_writer_path: root.path().into(),
            ontology_writer_path: root.path().into(),
            work_root: Some(root.path().into()),
            mise_executable: Some(MISE.to_owned()),
            ..sandbox::Options::default()
        });
        let options = Options {
            isolation: host.clone(),
            readiness: RuntimeProbeReadiness {
                runtime: true,
                codex: Some(CODEX_VERSION.to_owned()),
                adr_writer: Some(TOOL_VERSION.to_owned()),
                ontology_writer: Some(TOOL_VERSION.to_owned()),
                ..RuntimeProbeReadiness::default()
            },
            model: MODEL.to_owned(),
            gateway_url: GATEWAY.to_owned(),
            network: self.network,
            workspace_cache: self.workspace_cache,
            verification_check_timeout: self.verification_check_timeout,
            ontology_validator: Some(validator),
        };
        let runner = match self.clock {
            Some(clock) => Runner::with_clock(options, move || clock.now()),
            None => Runner::new(options),
        };
        Harness { root, host, runner, watch: Watch::default(), started: Arc::default(), _validator: assets }
    }
}

impl Harness {
    /// Carries a round with the harness's watch and notes its start.
    pub async fn run(&self, ctx: &Ctx, input: &RuntimeInput) -> Result<RoundResult, RuntimeFailure> {
        let started = self.started.clone();
        let hooks = Hooks {
            started: Some(Box::new(move |_| _ = started.fetch_add(1, Ordering::Relaxed))),
            watch: Some(self.watch.clone()),
            ..Hooks::default()
        };
        let result = self.runner.run(ctx, input, hooks).await;
        self.host.raise();
        result
    }

    /// Carries a round of work that must end with a result.
    pub async fn perform(&self, work: &RuntimeWorkInput) -> RuntimeWorkResult {
        self.perform_in(&Ctx::background(), work).await
    }

    pub async fn perform_in(&self, ctx: &Ctx, work: &RuntimeWorkInput) -> RuntimeWorkResult {
        let result = self.run(ctx, &perform(work)).await;
        assert_eq!(self.left(), Vec::<String>::new(), "the round left its task root");
        match result {
            Ok(RoundResult::Work(result)) => {
                let written = jsjson::encode(&result).unwrap();
                if let Err(error) = cruntime::validate("runtimeWorkResult", written.as_bytes()) {
                    panic!("the work result breaks the contract: {error}\n{written}");
                }
                result
            }
            other => panic!("the round has no work result: {other:?}"),
        }
    }

    /// What the rounds left in the work root, apart from the language tools, which later rounds use again.
    pub fn left(&self) -> Vec<String> {
        let entries = self.root.path().read_dir().unwrap();
        let names = entries.map(|entry| entry.unwrap().file_name().into_string().unwrap());
        names.filter(|name| name != "language-tools").collect()
    }

    /// Carries a round of work that must fail, and answers the failure's code.
    pub async fn fail(&self, work: &RuntimeWorkInput) -> RuntimeError {
        match self.run(&Ctx::background(), &perform(work)).await {
            Err(RuntimeFailure(code)) => code,
            Ok(result) => panic!("the round succeeded: {}", plain(&result)),
        }
    }
}

pub fn perform(work: &RuntimeWorkInput) -> RuntimeInput {
    RuntimeInput { work: Some(work.clone()), ..RuntimeInput::new(Kind::Perform) }
}

/// The value an option of a Codex configuration sets, with its key.
pub fn setting<'a>(args: &'a [String], key: &str) -> Option<&'a str> {
    let settings = args.windows(2).filter(|pair| pair[0] == "-c").map(|pair| &*pair[1]);
    settings.into_iter().find(|setting| setting.split_once('=').is_some_and(|(name, _)| name == key))
}

/// How a model's invocation ends.
pub enum Answer {
    /// The final answer.
    Json(Value),
    /// The process's own end. Only a one-shot invocation has one; a turn fails.
    Ended(ExitResult),
}

impl From<Value> for Answer {
    fn from(answer: Value) -> Answer {
        Answer::Json(answer)
    }
}

impl From<ExitResult> for Answer {
    fn from(exit: ExitResult) -> Answer {
        Answer::Ended(exit)
    }
}

/// What a model does in one invocation.
pub type Action = Box<dyn FnOnce(&Turn) -> Answer + Send>;

pub fn action<A: Into<Answer>>(act: impl FnOnce(&Turn) -> A + Send + 'static) -> Action {
    Box::new(|turn| act(turn).into())
}

impl Harness {
    /// A harness whose models follow the actions on this work. Each invocation uses 3 input and 5 output tokens.
    pub fn follow(self, work: &RuntimeWorkInput, actions: impl IntoIterator<Item = Action>) -> Harness {
        let actions = Arc::new(Mutex::new(VecDeque::from_iter(actions)));
        let next = actions.clone();
        self.host.on_turn(move |host, turn| {
            let answer = act(&host, &next, &turn);
            async move {
                match answer? {
                    Answer::Json(answer) => {
                        Ok(Reply { answer, usage: Some((3, 5)), reasoning: Some("private-reasoning-marker") })
                    }
                    Answer::Ended(_) => Err(err!("the turn failed")),
                }
            }
        });
        self.host.on_codex(move |host, _, call| {
            let answer =
                act(&host, &actions, &Turn { workspace: call.workspace, text: call.input, schema: call.schema });
            async move {
                Ok(match answer? {
                    Answer::Json(answer) => one_shot(&answer, 3, 5),
                    Answer::Ended(exit) => exit,
                })
            }
        });
        self.observe(work)
    }

    /// Notes each command by its part in the work.
    pub fn observe(self, work: &RuntimeWorkInput) -> Harness {
        let work = work.clone();
        self.host.on_command(move |host, ctx, command, files| {
            host.event(part(&command, &work));
            async move { host.run(&ctx, command, files).await }
        });
        self
    }
}

fn act(host: &Host, actions: &Mutex<VecDeque<Action>>, turn: &Turn) -> base::Result<Answer> {
    host.ask(turn);
    let action = actions.lock().unwrap().pop_front();
    host.event(if action.is_some() { "model" } else { "model without an action" });
    action.map(|act| act(turn)).ok_or_else(|| err!("the test has no action for the invocation"))
}

/// `hook:` and `check:` with the name of what the profile or the factory definition to verify declares, `install` and
/// `bin-paths` of the language tools, `ontology-validator`, `preview`, or `command`.
fn part(command: &Command, work: &RuntimeWorkInput) -> String {
    let (profile, verified) = (&work.run.profile, &work.factory_verification);
    let hooks = profile.factory.as_ref().and_then(|factory| factory.hooks.as_ref());
    if let Some(script) = command.hook() {
        if script.starts_with(&format!("exec '{MISE}' 'install'")) {
            return "install".to_owned();
        }
        let named = hooks.into_iter().flat_map(|hooks| {
            [
                ("afterCreate", &hooks.after_create),
                ("beforeRun", &hooks.before_run),
                ("afterRun", &hooks.after_run),
                ("beforeRemove", &hooks.before_remove),
            ]
        });
        let named = named.chain(verified.iter().map(|definition| ("afterCreate", &definition.after_create)));
        let hook = named.into_iter().find(|(_, declared)| declared.as_deref() == Some(script));
        return format!("hook:{}", hook.map_or("undeclared", |(name, _)| name));
    }
    let mut checks = profile.checks.iter().chain(verified.iter().flat_map(|definition| &definition.checks));
    match checks.find(|check| check.command == command.argv) {
        Some(check) => format!("check:{}", check.name),
        None if command.argv[0] == MISE => "bin-paths".to_owned(),
        None if command.mounted(PREVIEW_OUTPUT).is_some() => "preview".to_owned(),
        None if is_validator(&command.argv) => "ontology-validator".to_owned(),
        None => "command".to_owned(),
    }
}

/// Whether a command runs the runner's own check of an ontology, by a Bun that reads neither the repository's `.env` nor its
/// configuration.
fn is_validator(argv: &[String]) -> bool {
    let argv: Vec<&str> = argv.iter().map(String::as_str).collect();
    matches!(argv[..], [_, "--no-env-file", "--config=/dev/null", script] if script.ends_with("/ontology-check.mjs"))
}
