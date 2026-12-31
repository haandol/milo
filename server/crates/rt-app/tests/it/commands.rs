//! The two executables.

use std::process::{Command, Output};

/// Runs an executable with nothing but these variables in its environment.
fn run(executable: &str, environment: &[(&str, &str)]) -> Output {
    Command::new(executable).env_clear().envs(environment.iter().copied()).output().unwrap()
}

#[test]
fn a_runtime_without_its_settings_ends_with_a_failure_and_no_detail() {
    let development = env!("CARGO_BIN_EXE_runtime-development");
    for (executable, environment, message) in [
        (env!("CARGO_BIN_EXE_runtime"), &[][..], "AgentCore runtime startup failed.\n"),
        // The settings are complete, but this machine has no image revision.
        (
            env!("CARGO_BIN_EXE_runtime"),
            &[("AWS_REGION", "us-east-1"), ("MILO_JOB_S3_ORIGIN", "https://bucket.s3.us-east-1.amazonaws.com")],
            "AgentCore runtime startup failed.\n",
        ),
        (development, &[], "Development runtime startup failed.\n"),
        (
            development,
            &[("MILO_RUNTIME_MODE", "development"), ("MILO_RUNTIME_CONTROL_TOKEN_FILE", "/nonexistent/token")],
            "Development runtime startup failed.\n",
        ),
    ] {
        let ended = run(executable, environment);
        assert_eq!(ended.status.code(), Some(1), "{executable}");
        assert_eq!(String::from_utf8(ended.stderr).unwrap(), message);
        assert!(ended.stdout.is_empty());
    }
}
