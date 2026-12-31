//! Hooks run on the host through the real in-sandbox runner and the real egress proxy.

use std::fs;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use cruntime::{FactoryHooks, HookResult, HookResultHook, HookResultStatus, RuntimeError};
use ctx::Ctx;
use rt_egress::Network;
use rt_sandbox::hooks::{OUTPUT_BYTES, Process, run_hook, tail, timeout};
use rt_sandbox::sandbox::Options;
use rt_sandbox::shell_word;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use crate::host::{Host, Unconfirmed, bun};
use crate::{SECOND, assert_code, below, directory, entries};

/// A task's directory with an empty workspace.
struct Task(TempDir);

impl Task {
    fn new() -> Task {
        let root = directory();
        below(root.path(), "workspace");
        Task(root)
    }

    fn workspace(&self) -> PathBuf {
        self.0.path().join("workspace")
    }

    fn file(&self, name: &str) -> String {
        fs::read_to_string(self.workspace().join(name)).unwrap()
    }

    async fn run(&self, hook: HookResultHook, script: &str, limits: Process) -> HookResult {
        let process = Process {
            root: self.0.path().to_owned(),
            workspace: self.workspace(),
            script: script.to_owned(),
            ..limits
        };
        run_hook(&Ctx::background(), &Host::new(Options::default()), hook, process).await.unwrap()
    }
}

fn within(timeout: Duration) -> Process {
    Process { timeout, ..Process::default() }
}

/// Runs the script with the usual limits in a workspace of its own.
async fn hook(hook: HookResultHook, script: &str) -> (HookResult, Task) {
    let task = Task::new();
    (task.run(hook, script, within(10 * SECOND)).await, task)
}

fn ended(hook: HookResultHook, status: HookResultStatus, output: &str, result: &HookResult) -> HookResult {
    HookResult { duration_ms: result.duration_ms, output: output.to_owned(), ..HookResult::new(hook, status) }
}

#[tokio::test]
async fn a_hook_runs_in_the_workspace_and_its_measured_duration_is_recorded() {
    let script = "mkdir -p node_modules/dep && printf dep > node_modules/dep/index.js && sleep 0.05";
    let (result, task) = hook(HookResultHook::AfterCreate, script).await;
    assert_eq!(result, ended(HookResultHook::AfterCreate, HookResultStatus::Passed, "", &result));
    assert!(result.duration_ms >= 50, "{}", result.duration_ms);
    assert_eq!(task.file("node_modules/dep/index.js"), "dep");
}

#[tokio::test]
async fn the_workspaces_bun_settings_never_reach_the_hook_runner() {
    let task = Task::new();
    for (name, content) in [
        ("bunfig.toml", "preload = [\"./planted.js\"]\n"),
        ("planted.js", r#"require("node:fs").writeFileSync("planted-ran", "")"#),
        (".env", "PLANTED_SETTING=1\n"),
    ] {
        fs::write(task.workspace().join(name), content).unwrap();
    }
    let script = r#"printf '%s' "${PLANTED_SETTING-unset}""#;
    let result = task.run(HookResultHook::AfterCreate, script, within(10 * SECOND)).await;
    assert_eq!(result, ended(HookResultHook::AfterCreate, HookResultStatus::Passed, "unset", &result));
    assert!(!task.workspace().join("planted-ran").exists(), "the workspace's script ran in the hook runner");
}

#[tokio::test]
async fn a_hook_gets_the_proxy_by_every_name_its_package_managers_read() {
    let names =
        "HTTP_PROXY HTTPS_PROXY ALL_PROXY http_proxy https_proxy all_proxy YARN_HTTP_PROXY YARN_HTTPS_PROXY";
    let script = format!(
        r#"case "$HTTPS_PROXY" in http://127.0.0.1:*) ;; *) echo "$HTTPS_PROXY" ;; esac
for name in {names}; do [ "${{!name}}" = "$HTTPS_PROXY" ] || echo "$name"; done
echo "$NODE_USE_ENV_PROXY ${{NO_PROXY-unset}} ${{no_proxy-unset}}""#
    );
    let (result, _) = hook(HookResultHook::AfterCreate, &script).await;
    assert_eq!(result, ended(HookResultHook::AfterCreate, HookResultStatus::Passed, "1 unset unset\n", &result));
}

#[tokio::test]
async fn a_hook_that_exits_with_another_code_fails_with_its_output() {
    let script = "printf partial > partial.txt; echo install failed; exit 3";
    let (result, task) = hook(HookResultHook::AfterCreate, script).await;
    assert_eq!(result, ended(HookResultHook::AfterCreate, HookResultStatus::Failed, "install failed\n", &result));
    assert_eq!(task.file("partial.txt"), "partial");
    // Its standard error is output like any other.
    let (result, _) = hook(HookResultHook::AfterRun, "echo cleanup failed >&2; exit 1").await;
    assert_eq!(result, ended(HookResultHook::AfterRun, HookResultStatus::Failed, "cleanup failed\n", &result));
    let (result, _) = hook(HookResultHook::BeforeRemove, "exit 2").await;
    assert_eq!(result, ended(HookResultHook::BeforeRemove, HookResultStatus::Failed, "", &result));
}

#[tokio::test]
async fn a_hook_that_exceeds_its_time_limit_times_out() {
    let started = Instant::now();
    let result = Task::new().run(HookResultHook::BeforeRun, "sleep 20", within(Duration::from_millis(300))).await;
    assert!(started.elapsed() < 10 * SECOND, "it took {:?}", started.elapsed());
    assert_eq!(result, ended(HookResultHook::BeforeRun, HookResultStatus::TimedOut, "", &result));
}

#[tokio::test]
async fn only_the_tail_of_a_long_output_is_kept_and_it_starts_with_a_whole_character() {
    let script = format!(r#"{} -e 'process.stdout.write("가".repeat(6000) + "END-MARKER")'"#, shell_word(&bun()));
    let (result, _) = hook(HookResultHook::AfterCreate, &script).await;
    let kept = (OUTPUT_BYTES - "END-MARKER".len()) / "가".len();
    assert_eq!(result.output, "가".repeat(kept) + "END-MARKER");
    assert_eq!(tail("short"), "short");
}

/// Two names of a test, one at a public address and one at a private one. Every connection goes to the origin.
struct Names {
    origin: SocketAddr,
    dialled: Mutex<Vec<SocketAddr>>,
}

const PUBLIC: IpAddr = IpAddr::V4(std::net::Ipv4Addr::new(93, 184, 216, 34));

#[async_trait]
impl Network for Names {
    async fn resolve(&self, host: &str) -> io::Result<Vec<IpAddr>> {
        Ok(match host {
            "registry.example.test" => vec![PUBLIC],
            "internal.example.test" => vec!["10.0.0.8".parse().unwrap()],
            _ => Vec::new(),
        })
    }

    async fn connect(&self, address: SocketAddr) -> io::Result<TcpStream> {
        self.dialled.lock().unwrap().push(address);
        TcpStream::connect(self.origin).await
    }
}

/// An HTTP server that answers every request with `registry-ok`.
async fn origin() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((mut client, _)) = listener.accept().await {
            let mut head = Vec::new();
            while !head.ends_with(b"\r\n\r\n") && client.read_buf(&mut head).await.unwrap() > 0 {}
            let answer = "HTTP/1.1 200 OK\r\nContent-Length: 11\r\nConnection: close\r\n\r\nregistry-ok";
            client.write_all(answer.as_bytes()).await.unwrap();
        }
    });
    address
}

#[tokio::test]
async fn a_hook_reaches_public_names_only_and_no_metadata_or_private_address() {
    let network = Arc::new(Names { origin: origin().await, dialled: Mutex::default() });
    let fetch = |url: &str, file: &str| {
        let get = format!(
            r#"require("http").get("{url}",r=>{{let b="";r.on("data",c=>b+=c);r.on("end",()=>{{require("fs").writeFileSync("{file}",r.statusCode+" "+b);console.log(r.statusCode)}})}})"#
        );
        format!("{} -e {}", shell_word(&bun()), shell_word(&get))
    };
    let limits = Process { network: Some(network.clone()), ..within(10 * SECOND) };
    let task = Task::new();
    let script = fetch("http://registry.example.test/pkg", "fetched.txt");
    let created = task.run(HookResultHook::AfterCreate, &script, limits.clone()).await;
    assert_eq!(created, ended(HookResultHook::AfterCreate, HookResultStatus::Passed, "200\n", &created));
    // What the hook fetched is in the workspace for the offline checks after it.
    assert_eq!(task.file("fetched.txt"), "200 registry-ok");
    let script = [
        fetch("http://169.254.169.254/latest/meta-data/", "metadata.txt"),
        fetch("http://169.254.170.2/v2/credentials", "credentials.txt"),
        fetch("http://internal.example.test/", "internal.txt"),
    ];
    let refused = task.run(HookResultHook::BeforeRun, &script.join(" && "), limits).await;
    assert_eq!(refused, ended(HookResultHook::BeforeRun, HookResultStatus::Passed, "403\n403\n403\n", &refused));
    assert_eq!(*network.dialled.lock().unwrap(), [SocketAddr::new(PUBLIC, 80)]);
}

#[tokio::test]
async fn an_unconfirmed_termination_is_an_unknown_outcome() {
    let root = directory();
    let process = Process {
        root: root.path().to_owned(),
        workspace: root.path().to_owned(),
        script: "true".to_owned(),
        ..within(SECOND)
    };
    let isolation = Unconfirmed(Options::default());
    let error = run_hook(&Ctx::background(), &isolation, HookResultHook::BeforeRun, process).await.unwrap_err();
    assert_code(&error, RuntimeError::OutcomeUnknown);
    // The proxy's directory goes with the hook.
    assert_eq!(entries(root.path()), Vec::<String>::new());
}

#[test]
fn a_hook_gets_its_time_limit_within_what_remains_of_the_round() {
    let declared = FactoryHooks { timeout_ms: Some(2_000), ..FactoryHooks::default() };
    assert_eq!(timeout(&declared, 60 * SECOND), 2 * SECOND);
    let default = Duration::from_millis(domain::FACTORY_HOOK_TIMEOUT_MS.default as u64);
    assert_eq!(timeout(&FactoryHooks::default(), 600 * SECOND), default);
    assert_eq!(timeout(&declared, SECOND / 2), SECOND / 2);
}
