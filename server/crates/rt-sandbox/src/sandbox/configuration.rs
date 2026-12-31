//! The configuration every Codex invocation runs with, and the command of Milo's own scripts.

use jsjson::stringify_string as quoted;

use super::{
    BUN_EXECUTABLE, CODEX_LAUNCHER_ROOT, CODEX_PERMISSION_PROFILE, LANGUAGE_TOOLS_ROOT, MODEL_CATALOG_PATH,
    Options, Tools, command_path,
};

/// How much a model process reasons before it answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Effort {
    Medium,
    High,
}

impl Effort {
    pub fn as_str(self) -> &'static str {
        match self {
            Effort::Medium => "medium",
            Effort::High => "high",
        }
    }
}

/// The model Codex asks, and where.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CodexModel<'a> {
    pub name: &'a str,
    /// The base URL of the loopback model gateway.
    pub gateway: &'a str,
    pub effort: Effort,
}

impl CodexModel<'_> {
    /// The probe's: neither the gateway nor the model exists, so it reaches nothing.
    pub const PROBE: CodexModel<'static> =
        CodexModel { name: "probe", gateway: "http://127.0.0.1:1/v1", effort: Effort::High };
}

/// The command that runs one of Milo's own scripts with the Bun `executable`. The working directory is the target
/// repository's, whose `bunfig.toml` names scripts Bun would run first and whose `.env` it would load; the flags keep
/// both out.
pub fn bun_command(executable: &str, args: &[&str]) -> Vec<String> {
    [executable, "--no-env-file", "--config=/dev/null"].iter().chain(args).map(ToString::to_string).collect()
}

impl Options {
    pub(super) fn bun(&self) -> &str {
        self.bun_executable.as_deref().unwrap_or(BUN_EXECUTABLE)
    }

    /// The command that runs one of Milo's own scripts inside the isolation with the mounted Bun ([`bun_command`]).
    pub fn bun_command(&self, args: &[&str]) -> Vec<String> {
        bun_command(self.bun(), args)
    }

    /// The `-c` options every Codex invocation runs with. CLI options override project guidance; repository configuration
    /// can never add tools or permissions. Installed language tools are readable and on the PATH of Codex's commands,
    /// never writable.
    pub fn codex_configuration(
        &self,
        read_only: bool,
        model: CodexModel<'_>,
        tools: Option<&Tools>,
    ) -> Vec<String> {
        let setting = |key: &str, text: &str| format!("{key}={}", quoted(text));
        let roots = tools.map(|_| LANGUAGE_TOOLS_ROOT).into_iter().chain([self.bun()]);
        let roots = roots.chain(self.runtime_read_roots.iter().map(String::as_str));
        let grants = roots.map(|root| format!(r#"{}="read""#, quoted(root))).collect::<Vec<_>>().join(", ");
        let workspace = if read_only { "read" } else { "write" };
        // Codex re-enters its sandbox through its launcher symlinks; configuration and state stay hidden.
        let filesystem = [
            r#"{ ":root"="deny", ":minimal"="read", "/tmp"="deny", "/tmp/task"="write", "#,
            &format!(r#"{}="read", "/workspace"="{workspace}", "#, quoted(CODEX_LAUNCHER_ROOT)),
            r#""/workspace/.git"="read", "/workspace/.codex"="read", "/workspace/.agents"="read", "/tools"="read", "#,
            &format!("{grants} }}"),
        ];
        let environment = [
            &*format!("{{ PATH={}, ", quoted(command_path(tools))),
            r#"LANG="C.UTF-8", HOME="/tmp/task", TMPDIR="/tmp/task", TMP="/tmp/task", TEMP="/tmp/task" }"#,
        ];
        let mut settings = [
            r#"approval_policy="never""#,
            &setting("default_permissions", CODEX_PERMISSION_PROFILE),
            r#"web_search="disabled""#,
            "allow_login_shell=false",
            "check_for_update_on_startup=false",
            // The isolation reaches only the gateway: Codex would otherwise wait five seconds, as each invocation ends, for
            // its own usage report to leave.
            "analytics.enabled=false",
            r#"otel.metrics_exporter="none""#,
            "features.apps=false",
            "features.hooks=false",
            "features.multi_agent=false",
            "features.memories=false",
            "features.plugins=false",
            "features.remote_plugin=false",
            "features.skill_mcp_dependency_install=false",
            "features.network_proxy=false",
            "features.use_legacy_landlock=false",
            r#"history.persistence="none""#,
            r#"projects."/workspace".trust_level="untrusted""#,
            &setting("model", model.name),
            &setting("model_reasoning_effort", model.effort.as_str()),
            r#"model_provider="milo""#,
            r#"model_providers.milo.name="Milo loopback gateway""#,
            &setting("model_providers.milo.base_url", model.gateway),
            r#"model_providers.milo.wire_api="responses""#,
            "model_providers.milo.requires_openai_auth=false",
            "model_providers.milo.supports_websockets=false",
            r#"model_providers.milo.capabilities.remote_compaction="unsupported""#,
            "model_providers.milo.request_max_retries=0",
            "model_providers.milo.stream_max_retries=0",
            &format!("permissions.{CODEX_PERMISSION_PROFILE}.filesystem={}", filesystem.concat()),
            &format!("permissions.{CODEX_PERMISSION_PROFILE}.network.enabled=false"),
            r#"shell_environment_policy.inherit="none""#,
            &format!("shell_environment_policy.set={}", environment.concat()),
        ]
        .map(str::to_owned)
        .to_vec();
        settings.extend(self.model_catalog.as_ref().map(|_| setting("model_catalog_json", MODEL_CATALOG_PATH)));
        settings.into_iter().flat_map(|setting| ["-c".to_owned(), setting]).collect()
    }
}
