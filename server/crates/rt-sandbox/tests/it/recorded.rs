//! What the launchers are given for hooks and installations.

#![cfg(target_os = "linux")]

use std::fs;
use std::path::Path;

use cruntime::{HookResultHook, HookResultStatus};
use ctx::Ctx;
use rt_process::command_environment;
use rt_sandbox::hooks::{CERTIFICATE_ROOTS, PROXY_SOCKET, Process, RUNNER, run_hook};
use rt_sandbox::languagetools::{Installation, install, mise_environment};
use rt_sandbox::sandbox::{Isolation, Tools};
use rt_testkit::launch_recorder::Launch;

use crate::isolation::Fixture;
use crate::languagetools::tool;
use crate::{SECOND, below, bin_path};

const FIXED: [(&str, &str); 5] = [
    ("CODEX_HOME", "/codex-state"),
    ("HOME", "/tmp/home"),
    ("LANG", "C.UTF-8"),
    ("PATH", "/usr/local/bin:/usr/bin:/bin"),
    ("TMPDIR", "/tmp/task"),
];

/// The certificate directories this host has are mounted read-only, and nothing else of `/etc/ssl`.
fn assert_only_certificates(launch: &Launch) {
    for root in CERTIFICATE_ROOTS {
        assert_eq!(launch.mount(root), Path::new(root).exists().then_some(("--ro-bind", root)));
    }
    assert!(!launch.args.iter().any(|arg| arg.starts_with("/etc/ssl/private")));
}

#[tokio::test]
async fn a_hook_has_an_empty_network_with_only_the_proxys_socket_and_a_cleared_environment() {
    let fixture = Fixture::new();
    let workspace = below(fixture.root.path(), "task/workspace");
    let process = Process {
        root: fixture.root.path().to_owned(),
        workspace: workspace.clone(),
        script: "npm ci".to_owned(),
        timeout: 10 * SECOND,
        ..Process::default()
    };
    let result =
        run_hook(&Ctx::background(), &fixture.sandbox, HookResultHook::AfterCreate, process).await.unwrap();
    assert_eq!((result.hook, result.status), (HookResultHook::AfterCreate, HookResultStatus::Passed));
    let launches = fixture.recorder.launches();
    let [launch] = &launches[..] else { panic!("{launches:?}") };
    assert_eq!(launch.args[..5], ["--user", "--map-current-user", "--net", "--fork", "--kill-child=KILL"]);
    assert_eq!(launch.bubblewrap()[0], "--unshare-net");
    let options = fixture.sandbox.options();
    assert_eq!(launch.command(), options.bun_command(&["-e", RUNNER, PROXY_SOCKET, "npm ci"]));
    assert_eq!(launch.mount("/workspace"), Some(("--bind", workspace.to_str().unwrap())));
    assert_eq!(launch.environment(), FIXED.into());
    assert_eq!(launch.env, command_environment());
    assert_eq!(launch.descriptors, []);
    assert_only_certificates(launch);
    // The proxy's socket existed only while the hook ran.
    let (flag, socket) = launch.mount(PROXY_SOCKET).unwrap();
    assert_eq!(flag, "--bind");
    assert!(!Path::new(socket).exists());
}

#[tokio::test]
async fn an_installation_runs_in_an_empty_directory_behind_the_proxy_with_mises_own_environment() {
    let fixture = Fixture::new();
    let installation = |version: &str| Installation {
        root: fixture.root.path().to_owned(),
        tools: vec![tool("python", version)],
        timeout: 10 * SECOND,
        ..Installation::default()
    };
    // The stand-in reports no bin directory, so nothing resolved and no tools are answered.
    let outcome = install(&Ctx::background(), &fixture.sandbox, installation("3.13")).await.unwrap();
    assert_eq!(outcome.tools, None);
    assert_eq!(outcome.result.status, HookResultStatus::Failed);
    let launches = fixture.recorder.launches();
    let [installed, resolved] = &launches[..] else { panic!("{launches:?}") };

    assert_eq!(installed.bubblewrap()[0], "--unshare-net");
    assert_eq!(installed.mount(PROXY_SOCKET).unwrap().0, "--bind");
    assert_only_certificates(installed);
    let script = "exec '/usr/local/libexec/milo/mise' 'install' 'python@3.13'";
    let options = fixture.sandbox.options();
    assert_eq!(installed.command(), options.bun_command(&["-e", RUNNER, PROXY_SOCKET, script]));
    // The resolution has no network at all, not even the proxy.
    assert!(!resolved.bubblewrap().iter().any(|arg| arg == "--unshare-net"));
    assert_eq!(resolved.mount(PROXY_SOCKET), None);
    assert_eq!(resolved.command(), ["/usr/local/libexec/milo/mise", "bin-paths", "python@3.13"]);

    let tools_root = fixture.root.path().join("language-tools");
    let mise = mise_environment();
    let mut environment: std::collections::BTreeMap<_, _> = FIXED.into();
    environment.extend(mise.iter().map(|variable| (&*variable.name, &*variable.value)));
    for launch in [installed, resolved] {
        assert_eq!(launch.mount("/opt/milo-tools"), Some(("--bind", tools_root.to_str().unwrap())));
        assert_eq!(launch.environment(), environment);
        assert_eq!(launch.env, command_environment());
        assert_eq!(launch.descriptors, []);
        // The directory it ran in was made for it and is gone; it was never a workspace.
        let (_, workspace) = launch.mount("/workspace").unwrap();
        assert!(workspace.starts_with(fixture.root.path().join("tools-").to_str().unwrap()), "{workspace}");
        assert!(fs::symlink_metadata(workspace).is_err());
    }

    // Once mise names a bin directory under the tools root, it is answered and recorded.
    let path = bin_path("python", "3.13.1");
    fixture.recorder.answer(&format!("{path}\n"));
    let outcome = install(&Ctx::background(), &fixture.sandbox, installation("3.13")).await.unwrap();
    assert!(outcome.result.output.ends_with(&format!("{path}\n")), "{}", outcome.result.output);
    assert_eq!(outcome.tools, Some(Tools { source: tools_root, path: vec![path] }));
    assert_eq!(outcome.result.status, HookResultStatus::Passed);
}
