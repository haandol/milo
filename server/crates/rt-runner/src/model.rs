//! Runs Codex in the isolation: a one-shot invocation, or the app-server thread of a modifying round. What a candidate
//! needs from the runner before it counts is here as well.

use std::fs::OpenOptions;
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::time::Duration;

use base::{Error, Result, ResultExt};
use cruntime::{Candidate, RuntimeError, RuntimeSnapshotFile, RuntimeWorkInput, RuntimeWorkResultUsage};
use ctx::Ctx;
use domain::{FACTORY_READ_TIMEOUT_MS, FACTORY_TURNS, Stage};
use jsjson::Value;
use rt_codex::appserver::{self, AfterTurn, Conversation, OnUsage, converse};
use rt_codex::output;
use rt_process::{ExitResult, RuntimeFailure};
use rt_sandbox::sandbox::{
    CodexModel, CodexOptions, CommandOptions, Effort, Mount, SCHEMA_PATH, SessionOptions, WORKSPACE_ROOT,
};
use serde::Serialize;

use crate::failure::failure;
use crate::round::Round;
use crate::{effort, fixed_files};

const ONTOLOGY_CHECK_TIMEOUT: Duration = Duration::from_secs(30);

/// Where an ontology candidate and its validator appear inside the validation's isolation.
const ONTOLOGY_CANDIDATE_MOUNT: &str = "/run/milo/ontology.json";
const ONTOLOGY_VALIDATOR_MOUNT: &str = "/run/milo/ontology-check.mjs";

/// How a model invocation whose end was confirmed ended, and its final answer.
pub(crate) struct Answer {
    pub exit: ExitResult,
    pub text: String,
    pub usage: Option<RuntimeWorkResultUsage>,
}

impl Answer {
    /// The answer of a conversation. A last turn that asked for input answered nothing itself, and `input_requested`
    /// stands for it. An end that was not confirmed is `outcome_unknown`.
    pub fn of_conversation(conversation: Conversation, input_requested: &impl Serialize) -> Result<Answer> {
        if !conversation.exit.terminated {
            return Err(failure(RuntimeError::OutcomeUnknown));
        }
        let Conversation { exit, mut text, usage, .. } = conversation;
        if conversation.input_requested {
            text = jsjson::encode(input_requested)?;
        }
        Ok(Answer { exit, text, usage })
    }

    /// Accepts only a process that ended on its own with exit code 0 and bounded output.
    pub fn require_completed(&self) -> Result<()> {
        require_completed(&self.exit)
    }

    /// The error of an answer that could not be read. A process that failed or was stopped leaves no answer or a cut one,
    /// so its own end is the error, not the answer.
    pub fn unread(&self, malformed: Error) -> Error {
        self.require_completed().err().unwrap_or(malformed)
    }

    /// The conductor step judged the process stalled, and nothing else ended the round.
    pub fn is_stalled(&self, ctx: &Ctx) -> bool {
        self.exit.stalled && !ctx.is_ended()
    }
}

fn require_completed(exit: &ExitResult) -> Result<()> {
    let code = if !exit.terminated {
        RuntimeError::OutcomeUnknown
    } else if exit.aborted {
        RuntimeError::Cancelled
    } else if exit.timed_out {
        RuntimeError::BudgetExhausted
    } else if exit.overflow || exit.code != Some(0) {
        RuntimeError::ToolUnavailable
    } else {
        return Ok(());
    };
    Err(failure(code))
}

impl Round<'_> {
    /// Runs one one-shot Codex invocation in the workspace, answering with the schema. An end that was not confirmed is
    /// `outcome_unknown`.
    pub async fn invoke(
        &self,
        ctx: &Ctx,
        workspace: &Path,
        effort: Effort,
        prompt: String,
        schema: &Value,
        read_only: bool,
    ) -> Result<Answer> {
        let schema_path = self.root.join("schema.json");
        write_private(&schema_path, &jsjson::stringify(schema)?).context("write the answer schema")?;
        let mut args =
            ["exec", "--ignore-user-config", "--ignore-rules", "--ephemeral", "--json", "--skip-git-repo-check"]
                .map(str::to_owned)
                .to_vec();
        args.extend(self.codex_configuration(read_only, effort));
        args.extend(["-C", WORKSPACE_ROOT, "--output-schema", SCHEMA_PATH, "-"].map(str::to_owned));
        let options = CodexOptions {
            timeout: self.remaining(ctx)?,
            watch: self.watch.clone(),
            read_only,
            schema_path: Some(schema_path),
            input: prompt,
            tools: self.tools.clone(),
        };
        let mut exit = self.options.isolation.codex(ctx, workspace, &args, options).await?;
        if !exit.terminated {
            return Err(failure(RuntimeError::OutcomeUnknown));
        }
        let output = output::parse(&std::mem::take(&mut exit.stdout));
        Ok(Answer { exit, text: output.text, usage: output.usage })
    }

    fn codex_configuration(&self, read_only: bool, effort: Effort) -> Vec<String> {
        let model = CodexModel { name: &self.options.model, gateway: &self.options.gateway_url, effort };
        self.options.isolation.options().codex_configuration(read_only, model, self.tools.as_ref())
    }

    /// Runs the modifying Codex of a round: one `codex app-server` thread in the isolation and configuration of the
    /// one-shot invocation, kept alive across the round's turns and always stopped before this answers. The turn limit
    /// and response wait pinned at dispatch apply; `after_turn` runs the runner's own checks.
    pub async fn converse(
        &self,
        ctx: &Ctx,
        workspace: &Path,
        thread: Thread<'_>,
        after_turn: &mut dyn AfterTurn,
    ) -> Result<Conversation> {
        let mut args = vec!["app-server".to_owned()];
        args.extend(self.codex_configuration(false, effort::of_stage(thread.work.run.kind)));
        let (isolation, tools, timeout) = (&self.options.isolation, self.tools.clone(), thread.timeout);
        let execution = thread.work.run.execution.as_ref();
        let max_turns = execution.map_or(FACTORY_TURNS.default, |execution| execution.max_turns);
        let read_timeout = execution.map_or(FACTORY_READ_TIMEOUT_MS.default, |execution| execution.read_timeout_ms);
        converse(
            ctx,
            appserver::Options {
                open: Box::new(move |ctx, on_stdout| {
                    Box::pin(async move {
                        let options = SessionOptions { timeout, on_stdout, tools };
                        isolation.codex_session(&ctx, workspace, &args, options).await
                    })
                }),
                prompt: thread.prompt,
                output_schema: Some(thread.schema),
                max_turns,
                watch: self.watch.clone(),
                read_timeout: Duration::from_millis(read_timeout.try_into().unwrap_or(0)),
                deadline: self.deadline(),
                after_turn,
                on_usage: Some(thread.on_usage),
                now: None,
            },
        )
        .await
    }

    /// Sets what the runner knows and the model's answer leaves to it: the coverage of every fixed file and the version
    /// of the tool that prepared the candidate.
    pub fn complete(&self, candidate: &mut Candidate, files: &[RuntimeSnapshotFile]) {
        let readiness = &self.options.readiness;
        match candidate.kind {
            Stage::Baseline => {
                let coverage = candidate.coverage.take().unwrap_or_default();
                candidate.coverage = Some(fixed_files::cover(coverage, files));
                candidate.tool_version = readiness.adr_writer.clone();
            }
            Stage::Ontology => candidate.tool_version = readiness.ontology_writer.clone(),
            Stage::Analysis | Stage::Decision | Stage::Change | Stage::Review => {}
        }
    }

    /// Checks an ontology candidate with the runner's validator in a read-only isolation; one it does not find valid is
    /// `invalid_input`.
    pub async fn validate_ontology(&self, ctx: &Ctx, workspace: &Path, candidate: &Candidate) -> Result<()> {
        let validator = self.options.ontology_validator.as_ref();
        let validator = validator.ok_or_else(|| failure(RuntimeError::ToolUnavailable))?;
        let path = self.root.join("ontology.json");
        write_private(&path, &jsjson::encode(candidate)?).context("write the ontology candidate")?;
        let isolation = &self.options.isolation;
        let command = isolation.options().bun_command(&[ONTOLOGY_VALIDATOR_MOUNT]);
        let options = CommandOptions {
            timeout: self.remaining(ctx)?.min(ONTOLOGY_CHECK_TIMEOUT),
            read_only: true,
            mounts: vec![
                Mount::read_only(path, ONTOLOGY_CANDIDATE_MOUNT),
                Mount::read_only(validator, ONTOLOGY_VALIDATOR_MOUNT),
            ],
            ..CommandOptions::default()
        };
        let exit = isolation.command(ctx, workspace, &command, options).await?;
        require_completed(&exit).map_err(|error| match RuntimeFailure::code_of(&error) {
            // The validator that ran and failed refused the candidate.
            Some(RuntimeError::ToolUnavailable) => failure(RuntimeError::InvalidInput),
            _ => error,
        })?;
        let answer = jsjson::parse(&exit.stdout).unwrap_or(Value::Undefined);
        if answer.member("valid").as_bool() == Some(true) {
            Ok(())
        } else {
            Err(failure(RuntimeError::InvalidInput))
        }
    }
}

/// What a modifying conversation works on.
pub(crate) struct Thread<'t> {
    pub work: &'t RuntimeWorkInput,
    pub prompt: String,
    pub schema: Value,
    /// How long the session may run.
    pub timeout: Duration,
    /// Receives the thread's usage as it is known, also of a conversation that ends with an error.
    pub on_usage: OnUsage,
}

/// Writes a file only the runtime's own user may read, in place of one an earlier step wrote.
fn write_private(path: &Path, content: &str) -> io::Result<()> {
    let mut file = OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(path)?;
    file.write_all(content.as_bytes())
}
