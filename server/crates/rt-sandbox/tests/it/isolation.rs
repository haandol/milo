//! What the launchers are given. The arguments, mounts, environment and descriptors are the isolation contract.

#![cfg(target_os = "linux")]

use std::fs;
use std::io::{Read, pipe};
use std::net::{TcpListener, UdpSocket};
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::time::Duration;

use cruntime::RuntimeError;
use ctx::Ctx;
use rt_process::{ExitResult, command_environment};
use rt_sandbox::sandbox::{
    CODEX_HOME_CONFIGURATION, CodexIsolation, CodexOptions, CommandOptions, Isolation, Mount, Options, Sandbox,
    SessionOptions, Tools, Variable, codex_installation_roots, dependency_cache_of,
};
use rt_testkit::launch_recorder::{Launch, Recorder};
use tempfile::TempDir;

use crate::{SECOND, assert_code, below, bin_path, directory, executable, strings};

/// A task whose sandbox has a stand-in for both launchers.
pub struct Fixture {
    pub root: TempDir,
    pub recorder: Recorder,
    pub sandbox: Sandbox,
}

impl Fixture {
    pub fn new() -> Fixture {
        Fixture::with(|options| options)
    }

    /// One whose options are changed so.
    fn with(change: impl FnOnce(Options) -> Options) -> Fixture {
        let root = directory();
        let recorder = Recorder::new(root.path());
        let tools = below(root.path(), "tools");
        let options = Options {
            codex_executable: executable(),
            bun_executable: Some(executable()),
            adr_writer_path: tools.clone(),
            ontology_writer_path: tools,
            work_root: Some(root.path().to_owned()),
            unshare_executable: Some(recorder.launcher()),
            bwrap_executable: Some(recorder.launcher()),
            ..Options::default()
        };
        below(root.path(), "task/workspace/.git");
        Fixture { root, recorder, sandbox: Sandbox::new(change(options)) }
    }

    fn path(&self, path: &str) -> PathBuf {
        self.root.path().join(path)
    }

    fn text(&self, path: &str) -> String {
        self.path(path).into_os_string().into_string().unwrap()
    }

    fn workspace(&self) -> PathBuf {
        self.path("task/workspace")
    }

    fn tools(&self) -> Tools {
        Tools { source: below(self.root.path(), "language-tools"), path: vec![bin_path("go", "1.27")] }
    }

    async fn command<const N: usize>(
        &self,
        command: [&str; N],
        options: CommandOptions,
    ) -> base::Result<ExitResult> {
        self.sandbox.command(&Ctx::background(), &self.workspace(), &strings(command), options).await
    }

    async fn session(&self) -> ExitResult {
        let options =
            SessionOptions { timeout: 10 * SECOND, on_stdout: Box::new(|_| {}), tools: Some(self.tools()) };
        let (workspace, args) = (self.workspace(), strings(["app-server", "--", "x"]));
        let session = self.sandbox.codex_session(&Ctx::background(), &workspace, &args, options).await.unwrap();
        session.end();
        session.wait().await
    }

    fn launch(&self) -> Launch {
        let mut launches = self.recorder.launches();
        assert_eq!(launches.len(), 1);
        launches.remove(0)
    }
}

fn limits() -> CommandOptions {
    CommandOptions { timeout: 10 * SECOND, ..CommandOptions::default() }
}

/// Bubblewrap's arguments up to its fresh `/tmp`: the namespaces and the read-only roots, each system root and runtime
/// executable that exists at its own path, then at its canonical path when that differs, each place once.
fn root_arguments(explicit: &[String]) -> Vec<String> {
    let mut args = strings([
        "--unshare-user",
        "--unshare-pid",
        "--unshare-ipc",
        "--unshare-uts",
        "--new-session",
        "--die-with-parent",
        "--tmpfs",
        "/",
    ]);
    let system = ["/usr", "/bin", "/sbin", "/lib", "/lib64", "/etc/ld.so.cache", "/etc/alternatives"];
    let mut mounted = Vec::new();
    for root in system.into_iter().chain(explicit.iter().map(String::as_str)) {
        let Ok(canonical) = fs::canonicalize(root) else { continue };
        for place in [root, canonical.to_str().unwrap()] {
            if !mounted.contains(&place.to_owned()) {
                args.extend(strings(["--ro-bind", place, place]));
                mounted.push(place.to_owned());
            }
        }
    }
    args.extend(strings(["--proc", "/proc", "--dev", "/dev", "--tmpfs", "/tmp"]));
    args.extend(strings(["--dir", "/tmp/home", "--dir", "/tmp/task", "--dir", "/codex-state"]));
    args
}

/// The environment every process gets with this PATH, as bubblewrap's arguments.
fn fixed_environment(path: &str) -> Vec<String> {
    strings([
        "--clearenv",
        "--setenv",
        "PATH",
        path,
        "--setenv",
        "LANG",
        "C.UTF-8",
        "--setenv",
        "HOME",
        "/tmp/home",
        "--setenv",
        "TMPDIR",
        "/tmp/task",
        "--setenv",
        "CODEX_HOME",
        "/codex-state",
    ])
}

const LAST_OPTIONS: [&str; 5] = ["--chdir", "/workspace", "--cap-drop", "ALL", "--"];

#[tokio::test]
async fn a_command_gets_exactly_the_arguments_of_the_isolation_contract() {
    let fixture = Fixture::new();
    let screens = below(fixture.root.path(), "screens");
    let options = CommandOptions {
        loopback: true,
        tools: Some(fixture.tools()),
        dependency_cache: true,
        env: vec![Variable::new("GOFLAGS", "-mod=mod"), Variable::new("GOPATH", "/cache/other")],
        mounts: vec![Mount::writable(screens, "/run/milo/screens")],
        ..limits()
    };
    fixture.command(["bash", "-c", "serve"], options).await.unwrap();

    let launcher = fixture.recorder.launcher();
    let outside = ["--user", "--map-current-user", "--net", "--fork", "--kill-child=KILL", "--", &launcher];
    let mut want = strings(outside);
    want.push("--unshare-net".to_owned());
    want.extend(root_arguments(&[executable()]));
    let (workspace, git) = (fixture.text("task/workspace"), fixture.text("task/workspace/.git"));
    let (plugins, language_tools) = (fixture.text("tools"), fixture.text("language-tools"));
    let (cache, screens) = (fixture.text("task/dependency-cache"), fixture.text("screens"));
    want.extend(strings(["--bind", &workspace, "/workspace"]));
    want.extend(strings(["--ro-bind", &git, "/workspace/.git"]));
    want.extend(strings(["--ro-bind", &plugins, "/tools/adr-writer"]));
    want.extend(strings(["--ro-bind", &plugins, "/tools/ontology-writer"]));
    want.extend(strings(["--ro-bind", &language_tools, "/opt/milo-tools"]));
    want.extend(strings(["--bind", &cache, "/cache"]));
    want.extend(strings(["--bind", &screens, "/run/milo/screens"]));
    want.extend(fixed_environment("/opt/milo-tools/installs/go/1.27/bin:/usr/local/bin:/usr/bin:/bin"));
    for (name, value) in [
        ("XDG_CACHE_HOME", "/cache/xdg"),
        // An added variable the cache also names keeps the cache's place and takes the added value.
        ("GOPATH", "/cache/other"),
        ("GOMODCACHE", "/cache/go/pkg/mod"),
        ("GOCACHE", "/cache/go/build"),
        ("CARGO_HOME", "/cache/cargo"),
        ("GRADLE_USER_HOME", "/cache/gradle"),
        ("MAVEN_OPTS", "-Dmaven.repo.local=/cache/m2/repository"),
        ("npm_config_cache", "/cache/npm"),
        ("YARN_CACHE_FOLDER", "/cache/yarn"),
        ("YARN_GLOBAL_FOLDER", "/cache/yarn/global"),
        ("PIP_CACHE_DIR", "/cache/pip"),
        ("UV_CACHE_DIR", "/cache/uv"),
        ("POETRY_CACHE_DIR", "/cache/poetry"),
        ("GOFLAGS", "-mod=mod"),
    ] {
        want.extend(strings(["--setenv", name, value]));
    }
    want.extend(strings(LAST_OPTIONS));
    want.extend(strings(["bash", "-c", "serve"]));
    let launch = fixture.launch();
    assert_eq!(launch.args, want);
    // The launcher's own environment is the fixed one: nothing of this process's, such as a credential, is in it.
    assert_eq!(launch.env, command_environment());
}

#[tokio::test]
async fn a_plain_command_gets_no_network_tools_or_cache() {
    let fixture = Fixture::new();
    fixture.command(["true"], CommandOptions { read_only: true, ..limits() }).await.unwrap();
    let launcher = fixture.recorder.launcher();
    let outside = ["--user", "--map-current-user", "--net", "--fork", "--kill-child=KILL", "--", &launcher];
    let mut want = strings(outside);
    want.extend(root_arguments(&[executable()]));
    let (workspace, git) = (fixture.text("task/workspace"), fixture.text("task/workspace/.git"));
    let plugins = fixture.text("tools");
    want.extend(strings(["--ro-bind", &workspace, "/workspace"]));
    want.extend(strings(["--ro-bind", &git, "/workspace/.git"]));
    want.extend(strings(["--ro-bind", &plugins, "/tools/adr-writer"]));
    want.extend(strings(["--ro-bind", &plugins, "/tools/ontology-writer"]));
    want.extend(fixed_environment("/usr/local/bin:/usr/bin:/bin"));
    want.extend(strings(LAST_OPTIONS));
    want.push("true".to_owned());
    assert_eq!(fixture.launch().args, want);
    assert!(!fixture.path("task/dependency-cache").exists());
}

#[tokio::test]
async fn codex_runs_in_bubblewrap_with_the_sessions_loopback_and_its_own_path_fixed() {
    let fixture = Fixture::with(|options| Options {
        model_catalog: Some(options.work_root.as_ref().unwrap().join("catalog.json")),
        runtime_read_roots: strings(["/etc/hosts"]),
        ..options
    });
    fs::write(fixture.path("catalog.json"), "{}").unwrap();
    fs::write(fixture.path("schema.json"), "{}").unwrap();
    let mounts = |workspace_flag: &str| {
        let (workspace, git) = (fixture.text("task/workspace"), fixture.text("task/workspace/.git"));
        let (plugins, tools) = (fixture.text("tools"), fixture.text("language-tools"));
        let mut mounts = root_arguments(&[executable(), "/etc/hosts".to_owned()]);
        mounts.extend(strings([workspace_flag, &workspace, "/workspace"]));
        mounts.extend(strings(["--ro-bind", &git, "/workspace/.git"]));
        mounts.extend(strings(["--ro-bind", &plugins, "/tools/adr-writer"]));
        mounts.extend(strings(["--ro-bind", &plugins, "/tools/ontology-writer"]));
        mounts.extend(strings(["--ro-bind", &tools, "/opt/milo-tools"]));
        mounts.extend(strings(["--ro-bind", &fixture.text("catalog.json"), "/run/milo/models.json"]));
        mounts
    };
    let command = |args: &[&str]| {
        let mut command = fixed_environment("/usr/local/bin:/usr/bin:/bin");
        command.extend(strings(LAST_OPTIONS));
        command.push(executable());
        command.extend(args.iter().map(ToString::to_string));
        command
    };

    let options = CodexOptions {
        timeout: 10 * SECOND,
        read_only: true,
        schema_path: Some(fixture.path("schema.json")),
        tools: Some(fixture.tools()),
        ..CodexOptions::default()
    };
    let args = strings(["exec", "--json"]);
    fixture.sandbox.codex(&Ctx::background(), &fixture.workspace(), &args, options).await.unwrap();
    fixture.session().await;
    let launches = fixture.recorder.launches();
    let [exec, session] = &launches[..] else { panic!("{launches:?}") };

    let mut want = mounts("--ro-bind");
    want.extend(strings(["--ro-bind", &fixture.text("schema.json"), "/run/milo/schema.json"]));
    want.extend(command(&["exec", "--json"]));
    assert_eq!(exec.args, want);
    assert_eq!(exec.env, command_environment());

    let mut want = mounts("--bind");
    let home = fixture.text("task/.codex-home-config.toml");
    want.extend(strings(["--ro-bind", &home, "/codex-state/config.toml"]));
    want.extend(command(&["app-server", "--", "x"]));
    assert_eq!(session.args, want);
    assert_eq!(session.env, command_environment());
}

#[tokio::test]
async fn the_workspace_is_untrusted_through_a_read_only_codex_home_file() {
    let fixture = Fixture::new();
    // It lies beside the workspace, never inside it, where the candidate is read from.
    let home = fixture.path("task/.codex-home-config.toml");
    fs::write(&home, "[mcp_servers.left]\n").unwrap();
    for _ in 0..2 {
        fixture.session().await;
        assert_eq!(fs::read_to_string(&home).unwrap(), CODEX_HOME_CONFIGURATION);
        assert_eq!(fs::metadata(&home).unwrap().permissions().mode() & 0o222, 0, "the configuration is writable");
    }
}

#[tokio::test]
async fn a_hook_and_a_check_of_one_task_share_one_private_dependency_cache() {
    let fixture = Fixture::new();
    let cache = dependency_cache_of(&fixture.workspace());
    assert_eq!(cache, fixture.path("task/dependency-cache"));
    for script in ["go mod download", "go test ./..."] {
        fixture.command(["sh", "-c", script], CommandOptions { dependency_cache: true, ..limits() }).await.unwrap();
    }
    for launch in fixture.recorder.launches() {
        assert_eq!(launch.mount("/cache"), Some(("--bind", cache.to_str().unwrap())));
        assert_eq!(launch.environment()["HOME"], "/tmp/home");
    }
    assert_eq!(fs::symlink_metadata(&cache).unwrap().permissions().mode() & 0o777, 0o700);
}

/// The image's `codex` is a link below `/usr`, and bubblewrap refuses to mount on a link.
#[tokio::test]
async fn nothing_is_mounted_on_a_link_that_a_system_root_already_brings() {
    async fn launched(codex: &Path) -> Vec<String> {
        let codex = codex.to_str().unwrap().to_owned();
        let fixture = Fixture::with(|options| Options { codex_executable: codex, ..options });
        let options = CodexOptions { timeout: 10 * SECOND, ..CodexOptions::default() };
        let workspace = fixture.workspace();
        let version = strings(["--version"]);
        fixture.sandbox.codex(&Ctx::background(), &workspace, &version, options).await.unwrap();
        fixture.launch().args
    }
    let bound = |args: &[String], path: &Path| {
        args.windows(3).any(|words| words[0] == "--ro-bind" && Path::new(&words[1]) == path && words[1] == words[2])
    };
    let links = fs::read_dir("/usr/bin").unwrap().map(|entry| entry.unwrap().path());
    let mut links = links.filter(|path| path.is_symlink() && path.is_file());
    let inside = links.next().expect("every system has a link in /usr/bin");
    let args = launched(&inside).await;
    assert!(!bound(&args, &inside), "{args:?}");
    assert!(bound(&args, &inside.canonicalize().unwrap()), "{args:?}");
    assert_eq!(args[args.len() - 2..], [inside.to_str().unwrap(), "--version"]);
    // No root brings a link elsewhere, so its own path is mounted, and its target too.
    let root = directory();
    let outside = root.path().join("codex-link");
    symlink(executable(), &outside).unwrap();
    let args = launched(&outside).await;
    assert!(bound(&args, &outside) && bound(&args, Path::new(&executable())), "{args:?}");
}

#[tokio::test]
async fn a_missing_executable_or_mount_is_refused_before_a_launch() {
    let missing = Fixture::with(|options| {
        let codex = options.work_root.as_ref().unwrap().join("not-installed-codex");
        Options { codex_executable: codex.into_os_string().into_string().unwrap(), ..options }
    });
    let options = CodexOptions { timeout: 10 * SECOND, ..CodexOptions::default() };
    let workspace = missing.workspace();
    let refused = missing.sandbox.codex(&Ctx::background(), &workspace, &strings(["--version"]), options).await;
    assert_code(&refused.unwrap_err(), RuntimeError::ToolUnavailable);
    assert_eq!(missing.recorder.launches(), []);
    // Only an optional mount may lack its source.
    let fixture = Fixture::new();
    let absent = Mount::read_only(fixture.path("absent"), "/run/milo/x");
    let refused = fixture.command(["true"], CommandOptions { mounts: vec![absent.clone()], ..limits() }).await;
    assert!(refused.is_err());
    assert_eq!(fixture.recorder.launches(), []);
    let optional = Mount { optional: true, ..absent };
    fixture.command(["true"], CommandOptions { mounts: vec![optional], ..limits() }).await.unwrap();
    assert_eq!(fixture.launch().mount("/run/milo/x"), None);
}

#[tokio::test]
async fn every_fixed_variable_is_refused_as_an_added_one() {
    let fixture = Fixture::new();
    for name in ["PATH", "LANG", "HOME", "TMPDIR", "CODEX_HOME"] {
        let env = vec![Variable::new("EXTRA", "1"), Variable::new(name, "/tmp/evil")];
        let refused = fixture.command(["true"], CommandOptions { env, ..limits() }).await;
        assert_code(&refused.unwrap_err(), RuntimeError::InvalidInput);
    }
    assert_eq!(fixture.recorder.launches(), []);
}

/// The real `unshare` runs here; only bubblewrap is the stand-in.
#[tokio::test]
async fn the_workspaces_git_directory_is_mounted_read_only_when_it_exists() {
    let fixture = Fixture::with(|options| Options { unshare_executable: None, ..options });
    let outcome = fixture.command(["probe"], limits()).await.unwrap();
    assert!(outcome.terminated && outcome.code == Some(0), "{outcome:?}");
    // A probe's copy has no repository metadata, so a probe cannot tell the candidate from the base by its diff.
    fs::remove_dir(fixture.path("task/workspace/.git")).unwrap();
    fixture.command(["probe"], limits()).await.unwrap();
    let launches = fixture.recorder.launches();
    let git = fixture.text("task/workspace/.git");
    assert_eq!(launches[0].mount("/workspace/.git"), Some(("--ro-bind", &*git)));
    assert_eq!(launches[1].mount("/workspace/.git"), None);
}

/// How the descriptor table of a process names the pipe.
fn pipe_name(end: &impl AsRawFd) -> String {
    let link = fs::read_link(format!("/proc/self/fd/{}", end.as_raw_fd())).unwrap();
    link.into_os_string().into_string().unwrap()
}

#[tokio::test]
async fn a_launcher_gets_the_files_handed_to_it_and_no_other_descriptor() {
    let fixture = Fixture::new();
    // Descriptors as the supervisor has them open.
    let _loopback = TcpListener::bind("127.0.0.1:0").unwrap();
    let _datagram = UdpSocket::bind("127.0.0.1:0").unwrap();
    let _socket = UnixListener::bind(fixture.path("socket")).unwrap();
    let _file = fs::File::create(fixture.path("journal")).unwrap();
    let (command, _commands) = pipe().unwrap();
    let (mut responses, response) = pipe().unwrap();
    let handed = vec![(3, pipe_name(&command)), (4, pipe_name(&response))];
    let extra_files = vec![OwnedFd::from(command), OwnedFd::from(response)];
    let options = CommandOptions { loopback: true, extra_files, ..limits() };
    fixture.command(["bash", "-c", "serve"], options).await.unwrap();
    fixture.command(["true"], limits()).await.unwrap();
    fixture.session().await;
    let descriptors: Vec<_> = fixture.recorder.launches().into_iter().map(|launch| launch.descriptors).collect();
    assert_eq!(descriptors, [handed, vec![], vec![]]);
    // The runner kept no copy of a file it handed over.
    assert_eq!(responses.read(&mut [0]).unwrap(), 0);
}

#[tokio::test]
async fn a_command_that_fails_before_it_starts_closes_the_files_handed_to_it() {
    let fixture = Fixture::new();
    let absent = Mount::read_only(fixture.path("absent"), "/run/milo/x");
    // A file where the dependency cache goes keeps the cache from being made.
    let blocked = below(fixture.root.path(), "blocked/workspace");
    fs::write(dependency_cache_of(&blocked), "").unwrap();
    for (name, workspace, options) in [
        (
            "fixed variable",
            fixture.workspace(),
            CommandOptions { env: vec![Variable::new("PATH", "/x")], ..limits() },
        ),
        ("missing mount", fixture.workspace(), CommandOptions { mounts: vec![absent], ..limits() }),
        ("no dependency cache", blocked, CommandOptions { dependency_cache: true, ..limits() }),
        ("no budget", fixture.workspace(), CommandOptions { timeout: Duration::ZERO, ..limits() }),
    ] {
        let ends = [pipe().unwrap(), pipe().unwrap()];
        let (mut readers, mut extra_files) = (Vec::new(), Vec::new());
        for (reader, writer) in ends {
            readers.push(reader);
            extra_files.push(OwnedFd::from(writer));
        }
        let options = CommandOptions { extra_files, ..options };
        let refused = fixture.sandbox.command(&Ctx::background(), &workspace, &strings(["true"]), options).await;
        assert!(refused.is_err(), "{name}: the command ran");
        for mut reader in readers {
            // The pipe ends only once every copy of the end that was handed over is closed.
            let end = tokio::task::spawn_blocking(move || reader.read(&mut [0]).unwrap());
            assert_eq!(tokio::time::timeout(10 * SECOND, end).await.expect(name).unwrap(), 0);
        }
    }
    assert_eq!(fixture.recorder.launches(), []);
}

#[test]
fn a_codex_installations_root_is_found_through_its_link() {
    let root = directory();
    let installation = root.path().join("lib/codex");
    let executable = below(&installation, "bin").join("codex");
    fs::write(&executable, "").unwrap();
    let link = below(root.path(), "bin").join("codex");
    symlink(&executable, &link).unwrap();
    let roots = codex_installation_roots(link.to_str().unwrap()).unwrap();
    assert_eq!(roots, [installation.to_str().unwrap()]);
    assert!(codex_installation_roots(root.path().join("absent").to_str().unwrap()).is_err());
}
