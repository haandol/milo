use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::time::Duration;

use ctx::Ctx;
use domain::{Code, code_of};
use tempfile::TempDir;

use crate::command::{Git, Login, Refused};

/// A directory whose only program is a `git` that runs `script`, and the git found in it.
fn scripted(script: &str) -> (TempDir, Git) {
    let programs = tempfile::tempdir().unwrap();
    let program = programs.path().join("git");
    fs::write(&program, format!("#!/bin/sh\n{script}\n")).unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
    let git = Git { path: programs.path().into(), ..Git::default() };
    (programs, git)
}

#[tokio::test]
async fn a_git_that_cannot_start_is_tool_unavailable() {
    let empty = tempfile::tempdir().unwrap();
    let git = Git { path: empty.path().into(), ..Git::default() };
    let ran = git.run(&Ctx::background(), empty.path(), &["version"], None, b"").await;
    assert_eq!(code_of(&ran.unwrap_err()), Code::ToolUnavailable);
}

#[tokio::test]
async fn a_command_runs_with_a_fixed_environment_and_no_arguments_that_hold_the_credential() {
    let (programs, git) = scripted(r#"/usr/bin/env; echo "arguments: $*""#);
    let login = Login { username: "x-access-token", token: "sentinel-token" };
    let ran = async |login: Option<&Login<'_>>| {
        let output = git.run(&Ctx::background(), programs.path(), &["fetch", "origin"], login, b"").await.unwrap();
        let output = String::from_utf8(output).unwrap();
        // What the shell sets for itself.
        let own = ["PWD=", "SHLVL=", "_=", "OLDPWD="];
        let mut lines = output.lines().filter(|line| !own.iter().any(|name| line.starts_with(name)));
        let mut lines: Vec<String> = lines.by_ref().map(Into::into).collect();
        lines.sort();
        lines
    };
    let path = format!("PATH={}", programs.path().display());
    let local = [
        "GIT_CONFIG_COUNT=1",
        "GIT_CONFIG_GLOBAL=/dev/null",
        "GIT_CONFIG_KEY_0=core.hooksPath",
        "GIT_CONFIG_NOSYSTEM=1",
        "GIT_CONFIG_VALUE_0=/dev/null",
        "GIT_TERMINAL_PROMPT=0",
        "LANG=C.UTF-8",
        &path,
        "arguments: -c protocol.file.allow=never -c http.followRedirects=false fetch origin",
    ];
    assert_eq!(ran(None).await, local);

    let mut remote = local.map(String::from).to_vec();
    remote[0] = "GIT_CONFIG_COUNT=2".into();
    remote.push("GIT_CONFIG_KEY_1=http.extraHeader".into());
    // x-access-token:sentinel-token
    let header = "Authorization: Basic eC1hY2Nlc3MtdG9rZW46c2VudGluZWwtdG9rZW4=";
    remote.push(format!("GIT_CONFIG_VALUE_1={header}"));
    remote.sort();
    assert_eq!(ran(Some(&login)).await, remote);
}

#[tokio::test]
async fn a_command_that_writes_more_than_it_may_is_killed() {
    let (programs, mut git) = scripted("/bin/cat");
    git.max_output = 200_000;
    let mut input = vec![7; git.max_output];
    let echoed = git.run(&Ctx::background(), programs.path(), &[], None, &input).await.unwrap();
    assert_eq!(echoed, input);
    input.push(7);
    let refused = git.run(&Ctx::background(), programs.path(), &[], None, &input).await;
    assert_eq!(code_of(&refused.unwrap_err()), Code::ProviderUnavailable);

    // One that never ends by itself, and what it started.
    let (programs, mut git) = scripted("/bin/cat /dev/zero & /bin/cat /dev/zero; wait");
    git.max_output = 1000;
    let endless = git.run(&Ctx::background(), programs.path(), &[], None, b"").await;
    assert_eq!(code_of(&endless.unwrap_err()), Code::ProviderUnavailable);
}

#[tokio::test]
async fn a_command_is_killed_with_what_it_started_when_its_time_or_its_work_ends() {
    // The pipes stay open until the last process that holds them is gone, so only a killed group answers.
    let (programs, mut git) = scripted("/bin/sleep 600 & echo started; echo not our ref >&2; wait");
    git.timeout = Duration::from_millis(200);
    let late = git.run(&Ctx::background(), programs.path(), &[], None, b"").await;
    assert_eq!(code_of(&late.unwrap_err()), Code::ProviderUnavailable);

    git.timeout = Duration::from_secs(600);
    let (ctx, cancel) = Ctx::background().with_cancel();
    let (ended, ()) = tokio::join!(git.run(&ctx, programs.path(), &[], None, b""), async { cancel.cancel() });
    let ended = ended.unwrap_err();
    assert_eq!(code_of(&ended), Code::ProviderUnavailable);
    // Whatever git said, a caller that ended asks for nothing else.
    assert!(!ended.has::<Refused>());
}

#[tokio::test]
async fn a_command_of_work_that_had_ended_is_not_started_and_says_nothing_of_git() {
    let (programs, git) = scripted("echo started > started");
    let (ctx, cancel) = Ctx::background().with_cancel();
    cancel.cancel();
    let ended = git.run(&ctx, programs.path(), &["push"], None, b"").await.unwrap_err();
    assert_eq!(code_of(&ended), Code::ProviderUnavailable);
    assert!(!programs.path().join("started").exists());
}

#[tokio::test]
async fn a_failure_is_refused_only_when_git_says_that_the_server_does_not_serve_the_request() {
    let failure = async |said: &str| {
        let (programs, git) = scripted(&format!("echo '{said}' >&2; exit 128"));
        git.run(&Ctx::background(), programs.path(), &["fetch"], None, b"").await.unwrap_err()
    };
    for said in [
        "fatal: remote error: upload-pack: not our ref 1111111111111111111111111111111111111111",
        "error: Server does not allow request for unadvertised object 1111",
        "fatal: Server does not support shallow clients",
    ] {
        let error = failure(said).await;
        assert!(error.has::<Refused>(), "{said}");
        assert_eq!(code_of(&error), Code::ProviderUnavailable, "{said}");
    }
    for said in ["fatal: unable to access 'https://fixture.invalid/': Could not resolve host", ""] {
        let error = failure(said).await;
        assert!(!error.has::<Refused>(), "{said}");
        assert_eq!(code_of(&error), Code::ProviderUnavailable, "{said}");
    }
}
