//! Installations on the host with a stand-in for mise.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use cruntime::{HookResult, HookResultHook, HookResultStatus, RuntimeError};
use ctx::Ctx;
use rt_process::ExitResult;
use rt_sandbox::hooks::{PROXY_SOCKET, Process, run_hook};
use rt_sandbox::languagetools::{
    Installation, Installed, Removal, Tool, declared, directory as tools_directory, install, mise_environment,
    requests, run_removal_hook,
};
use rt_sandbox::sandbox::{LANGUAGE_TOOLS_ROOT, Mount, Options, Tools};
use serde::Deserialize;
use tempfile::TempDir;

use crate::host::{Call, Host, Unconfirmed};
use crate::{SECOND, assert_code, below, bin_path, directory, entries};

const STAND_IN: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/testdata/mise");

pub fn tool(name: &str, version: &str) -> Tool {
    Tool { name: name.to_owned(), version: version.to_owned() }
}

struct Harness {
    root: TempDir,
    host: Host,
}

/// What the stand-in was asked, with the entries of the directory it ran in.
#[derive(Debug, PartialEq, Deserialize)]
struct MiseCall {
    command: String,
    requests: Vec<String>,
    entries: Vec<String>,
}

impl MiseCall {
    /// A call in an empty directory.
    fn new(command: &str, requests: &[&str]) -> MiseCall {
        let requests = requests.iter().map(ToString::to_string).collect();
        MiseCall { command: command.to_owned(), requests, entries: Vec::new() }
    }
}

impl Harness {
    fn new() -> Harness {
        let root = directory();
        let host = Host::new(Options {
            work_root: Some(root.path().to_owned()),
            mise_executable: Some(STAND_IN.to_owned()),
            ..Options::default()
        });
        Harness { root, host }
    }

    /// One whose mise resolves the tools to this.
    fn resolving(stdout: &str) -> Harness {
        let mut harness = Harness::new();
        harness.host.bin_paths = Some(ExitResult {
            code: Some(0),
            stdout: stdout.to_owned(),
            terminated: true,
            ..ExitResult::default()
        });
        harness
    }

    fn tools_root(&self) -> PathBuf {
        self.root.path().join("language-tools")
    }

    async fn install_within(&self, tools: &[Tool], timeout: Duration) -> Installed {
        let installation = Installation {
            root: self.root.path().to_owned(),
            tools: tools.to_owned(),
            timeout,
            ..Installation::default()
        };
        install(&Ctx::background(), &self.host, installation).await.unwrap()
    }

    async fn install(&self, tools: &[Tool]) -> Installed {
        self.install_within(tools, 10 * SECOND).await
    }

    async fn remove(&self, workspace: &Path, tools: &[Tool]) -> HookResult {
        let removal = Removal {
            root: self.root.path().to_owned(),
            workspace: workspace.to_owned(),
            script: "fakepy > removed-with.txt".to_owned(),
            timeout: 10 * SECOND,
            tools: tools.to_owned(),
            ..Removal::default()
        };
        run_removal_hook(&Ctx::background(), &self.host, removal).await.unwrap()
    }

    /// The commands that were run: an installation, a resolution or a hook with its script.
    fn events(&self) -> Vec<String> {
        let name = |call: &Call| match &call.command[..] {
            [.., script] if script.starts_with(&format!("exec '{STAND_IN}' 'install' ")) => "install".to_owned(),
            [.., script] if call.is_runner() => script.clone(),
            [mise, verb, ..] if mise == STAND_IN => verb.clone(),
            other => panic!("{other:?}"),
        };
        self.host.calls().iter().map(name).collect()
    }

    fn mise_calls(&self) -> Vec<MiseCall> {
        let log = fs::read_to_string(self.tools_root().join("calls.jsonl")).unwrap();
        log.lines().map(|line| jsjson::decode(line.as_bytes()).unwrap()).collect()
    }
}

#[track_caller]
fn assert_refused(installed: &Installed, status: HookResultStatus) {
    assert_eq!(installed.tools, None, "{installed:?}");
    assert_eq!((installed.result.hook, installed.result.status), (HookResultHook::InstallTools, status));
}

#[tokio::test]
async fn exactly_the_declared_tools_are_installed_and_later_hooks_run_with_them() {
    let harness = Harness::new();
    let installed = harness.install(&[tool("fakepy", "3.13"), tool("fakejava", "21")]).await;
    let path = vec![bin_path("fakepy", "3.13"), bin_path("fakejava", "21")];
    assert_eq!(installed.result.hook, HookResultHook::InstallTools);
    assert_eq!(installed.result.status, HookResultStatus::Passed);
    // The record names the installed versions by their bin directories.
    let resolved = format!("{}\n", path.join("\n"));
    assert!(installed.result.output.ends_with(&resolved), "{}", installed.result.output);
    let tools = Some(Tools { source: harness.tools_root(), path });
    assert_eq!(installed.tools, tools);

    let workspace = below(harness.root.path(), "workspace");
    let scripts = ["fakepy > tool-version.txt", "fakejava >> tool-version.txt"];
    for (hook, script) in [HookResultHook::AfterCreate, HookResultHook::BeforeRun].into_iter().zip(scripts) {
        let process = Process {
            root: harness.root.path().to_owned(),
            workspace: workspace.clone(),
            script: script.to_owned(),
            timeout: 10 * SECOND,
            tools: installed.tools.clone(),
            ..Process::default()
        };
        let result = run_hook(&Ctx::background(), &harness.host, hook, process).await.unwrap();
        assert_eq!(result.status, HookResultStatus::Passed, "{result:?}");
    }
    assert_eq!(harness.events(), ["install", "bin-paths", scripts[0], scripts[1]]);
    // Both hooks found the declared tools on their PATH.
    assert_eq!(fs::read_to_string(workspace.join("tool-version.txt")).unwrap(), "fakepy 3.13\nfakejava 21\n");
    assert!(harness.host.calls()[2..].iter().all(|call| call.tools == tools));
    // The tools stay outside the workspace.
    assert_eq!(entries(&harness.tools_root().join("installs")), ["fakejava", "fakepy"]);
    let requests = ["fakepy@3.13", "fakejava@21"];
    let calls = [MiseCall::new("install", &requests), MiseCall::new("bin-paths", &requests)];
    assert_eq!(harness.mise_calls(), calls);
}

#[tokio::test]
async fn an_installation_has_the_hooks_proxy_and_no_configuration_that_could_name_another_tool() {
    let harness = Harness::new();
    harness.install(&[tool("fakepy", "3.13")]).await;
    let calls = harness.host.calls();
    let [installation, resolution] = &calls[..] else { panic!("{calls:?}") };
    let tools = Mount::writable(harness.tools_root(), LANGUAGE_TOOLS_ROOT);
    assert!(installation.loopback, "the installation has no loopback for its proxy");
    assert!(installation.mounts.iter().any(|mount| mount.target == PROXY_SOCKET && mount.writable));
    assert!(installation.mounts.contains(&tools), "{:?}", installation.mounts);
    // The resolution has no network, not even the proxy, and only the rest of the time.
    assert!(!resolution.loopback && resolution.mounts == [tools], "{resolution:?}");
    assert!(resolution.timeout < installation.timeout);
    // mise's data is the tools mount; its global and system files are paths that hold nothing, and it neither reads the
    // user's home configuration nor searches above its own empty directory.
    for call in [installation, resolution] {
        assert_eq!(call.env, mise_environment());
    }
    let environment = mise_environment();
    assert!(environment.iter().all(|variable| variable.name.starts_with("MISE_")));
    let value = |name: &str| &*environment.iter().find(|variable| variable.name == name).unwrap().value;
    assert_eq!((value("MISE_DATA_DIR"), value("MISE_CEILING_PATHS")), (LANGUAGE_TOOLS_ROOT, "/workspace"));
    for file in ["MISE_GLOBAL_CONFIG_FILE", "MISE_SYSTEM_CONFIG_FILE"] {
        assert!(value(file).starts_with("/tmp/task/"), "{file}");
    }
    // It ran in an empty directory made for it, never in a workspace with the repository's tool version files.
    let neutral = installation.workspace.strip_prefix(harness.root.path()).unwrap().to_str().unwrap();
    assert!(neutral.starts_with("tools-") && resolution.workspace == installation.workspace, "{neutral}");
    assert!(!installation.workspace.exists());
    let calls = [MiseCall::new("install", &["fakepy@3.13"]), MiseCall::new("bin-paths", &["fakepy@3.13"])];
    assert_eq!(harness.mise_calls(), calls);
}

#[tokio::test]
async fn a_failed_installation_answers_its_evidence_and_no_tools() {
    let harness = Harness::new();
    let installed = harness.install(&[tool("fakepy", "3-unreachable")]).await;
    assert_refused(&installed, HookResultStatus::Failed);
    assert_eq!(installed.result.output, "mise ERROR failed to fetch fakepy@3-unreachable\n");
    assert_eq!(harness.events(), ["install"]);
}

#[tokio::test]
async fn an_installation_that_exceeds_the_hooks_time_limit_times_out() {
    let harness = Harness::new();
    let started = Instant::now();
    let installed = harness.install_within(&[tool("fakepy", "3-slow")], Duration::from_millis(300)).await;
    assert!(started.elapsed() < 10 * SECOND, "it took {:?}", started.elapsed());
    assert_refused(&installed, HookResultStatus::TimedOut);
    assert_eq!(harness.events(), ["install"]);
}

#[tokio::test]
async fn a_tool_that_would_stand_in_for_the_sandbox_helper_of_codexs_commands_is_refused() {
    let installed = Harness::new().install(&[tool("fakepy", "3-helper")]).await;
    assert_refused(&installed, HookResultStatus::Failed);
    let refusal = "A declared tool provides codex-linux-sandbox, which only the runtime image provides.\n";
    assert!(installed.result.output.ends_with(refusal), "{}", installed.result.output);
}

#[tokio::test]
async fn only_bin_directories_under_the_tools_root_are_taken() {
    let fakepy = format!("{}\n", bin_path("fakepy", "3.13"));
    for (name, stdout) in [
        ("outside the tools root", "/workspace/.venv/bin\n"),
        ("beside the tools root", "/opt/milo-tools-other/bin\n"),
        ("a parent step", "/opt/milo-tools/installs/../../usr/bin\n"),
        ("a current step", "/opt/milo-tools/./bin\n"),
        ("an empty step", "/opt/milo-tools/installs//bin\n"),
        ("a space", "/opt/milo-tools/installs/a b/bin\n"),
        ("a PATH separator", "/opt/milo-tools/installs/a:/bin\n"),
        ("the root itself", "/opt/milo-tools/\n"),
        ("one of two is outside", &format!("{fakepy}/usr/bin\n")),
        ("no directory", ""),
        ("too many directories", &fakepy.repeat(51)),
    ] {
        let harness = Harness::resolving(stdout);
        let installed = harness.install(&[tool("fakepy", "3.13")]).await;
        assert_eq!((installed.tools, installed.result.status), (None, HookResultStatus::Failed), "{name}");
    }
    let installed = Harness::resolving(&fakepy.repeat(50)).install(&[tool("fakepy", "3.13")]).await;
    assert_eq!(installed.tools.unwrap().path.len(), 50);
    assert_eq!(installed.result.status, HookResultStatus::Passed);
}

#[tokio::test]
async fn a_resolution_that_fails_answers_no_tools() {
    for (end, status) in [
        (ExitResult { code: Some(1), ..ExitResult::default() }, HookResultStatus::Failed),
        (ExitResult { code: Some(0), overflow: true, ..ExitResult::default() }, HookResultStatus::Failed),
        (ExitResult { timed_out: true, ..ExitResult::default() }, HookResultStatus::TimedOut),
    ] {
        let mut harness = Harness::new();
        let stdout = bin_path("fakepy", "3.13");
        harness.host.bin_paths = Some(ExitResult { stdout, terminated: true, ..end });
        assert_refused(&harness.install(&[tool("fakepy", "3.13")]).await, status);
    }
}

#[tokio::test]
async fn an_unconfirmed_installation_end_is_an_unknown_outcome() {
    let root = directory();
    let isolation = Unconfirmed(Options { work_root: Some(root.path().to_owned()), ..Options::default() });
    let installation = Installation {
        root: root.path().to_owned(),
        tools: vec![tool("python", "3.13")],
        timeout: SECOND,
        ..Installation::default()
    };
    let error = install(&Ctx::background(), &isolation, installation).await.unwrap_err();
    assert_code(&error, RuntimeError::OutcomeUnknown);
    // The empty directory goes with the installation; the tools directory stays for later sessions.
    assert_eq!(entries(root.path()), ["language-tools"]);
}

#[tokio::test]
async fn a_removal_hook_runs_with_the_tools_that_are_installed_first() {
    let harness = Harness::new();
    let workspace = below(harness.root.path(), "cached");
    let result = harness.remove(&workspace, &[tool("fakepy", "3.13")]).await;
    assert_eq!((result.hook, result.status), (HookResultHook::BeforeRemove, HookResultStatus::Passed));
    assert_eq!(harness.events(), ["install", "bin-paths", "fakepy > removed-with.txt"]);
    assert_eq!(fs::read_to_string(workspace.join("removed-with.txt")).unwrap(), "fakepy 3.13\n");
}

#[tokio::test]
async fn a_removal_answers_with_its_failed_installation_and_does_not_run_the_hook() {
    let harness = Harness::new();
    let workspace = below(harness.root.path(), "cached");
    let result = harness.remove(&workspace, &[tool("fakepy", "3-unreachable")]).await;
    assert_eq!((result.hook, result.status), (HookResultHook::InstallTools, HookResultStatus::Failed));
    assert!(result.output.contains("fakepy@3-unreachable"), "{}", result.output);
    assert_eq!(harness.events(), ["install"]);
}

#[tokio::test]
async fn a_removal_hook_without_declared_tools_runs_at_once() {
    let harness = Harness::new();
    let workspace = below(harness.root.path(), "cached");
    let result = harness.remove(&workspace, &[]).await;
    assert_eq!(harness.events(), ["fakepy > removed-with.txt"]);
    // Without the tools the hook's command is not found.
    assert_eq!((result.hook, result.status), (HookResultHook::BeforeRemove, HookResultStatus::Failed));
    assert_eq!(harness.host.calls()[0].tools, None);
}

#[test]
fn each_declared_tool_is_requested_by_name_and_version_in_the_declared_order() {
    // The order is the one on PATH.
    let tools = [("python", "3.13"), ("java", "temurin-21")].map(|(name, version)| (name, version.to_owned()));
    let declared = declared(&tools.into_iter().collect());
    assert_eq!(declared, [tool("python", "3.13"), tool("java", "temurin-21")]);
    assert_eq!(requests(&declared), ["python@3.13", "java@temurin-21"]);
}

#[test]
fn the_tools_directory_is_the_given_one_or_under_the_work_root() {
    let work_root = Options { work_root: Some("/srv/work".into()), ..Options::default() };
    assert_eq!(tools_directory(&work_root), Path::new("/srv/work/language-tools"));
    let explicit = Options { tools_root: Some("/srv/tools".into()), ..work_root };
    assert_eq!(tools_directory(&explicit), Path::new("/srv/tools"));
    assert_eq!(tools_directory(&Options::default()), std::env::temp_dir().join("language-tools"));
}
