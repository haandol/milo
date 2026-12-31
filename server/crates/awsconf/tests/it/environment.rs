//! The configuration of an environment. A process has one environment, so each case is a process of its own: this test
//! program again, running only the ignored test that prints what it loaded.

use std::process::Command;

use awsconf::ProvideCredentials;

#[tokio::test]
#[ignore = "run by the other tests in an environment of their own"]
async fn printed() {
    let region = std::env::var("CALLERS_REGION").ok();
    let config = awsconf::load(region.as_deref()).await;
    let id = match config.credentials_provider().unwrap().provide_credentials().await {
        Ok(credentials) => credentials.access_key_id().to_owned(),
        Err(_) => "none".to_owned(),
    };
    println!("\nloaded {} {id}", config.region().map_or("nowhere", |region| region.as_ref()));
}

/// What is loaded with these variables and this shared configuration file: the Region and the access key's id.
fn loaded(variables: &[(&str, &str)], shared: &str) -> String {
    let directory = tempfile::tempdir().unwrap();
    let file = directory.path().join("config");
    std::fs::write(&file, shared).unwrap();
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "environment::printed", "--ignored", "--nocapture"])
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("AWS_CONFIG_FILE", &file)
        .env("AWS_SHARED_CREDENTIALS_FILE", directory.path().join("none"))
        .env("AWS_EC2_METADATA_DISABLED", "true")
        .envs(variables.iter().copied())
        .output()
        .unwrap();
    let output = String::from_utf8(output.stdout).unwrap();
    let line = output.lines().find_map(|line| line.strip_prefix("loaded ")).unwrap_or_else(|| panic!("{output}"));
    line.to_owned()
}

const PROFILES: &str = r#"
[default]
region = eu-west-1
aws_access_key_id = default-id
aws_secret_access_key = a-key

[profile process]
region = eu-west-2
credential_process = echo '{"Version": 1, "AccessKeyId": "process-id", "SecretAccessKey": "a-key"}'
"#;

#[test]
fn variables_go_before_the_profile_and_the_callers_region_before_both() {
    let keys = [("AWS_ACCESS_KEY_ID", "variable-id"), ("AWS_SECRET_ACCESS_KEY", "a-key")];
    assert_eq!(loaded(&keys, PROFILES), "eu-west-1 variable-id");
    assert_eq!(loaded(&[("AWS_REGION", "us-west-2")], PROFILES), "us-west-2 default-id");
    let regions = [("AWS_REGION", "us-west-2"), ("CALLERS_REGION", "ap-northeast-2")];
    assert_eq!(loaded(&regions, PROFILES), "ap-northeast-2 default-id");
}

#[test]
fn a_profile_can_name_a_process_that_prints_credentials() {
    assert_eq!(loaded(&[("AWS_PROFILE", "process")], PROFILES), "eu-west-2 process-id");
}

#[test]
fn an_environment_without_anything_has_no_region_and_no_credentials() {
    assert_eq!(loaded(&[], ""), "nowhere none");
}
