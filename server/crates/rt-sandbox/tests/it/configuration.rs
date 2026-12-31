//! What Codex is configured with. The settings are the isolation contract of the commands Codex runs.

use rt_sandbox::sandbox::{CodexModel, Effort, Options, Tools, bun_command};

use crate::{bin_path, strings};

/// What a `-c` option sets for the key.
fn setting<'a>(configuration: &'a [String], key: &str) -> &'a str {
    let options = configuration.chunks(2).filter(|option| option[0] == "-c");
    options.map(|option| &*option[1]).find(|value| value.starts_with(&format!("{key}="))).unwrap_or_default()
}

#[test]
fn the_configuration_is_the_isolation_contract() {
    let options = Options { runtime_read_roots: strings(["/opt/codex", "/opt/codex-tools"]), ..Options::default() };
    let tools = Tools { source: "/s".into(), path: vec![bin_path("python", "3.13.1"), bin_path("go", "1.27")] };
    let model = CodexModel { name: "fixture-model", gateway: "http://127.0.0.1:9/v1", effort: Effort::Medium };
    let settings = [
        r#"approval_policy="never""#,
        r#"default_permissions="milo-task""#,
        r#"web_search="disabled""#,
        r#"allow_login_shell=false"#,
        r#"check_for_update_on_startup=false"#,
        r#"analytics.enabled=false"#,
        r#"otel.metrics_exporter="none""#,
        r#"features.apps=false"#,
        r#"features.hooks=false"#,
        r#"features.multi_agent=false"#,
        r#"features.memories=false"#,
        r#"features.plugins=false"#,
        r#"features.remote_plugin=false"#,
        r#"features.skill_mcp_dependency_install=false"#,
        r#"features.network_proxy=false"#,
        r#"features.use_legacy_landlock=false"#,
        r#"history.persistence="none""#,
        r#"projects."/workspace".trust_level="untrusted""#,
        r#"model="fixture-model""#,
        r#"model_reasoning_effort="medium""#,
        r#"model_provider="milo""#,
        r#"model_providers.milo.name="Milo loopback gateway""#,
        r#"model_providers.milo.base_url="http://127.0.0.1:9/v1""#,
        r#"model_providers.milo.wire_api="responses""#,
        r#"model_providers.milo.requires_openai_auth=false"#,
        r#"model_providers.milo.supports_websockets=false"#,
        r#"model_providers.milo.capabilities.remote_compaction="unsupported""#,
        r#"model_providers.milo.request_max_retries=0"#,
        r#"model_providers.milo.stream_max_retries=0"#,
        r#"permissions.milo-task.filesystem={ ":root"="deny", ":minimal"="read", "/tmp"="deny", "/tmp/task"="write", "/codex-state/tmp/arg0-linux"="read", "/workspace"="read", "/workspace/.git"="read", "/workspace/.codex"="read", "/workspace/.agents"="read", "/tools"="read", "/opt/milo-tools"="read", "/usr/local/bin/bun"="read", "/opt/codex"="read", "/opt/codex-tools"="read" }"#,
        r#"permissions.milo-task.network.enabled=false"#,
        r#"shell_environment_policy.inherit="none""#,
        r#"shell_environment_policy.set={ PATH="/opt/milo-tools/installs/python/3.13.1/bin:/opt/milo-tools/installs/go/1.27/bin:/usr/local/bin:/usr/bin:/bin", LANG="C.UTF-8", HOME="/tmp/task", TMPDIR="/tmp/task", TMP="/tmp/task", TEMP="/tmp/task" }"#,
    ];
    let want: Vec<_> = settings.iter().flat_map(|setting| ["-c", *setting]).collect();
    assert_eq!(options.codex_configuration(true, model, Some(&tools)), want);
}

#[test]
fn the_probes_configuration_reaches_nothing_and_may_write_the_workspace() {
    let options = Options { bun_executable: Some("/b/bun \"x\"".to_owned()), ..Options::default() };
    let probe = options.codex_configuration(false, CodexModel::PROBE, None);
    assert_eq!(setting(&probe, "model"), r#"model="probe""#);
    assert_eq!(setting(&probe, "model_reasoning_effort"), r#"model_reasoning_effort="high""#);
    let gateway = r#"model_providers.milo.base_url="http://127.0.0.1:1/v1""#;
    assert_eq!(setting(&probe, "model_providers.milo.base_url"), gateway);
    let filesystem = setting(&probe, "permissions.milo-task.filesystem");
    assert!(filesystem.contains(r#""/workspace"="write""#), "{filesystem}");
    // Without tools no root of theirs is readable, and a path is quoted whatever it holds.
    assert!(filesystem.ends_with(r#""/tools"="read", "/b/bun \"x\""="read" }"#), "{filesystem}");
    let environment = setting(&probe, "shell_environment_policy.set");
    assert!(environment.contains(r#"{ PATH="/usr/local/bin:/usr/bin:/bin", "#), "{environment}");
}

#[test]
fn a_model_catalog_only_adds_its_own_setting() {
    let without = Options::default().codex_configuration(false, CodexModel::PROBE, None);
    let options = Options { model_catalog: Some("/state/catalog.json".into()), ..Options::default() };
    let with = options.codex_configuration(false, CodexModel::PROBE, None);
    assert_eq!(with[..without.len()], without);
    assert_eq!(with[without.len()..], strings(["-c", r#"model_catalog_json="/run/milo/models.json""#]));
}

#[test]
fn milos_own_scripts_run_without_the_repositorys_bun_settings() {
    let command = strings(["/b/bun", "--no-env-file", "--config=/dev/null", "-e", "script"]);
    assert_eq!(bun_command("/b/bun", &["-e", "script"]), command);
    let options = Options { bun_executable: Some("/b/bun".to_owned()), ..Options::default() };
    assert_eq!(options.bun_command(&["-e", "script"]), command);
    assert_eq!(Options::default().bun_command(&[])[0], "/usr/local/bin/bun");
}

#[test]
fn options_are_handed_on_as_json_without_the_defaults() {
    let options = Options {
        codex_executable: "/codex".to_owned(),
        adr_writer_path: "/adr".into(),
        ontology_writer_path: "/ontology".into(),
        ..Options::default()
    };
    let json = r#"{"codexExecutable":"/codex","adrWriterPath":"/adr","ontologyWriterPath":"/ontology"}"#;
    assert_eq!(jsjson::encode(&options).unwrap(), json);
    let full = Options {
        bun_executable: Some("/bun".to_owned()),
        work_root: Some("/work".into()),
        runtime_read_roots: strings(["/opt/codex"]),
        bwrap_executable: Some("/bwrap".to_owned()),
        unshare_executable: Some("/unshare".to_owned()),
        mise_executable: Some("/mise".to_owned()),
        tools_root: Some("/tools".into()),
        model_catalog: Some("/catalog".into()),
        ..options.clone()
    };
    for options in [options, full] {
        let json = jsjson::encode(&options).unwrap();
        assert_eq!(jsjson::decode::<Options>(json.as_bytes()).unwrap(), options);
    }
}
