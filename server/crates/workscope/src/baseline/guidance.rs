use std::borrow::Cow;
use std::sync::LazyLock;

use cstore::BaselineChangeArtifact;
use domain::FACTORY_PATH;
use regex::Regex;

/// A registered development check as either contract writes it.
pub trait RegisteredCheck {
    /// The program and its arguments.
    fn command(&self) -> &[String];
}

impl RegisteredCheck for cstore::DevelopmentCheck {
    fn command(&self) -> &[String] {
        &self.command
    }
}

impl RegisteredCheck for cruntime::Check {
    fn command(&self) -> &[String] {
        &self.command
    }
}

/// The checks, in order, that the harness guidance does not tell a worker how to run: no given document contains the
/// command in any of its literal spellings. A missing document guides nothing.
pub fn undocumented_checks<C: RegisteredCheck + Clone>(checks: &[C], guidance: &[Option<&str>]) -> Vec<C> {
    let is_documented = |check: &C| {
        let spellings = command_spellings(check.command());
        guidance.iter().flatten().any(|document| spellings.iter().any(|spelling| document.contains(spelling)))
    };
    checks.iter().filter(|check| !is_documented(check)).cloned().collect()
}

/// The ways a guide can spell a registered command: its arguments joined by spaces, plainly or shell-quoted, with the
/// program as registered or by its file name.
fn command_spellings(command: &[String]) -> Vec<String> {
    let registered: Vec<&str> = command.iter().map(String::as_str).collect();
    let mut named = registered.clone();
    if let Some(program) = named.first_mut() {
        *program = program.rsplit('/').next().unwrap_or(program);
    }
    let mut spellings = Vec::new();
    for arguments in [registered, named] {
        let quoted: Vec<Cow<str>> = arguments.iter().copied().map(shell_quoted).collect();
        spellings.extend([arguments.join(" "), quoted.join(" ")]);
    }
    spellings
}

static SHELL_SAFE: LazyLock<Regex> = LazyLock::new(|| js::ascii_pattern(r"^[\w@%+=:,./-]+$"));

fn shell_quoted(argument: &str) -> Cow<'_, str> {
    if SHELL_SAFE.is_match(argument) {
        Cow::Borrowed(argument)
    } else {
        Cow::Owned(format!("'{}'", argument.replace('\'', r"'\''")))
    }
}

/// Whether a path holds what an administrator reviews in a baseline beyond its analysis: the harness and decision
/// documents (an `AGENTS.md` or `AGENTS.override.md` in any directory, `DESIGN.md`, `docs/development.md` and anything
/// under `.codex/`, `.agents/` and `docs/adr/`) and the factory definitions (`MILO.md` and anything under `.milo/`).
/// Codex reads every one of the instruction files as guidance. A baseline reads such a file as existing material, so a
/// change to it the candidate did not propose never shows as a document change or a conflict there.
pub fn reviewed_document(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    matches!(path, "DESIGN.md" | "docs/development.md" | FACTORY_PATH)
        || matches!(name, "AGENTS.md" | "AGENTS.override.md")
        || ["docs/adr/", ".milo/", ".codex/", ".agents/"].iter().any(|directory| path.starts_with(directory))
}

/// What a baseline change is for: Codex's own instruction file, or one of Milo's preparation outputs.
pub fn harness_artifact(path: &str) -> BaselineChangeArtifact {
    if path == "AGENTS.md" { BaselineChangeArtifact::InitInstructions } else { BaselineChangeArtifact::Preparation }
}
