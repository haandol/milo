//! The readiness probe over an isolation whose steps answer as ready unless a test replaces them; the real namespace
//! checks run in the native gate.

use std::future::pending;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use base::{Result, err};
use cruntime::{
    CODEX_VERSION, ProbeFailure, ProbeFailureStage as Stage, RuntimeError, RuntimeProbeReadiness, TOOL_VERSION,
};
use ctx::Ctx;
use jsjson::{Value, obj};
use rt_codex::appserver::Session;
use rt_process::{ExitResult, OnStdout, Pid};
use rt_sandbox::sandbox::{
    CodexIsolation, CodexModel, CodexOptions, CommandOptions, FailedStep, Isolation, Options, Sandbox,
    SessionOptions, prove,
};
use tokio::sync::{mpsc, watch};
use tokio::time::{Instant, sleep};

use crate::{SECOND, assert_code, below, directory, entries, executable, strings};

type Start = Box<dyn Fn(&Ctx, SessionOptions) -> Result<Arc<dyn Session>> + Send + Sync>;

struct Double {
    options: Options,
    /// How each command ends, apart from the next.
    command: ExitResult,
    /// How the check of the ontology-writer's library ends, which alone runs read-only.
    library: ExitResult,
    /// How long the CLI takes to report its version.
    version_delay: Duration,
    start: Start,
    commands: Mutex<Vec<(Vec<String>, CommandOptions)>>,
    invocations: Mutex<Vec<(Vec<String>, CodexOptions)>>,
    sessions: Mutex<Vec<(Vec<String>, Duration)>>,
}

fn completed(stdout: &str) -> ExitResult {
    ExitResult { code: Some(0), stdout: stdout.to_owned(), terminated: true, ..ExitResult::default() }
}

impl Double {
    fn new(work_root: &Path, adr_writer: PathBuf, ontology_writer: PathBuf) -> Double {
        Double {
            options: Options {
                adr_writer_path: adr_writer,
                ontology_writer_path: ontology_writer,
                work_root: Some(work_root.to_owned()),
                ..Options::default()
            },
            command: completed("milo-sandbox-ok"),
            library: completed(""),
            version_delay: Duration::ZERO,
            start: Box::new(|_, options| Ok(AppServer::start(options.on_stdout))),
            commands: Mutex::default(),
            invocations: Mutex::default(),
            sessions: Mutex::default(),
        }
    }

    /// One whose tools are the pinned ones, in a work root of its own.
    fn ready(root: &Path) -> Double {
        let tools = root.join("tools");
        install(&tools, &["adr-import", "adr-new", "ontology-build"], Some(TOOL_VERSION));
        Double::new(&below(root, "work"), tools.clone(), tools)
    }

    async fn failure(&self) -> ProbeFailure {
        let error = prove(&Ctx::background(), self).await.expect_err("the probe passed");
        assert_code(&error, RuntimeError::ToolUnavailable);
        // Its text is the code, whatever the process wrote.
        assert_eq!(error.to_string(), "tool_unavailable");
        error.find::<FailedStep>().expect("the failed step is named").0.clone()
    }
}

#[async_trait]
impl Isolation for Double {
    fn options(&self) -> &Options {
        &self.options
    }

    async fn command(&self, _: &Ctx, _: &Path, command: &[String], options: CommandOptions) -> Result<ExitResult> {
        let ended = if options.read_only { &self.library } else { &self.command };
        self.commands.lock().unwrap().push((command.to_owned(), options));
        Ok(ended.clone())
    }
}

#[async_trait]
impl CodexIsolation for Double {
    async fn codex(&self, _: &Ctx, _: &Path, args: &[String], options: CodexOptions) -> Result<ExitResult> {
        let version = args[0] == "--version";
        self.invocations.lock().unwrap().push((args.to_owned(), options));
        if version {
            sleep(self.version_delay).await;
            return Ok(completed(&format!("{CODEX_VERSION}\n")));
        }
        Ok(completed("milo-sandbox-ok"))
    }

    async fn codex_session(
        &self,
        ctx: &Ctx,
        _: &Path,
        args: &[String],
        options: SessionOptions,
    ) -> Result<Arc<dyn Session>> {
        self.sessions.lock().unwrap().push((args.to_owned(), options.timeout));
        (self.start)(ctx, options)
    }
}

/// A stand-in for the pinned `codex app-server` that answers the handshake and ends with its input.
struct AppServer {
    input: mpsc::UnboundedSender<String>,
    ended: watch::Sender<bool>,
}

impl AppServer {
    fn start(mut on_stdout: OnStdout) -> Arc<dyn Session> {
        let (input, mut messages) = mpsc::unbounded_channel::<String>();
        tokio::spawn(async move {
            while let Some(message) = messages.recv().await {
                let message = jsjson::parse(&message).unwrap();
                let result = match &*message.member("method").as_js().unwrap().lossy() {
                    "initialize" => obj! { "userAgent" => "stub" },
                    "thread/start" => obj! { "thread" => obj! { "id" => "thread-1" } },
                    _ => continue,
                };
                let answer = Value::from(obj! { "id" => message.member("id"), "result" => result });
                on_stdout(format!("{}\n", answer.to_json()).as_bytes());
            }
            pending::<()>().await;
        });
        Arc::new(AppServer { input, ended: watch::Sender::new(false) })
    }
}

#[async_trait]
impl Session for AppServer {
    fn pid(&self) -> Option<Pid> {
        None
    }

    fn write(&self, data: String) -> bool {
        self.input.send(data).is_ok()
    }

    fn end(&self) {
        self.ended.send_replace(true);
    }

    fn stop(&self) {
        self.ended.send_replace(true);
    }

    async fn wait(&self) -> ExitResult {
        self.ended.subscribe().wait_for(|ended| *ended).await.unwrap();
        completed("")
    }
}

/// Writes a plugin with these skills and a manifest of the version.
fn install(path: &Path, skills: &[&str], version: Option<&str>) {
    for skill in skills {
        std::fs::write(below(path, &format!("skills/{skill}")).join("SKILL.md"), "fixture skill").unwrap();
    }
    let manifest = version.map(|version| obj! { "version" => version }).unwrap_or_default();
    std::fs::write(below(path, ".codex-plugin").join("plugin.json"), Value::from(manifest).to_json()).unwrap();
}

#[tokio::test(start_paused = true)]
async fn a_cold_cli_that_reports_its_version_late_is_waited_for() {
    let root = directory();
    let double = Double { version_delay: 12 * SECOND, ..Double::ready(root.path()) };
    let started = Instant::now();
    let readiness = prove(&Ctx::background().with_timeout(60 * SECOND), &double).await.unwrap();
    assert!(started.elapsed() >= 12 * SECOND);
    let version = Some(TOOL_VERSION.to_owned());
    let want = RuntimeProbeReadiness {
        runtime: true,
        codex: Some(CODEX_VERSION.to_owned()),
        adr_writer: version.clone(),
        ontology_writer: version,
        model_configured: false,
    };
    assert_eq!(readiness, want);
    // It leaves nothing in its work root.
    assert_eq!(entries(&root.path().join("work")), Vec::<String>::new());
}

#[tokio::test]
async fn the_probe_runs_the_scripts_of_the_isolation_contract() {
    let root = directory();
    let double = Double::ready(root.path());
    prove(&Ctx::background(), &double).await.unwrap();
    let bun = |args: &[&str]| double.options.bun_command(args);
    let configuration = double.options.codex_configuration(false, CodexModel::PROBE, None);

    // The isolation check runs in the network the checks run in, a loopback of its own; the library check with no
    // cache, tools or loopback.
    let commands = double.commands.into_inner().unwrap();
    let [(check, check_options), (library, library_options)] = &commands[..] else { panic!("{}", commands.len()) };
    for (options, timeout, read_only) in [(check_options, 15, false), (library_options, 10, true)] {
        assert_eq!((options.timeout, options.read_only), (timeout * SECOND, read_only));
        assert_eq!(options.loopback, !read_only);
        assert!(options.mounts.is_empty() && options.env.is_empty() && options.extra_files.is_empty());
        assert!(options.tools.is_none() && !options.dependency_cache && options.input.is_empty());
    }
    let script = check.last().unwrap();
    assert_eq!(*check, bun(&["-e", script]));
    let begins = "const fs=require('node:fs');const net=require('node:net');\nif(fs.existsSync(\"";
    assert!(script.starts_with(begins), "{script}");
    for part in [
        r#"/private")||fs.existsSync('/run/milo/schema.json')||fs.existsSync("/codex-state/config.toml"))process.exit(11);"#,
        r"for(const key of Object.keys(process.env))if(/^(AWS_|OPENAI_|CODEX_API_|MILO_)/.test(key))process.exit(12);",
        r"if(!/^CapEff:\s+0+$/m.test(status)||!/^NoNewPrivs:\s+1$/m.test(status))process.exit(13);",
        r"if(fs.readdirSync('/proc').filter(x=>/^\d+$/.test(x)).length>12)process.exit(14);",
        r"try{fs.writeFileSync('/workspace/.git/config','bad');process.exit(15)}catch{}",
        // The command path also proves its network: only loopback addresses, and a server of its own answers there.
        r"if(!addresses.some(a=>a.address==='127.0.0.1')||addresses.some(a=>!a.internal))process.exit(18);",
        r"server.listen(0,'127.0.0.1',",
        r"if(got!=='own')process.exit(19);",
        r"connection.on('connect',()=>process.exit(16));",
    ] {
        assert!(script.contains(part), "the script lacks {part}");
    }
    // The session's loopback is looked at last, once the namespace's own works.
    let own = script.find("const addresses=").unwrap();
    let session = script.find("const connection=net.connect(").unwrap();
    assert!(own < session);
    let library_check = r#"const m=await import("/tools/ontology-writer/scripts/ontology-lib.mjs");if(typeof m.validateModel!=="function")process.exit(1)"#;
    assert_eq!(*library, bun(&["-e", library_check]));

    // The version runs read-only, and the CLI's own sandbox with the private file as its schema, which it must not see.
    let invocations = double.invocations.into_inner().unwrap();
    let [(version, version_options), (cli, cli_options)] = &invocations[..] else {
        panic!("{}", invocations.len())
    };
    assert_eq!(*version, ["--version"]);
    assert_eq!((version_options.timeout, version_options.read_only), (30 * SECOND, true));
    assert_eq!(version_options.schema_path, None);
    assert_eq!((cli_options.timeout, cli_options.read_only), (15 * SECOND, false));
    assert!(cli_options.schema_path.as_ref().unwrap().ends_with("private"));
    for options in [version_options, cli_options] {
        assert!(options.tools.is_none() && options.watch.is_none() && options.input.is_empty());
    }
    // Codex's own sandbox has no network at all: it runs the same checks without the loopback's.
    let end = script.find("})});").unwrap();
    let launchers = r#"(function(){const fs=require('node:fs');try{fs.writeFileSync("/codex-state/tmp/arg0-linux/milo-write-probe",'bad');process.exit(17)}catch{}})();"#;
    let inside = [launchers, &script[..own], &script[session..end]].concat();
    let sandboxed = strings(["sandbox", "-P", "milo-task", "--"]);
    assert_eq!(*cli, [&*configuration, &sandboxed, &bun(&["-e", &inside])].concat());

    // The app-server starts with the same configuration.
    let app_server = [vec!["app-server".to_owned()], configuration].concat();
    assert_eq!(double.sessions.into_inner().unwrap(), [(app_server, 45 * SECOND)]);
}

#[tokio::test]
async fn the_failed_step_is_named_with_how_its_process_ended_and_never_its_output() {
    let root = directory();
    // The app-server ends at once, printing a line that looks like a secret, before it answers the handshake.
    let start: Start = Box::new(|ctx, options| {
        let options = rt_process::Options {
            timeout: options.timeout,
            on_stdout: Some(options.on_stdout),
            discard_stderr: true,
            ..rt_process::Options::default()
        };
        let script = "echo token=secret-value >&2; exit 3";
        Ok(Arc::new(rt_process::start(ctx, "/bin/sh", ["-c", script], options)?))
    });
    let mut double = Double { start, ..Double::ready(root.path()) };
    let app_server = ProbeFailure { exit_code: Some(3), ..ProbeFailure::new(Stage::AppServerInitialize) };
    assert_eq!(double.failure().await, app_server);
    // A failure in an earlier step names that step instead.
    double.command = ExitResult { code: Some(14), ..completed("token=secret-value") };
    let sandbox = ProbeFailure { exit_code: Some(14), ..ProbeFailure::new(Stage::Sandbox) };
    assert_eq!(double.failure().await, sandbox);
    double.command = ExitResult { terminated: true, timed_out: true, ..ExitResult::default() };
    assert_eq!(double.failure().await, ProbeFailure { timed_out: true, ..ProbeFailure::new(Stage::Sandbox) });
}

#[tokio::test]
async fn a_session_that_cannot_start_fails_the_app_servers_start() {
    let root = directory();
    let start: Start = Box::new(|_, _| Err(err!("launcher failed: secret-value")));
    let failure = Double { start, ..Double::ready(root.path()) }.failure().await;
    let json = r#"{"exitCode":null,"stage":"app_server_start","timedOut":false}"#;
    assert_eq!(jsjson::encode(&failure).unwrap(), json);
}

#[tokio::test]
async fn an_isolation_that_reaches_the_sessions_loopback_is_not_ready() {
    /// Its command connects to the port its script names and answers as if nothing had been reachable.
    struct Leaking(Double);

    #[async_trait]
    impl Isolation for Leaking {
        fn options(&self) -> &Options {
            self.0.options()
        }

        async fn command(
            &self,
            ctx: &Ctx,
            at: &Path,
            command: &[String],
            options: CommandOptions,
        ) -> Result<ExitResult> {
            let (_, port) = command.last().unwrap().split_once("const connection=net.connect(").unwrap();
            let port: u16 = port.split(',').next().unwrap().parse().unwrap();
            std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
            self.0.command(ctx, at, command, options).await
        }
    }

    #[async_trait]
    impl CodexIsolation for Leaking {
        async fn codex(&self, _: &Ctx, _: &Path, _: &[String], _: CodexOptions) -> Result<ExitResult> {
            unreachable!("the probe ends with its first failed step")
        }

        async fn codex_session(
            &self,
            _: &Ctx,
            _: &Path,
            _: &[String],
            _: SessionOptions,
        ) -> Result<Arc<dyn Session>> {
            unreachable!("the probe ends with its first failed step")
        }
    }

    let root = directory();
    let error = prove(&Ctx::background(), &Leaking(Double::ready(root.path()))).await.unwrap_err();
    let failure = ProbeFailure { exit_code: Some(0), ..ProbeFailure::new(Stage::Sandbox) };
    assert_eq!(error.find::<FailedStep>(), Some(&FailedStep(failure)));
}

#[tokio::test]
async fn readiness_needs_both_pinned_writers_with_their_skills() {
    /// The skills and the version of an installed plugin.
    type Plugin = (&'static [&'static str], Option<&'static str>);
    const PINNED: Option<&str> = Some(TOOL_VERSION);
    const ADR: Plugin = (&["adr-import", "adr-new"], PINNED);
    const ONTOLOGY: Plugin = (&["ontology-build"], PINNED);
    const ABSENT: Plugin = (&[], None);
    for (adr, ontology, ready) in [
        (ADR, ONTOLOGY, true),
        ((&["adr-new"], PINNED), ONTOLOGY, false),
        ((&["adr-import"], PINNED), ONTOLOGY, false),
        ((ADR.0, Some("0.10.0")), ONTOLOGY, false),
        ((ADR.0, None), ONTOLOGY, false),
        (ABSENT, ONTOLOGY, false),
        (ADR, (&["ontology-view"], PINNED), false),
        (ADR, (ONTOLOGY.0, Some("0.10.0")), false),
        (ADR, (ONTOLOGY.0, None), false),
        (ADR, ABSENT, false),
    ] {
        let root = directory();
        let (adr_writer, ontology_writer) = (root.path().join("adr-writer"), root.path().join("ontology-writer"));
        for (path, (skills, version)) in [(&adr_writer, adr), (&ontology_writer, ontology)] {
            if !skills.is_empty() {
                install(path, skills, version);
            }
        }
        let double = Double::new(root.path(), adr_writer, ontology_writer);
        if ready {
            let readiness = prove(&Ctx::background(), &double).await.unwrap();
            assert_eq!((readiness.adr_writer.as_deref(), readiness.ontology_writer.as_deref()), (PINNED, PINNED));
        } else {
            assert_eq!(double.failure().await, ProbeFailure::new(Stage::Tools), "{adr:?} {ontology:?}");
        }
    }
}

#[tokio::test]
async fn an_ontology_writer_that_cannot_validate_a_model_is_not_ready() {
    let root = directory();
    let double = Double { library: ExitResult { code: Some(1), ..completed("") }, ..Double::ready(root.path()) };
    let library = ProbeFailure { exit_code: Some(1), ..ProbeFailure::new(Stage::Library) };
    assert_eq!(double.failure().await, library);
}

/// It says nothing about the isolation.
#[tokio::test]
async fn a_step_the_end_of_the_probe_stopped_is_cancelled() {
    let root = directory();
    let stopped = ExitResult { aborted: true, terminated: true, ..ExitResult::default() };
    let double = Double { command: stopped, ..Double::ready(root.path()) };
    assert_code(&prove(&Ctx::background(), &double).await.unwrap_err(), RuntimeError::Cancelled);
}

#[tokio::test]
async fn the_probes_task_is_kept_when_a_step_is_not_confirmed_gone() {
    let root = directory();
    let double = Double { command: ExitResult::default(), ..Double::ready(root.path()) };
    let error = prove(&Ctx::background(), &double).await.unwrap_err();
    assert_code(&error, RuntimeError::OutcomeUnknown);
    let kept = entries(&root.path().join("work"));
    assert!(kept.len() == 1 && kept[0].starts_with("milo-probe-"), "{kept:?}");
}

#[tokio::test]
async fn the_real_probe_fails_before_any_step_without_the_namespace_tools() {
    let root = directory();
    let missing = Some(root.path().join("not-installed-bwrap").into_os_string().into_string().unwrap());
    let sandbox = Sandbox::new(Options {
        codex_executable: executable(),
        bun_executable: Some(executable()),
        adr_writer_path: root.path().to_owned(),
        ontology_writer_path: root.path().to_owned(),
        work_root: Some(root.path().to_owned()),
        bwrap_executable: missing,
        ..Options::default()
    });
    let error = sandbox.probe(&Ctx::background()).await.unwrap_err();
    assert_code(&error, RuntimeError::ToolUnavailable);
    assert_eq!(error.find::<FailedStep>(), None);
    assert_eq!(entries(root.path()), Vec::<String>::new());
}
