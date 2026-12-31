//! An isolation whose launchers are the stand-in, with the pinned tools installed.

// The isolation is refused on every other system.
#![cfg(target_os = "linux")]

use std::path::{Path, PathBuf};

use cruntime::{CODEX_VERSION, RuntimeProbeReadiness, TOOL_VERSION};
use jsjson::{Object, Value, arr, obj};
use rt_sandbox::hooks::PROXY_SOCKET;
use rt_sandbox::sandbox::Options;
use rt_testkit::isolation_stand_in::{Answers, HOLD, StandIn};
use rustix::io::Errno;
use rustix::process::{Pid, test_kill_process};
use sha2::{Digest, Sha256};
use tempfile::TempDir;

/// A model gateway that nothing asks.
pub const GATEWAY: &str = "http://127.0.0.1:1/v1";

/// What every workspace hook prints.
pub const HOOK_OUTPUT: &str = "before_remove ran";

pub struct Fixture {
    root: TempDir,
    pub launcher: StandIn,
    pub sandbox: Options,
}

impl Fixture {
    pub fn new() -> Fixture {
        // The path has no link in it, as the isolation mounts it, and is short: a hook's proxy socket lies below it.
        let parent = std::env::temp_dir().canonicalize().unwrap();
        let root = tempfile::Builder::new().prefix("milo-").tempdir_in(parent).unwrap();
        let tools = root.path().join("tools");
        for skill in ["adr-import", "adr-new", "ontology-build"] {
            write(&tools.join("skills").join(skill).join("SKILL.md"), "fixture skill");
        }
        write(&tools.join(".codex-plugin/plugin.json"), &format!(r#"{{"version":"{TOOL_VERSION}"}}"#));
        let given = [("--version", CODEX_VERSION), (PROXY_SOCKET, HOOK_OUTPUT)];
        let answers = Answers {
            given: given.map(|(argument, answer)| (argument.to_owned(), answer.to_owned())).into(),
            otherwise: "milo-sandbox-ok".to_owned(),
        };
        let launcher = StandIn::new(root.path(), &answers);
        let executable = std::env::current_exe().unwrap().into_os_string().into_string().unwrap();
        let sandbox = Options {
            codex_executable: executable.clone(),
            bun_executable: Some(executable),
            adr_writer_path: tools.clone(),
            ontology_writer_path: tools,
            work_root: Some(root.path().join("work")),
            bwrap_executable: Some(launcher.launcher()),
            unshare_executable: Some(launcher.launcher()),
            ..Options::default()
        };
        Fixture { root, launcher, sandbox }
    }

    /// The same host without bubblewrap.
    pub fn without_bubblewrap() -> Fixture {
        let mut fixture = Fixture::new();
        fixture.sandbox.bwrap_executable = Some(fixture.path("no-bwrap").to_str().unwrap().to_owned());
        fixture
    }

    pub fn path(&self, name: &str) -> PathBuf {
        self.root.path().join(name)
    }

    /// Session storage with a cached workspace and its manifest.
    pub fn cache(&self) -> PathBuf {
        let cache = self.path("cache");
        write(&cache.join("workspace/answer.txt"), "cached");
        write(&cache.join("milo-workspace.json"), "{}");
        cache
    }

    /// The launch of a probe, which a test may give further members.
    pub fn probe(&self) -> Object {
        self.work(Value::Null)
    }

    /// The launch of a round of this input.
    pub fn work(&self, input: impl Into<Value>) -> Object {
        let sandbox = jsjson::to_value(&self.sandbox).unwrap();
        obj! { "input" => input, "model" => "fixture-model", "sandbox" => sandbox }
    }
}

fn write(path: &Path, content: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
}

/// The re-check of a head with one file by this command, with this much time.
pub fn check(command: &[&str], remaining_ms: i64) -> Object {
    let file = obj! {
        "path" => "answer.txt", "content" => "before", "digest" => hex::encode(Sha256::digest("before")),
        "encoding" => "utf8", "kind" => "text", "reason" => Value::Null, "mode" => "100644",
    };
    let command: Vec<Value> = command.iter().map(|word| Value::from(*word)).collect();
    obj! {
        "kind" => "check",
        "snapshot" => obj! { "sha" => "a".repeat(40), "complete" => true, "files" => arr![file] },
        "checks" => arr![obj! { "name" => "answer", "command" => Value::Array(command) }],
        "remainingMs" => remaining_ms,
    }
}

/// The re-check whose command runs until it is stopped.
pub fn holding_check(remaining_ms: i64) -> Object {
    check(&["/bin/sh", "-c", HOLD], remaining_ms)
}

/// The readiness the stand-in proves.
pub fn readiness() -> RuntimeProbeReadiness {
    RuntimeProbeReadiness {
        runtime: true,
        codex: Some(CODEX_VERSION.to_owned()),
        adr_writer: Some(TOOL_VERSION.to_owned()),
        ontology_writer: Some(TOOL_VERSION.to_owned()),
        model_configured: false,
    }
}

#[track_caller]
pub fn assert_gone(process: i32) {
    assert_eq!(test_kill_process(Pid::from_raw(process).unwrap()), Err(Errno::SRCH), "{process} still runs");
}
