//! The gate's command where there is no runtime image. In the image it is itself the test.

use std::fs;
use std::process::{Command, Output};

use tempfile::TempDir;

/// The gate's command on a host with nothing on its PATH, and with its temporary files in the directory.
fn gate(directory: &TempDir, codex: Option<&str>) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_runtime-verify"));
    command.env_clear().env("PATH", directory.path().join("bin")).env("TMPDIR", directory.path());
    command.envs(codex.map(|codex| ("MILO_NATIVE_CODEX_EXECUTABLE", codex)));
    command.output().unwrap()
}

#[test]
fn a_failure_names_its_step_and_expectation_or_only_its_code_and_leaves_nothing_behind() {
    for (codex, cause) in [
        (None, "Failed expectation: Pinned Codex must already be installed in the runtime image."),
        (Some(""), "Failed expectation: Pinned Codex must already be installed in the runtime image."),
        (Some("/secret-path/codex"), "Failure: internal_error"),
    ] {
        let directory = TempDir::new().unwrap();
        let output = gate(&directory, codex);
        assert_eq!((output.status.code(), output.stdout.len()), (Some(1), 0), "{output:?}");
        let error = String::from_utf8(output.stderr).unwrap();
        let lines: Vec<&str> = error.lines().collect();
        assert_eq!(lines[0], "Native AgentCore validation failed; no simulated isolation was substituted.");
        assert!(lines[1].starts_with("Stage: configuration after ") && lines[1].ends_with(" ms"), "{error}");
        assert_eq!(lines[2..], [cause]);
        assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 0);
    }
}

#[test]
fn a_host_that_denies_temporary_files_fails_the_gate() {
    let directory = TempDir::new().unwrap();
    let missing = directory.path().join("missing");
    let output = Command::new(env!("CARGO_BIN_EXE_runtime-verify")).env("TMPDIR", missing).output().unwrap();
    assert_eq!(output.status.code(), Some(1));
    let error = String::from_utf8(output.stderr).unwrap();
    assert_eq!(error, "Native AgentCore validation failed; no simulated isolation was substituted.\n");
}
