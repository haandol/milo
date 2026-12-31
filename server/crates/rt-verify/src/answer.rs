//! What the provider answers: a call of the command tool or a job's final answer, as a Responses event stream.

use base::{Result, system_now};
use jsjson::{Object, Value, arr, obj};

use crate::expectation::expected;
use crate::ontology;
use crate::provider::Job;
use crate::scripts::{PROBE_FILE, UI_PROBE_FILE};

/// The command tool that a request offers. The name of a tool in a namespace is `namespace.name`.
pub struct Tool {
    name: String,
    /// Whether it takes its command as `command`, not as `cmd`.
    takes_command: bool,
}

/// The first command tool among those that are offered; None when there is none.
pub fn command_tool(offered: &Value) -> Result<Option<Tool>> {
    let mut tools = Vec::new();
    for tool in objects(offered)? {
        let name = tool.text("name");
        if tool.text("type") == "namespace" {
            let inner = objects(tool.member("tools"))?;
            tools.extend(inner.into_iter().map(|tool| (format!("{name}.{}", tool.text("name")), tool)));
        } else {
            tools.push((name, tool));
        }
    }
    let runs_commands =
        |name: &str| name.contains("exec_command") || name.contains("shell_command") || name.ends_with("shell");
    let tool = tools.into_iter().find(|(name, _)| runs_commands(name));
    Ok(tool.map(|(name, tool)| {
        let parameters = tool.member("parameters").member("properties").as_object();
        Tool { name, takes_command: parameters.is_some_and(|parameters| parameters.has("command")) }
    }))
}

/// The objects of a list; an absent one is empty.
fn objects(list: &Value) -> Result<Vec<&Object>> {
    if list.is_nullish() {
        return Ok(Vec::new());
    }
    let values = expected(list.as_array(), "tools are not a list")?;
    values.iter().map(|value| expected(value.as_object(), "a tool is not an object")).collect()
}

/// One answer of the provider to a job.
pub struct Answer {
    pub job: Job,
    /// Which answer to the job it is, from 1.
    pub number: usize,
}

impl Answer {
    /// Calls the tool with the command.
    pub fn calls(&self, tool: &Tool, command: &str) -> String {
        let arguments = if tool.takes_command {
            obj! { "command" => command, "workdir" => "/workspace" }
        } else {
            // Codex answers the call once its yield time passes, the command still running. The gate's commands must end
            // within the call (a slow host takes seconds to start Bun in the isolation), or the turn ends before the
            // change is written and the round's checks see it half done.
            obj! {
                "cmd" => command, "workdir" => "/workspace", "yield_time_ms" => 30_000, "max_output_tokens" => 200,
            }
        };
        let arguments = arguments.to_json();
        let id = format!("fc_native_{}", self.job.name());
        let item = obj! {
            "id" => &id,
            "type" => "function_call",
            "call_id" => format!("call_native_{}", self.job.name()),
            "name" => &tool.name,
            "arguments" => &arguments,
            "status" => "completed",
        };
        let begun = item.clone().with("status", "in_progress").with("arguments", "");
        let part = |key: &str| obj! { "item_id" => &id, "output_index" => 0, key => &arguments };
        self.stream(
            item,
            begun,
            [
                ("response.function_call_arguments.delta", part("delta")),
                ("response.function_call_arguments.done", part("arguments")),
            ],
        )
    }

    /// Says the text.
    pub fn says(&self, text: &str) -> String {
        let id = format!("msg_native_{}", self.job.name());
        let content = |text: &str| obj! { "type" => "output_text", "text" => text, "annotations" => arr![] };
        let item = obj! {
            "id" => &id,
            "type" => "message",
            "role" => "assistant",
            "status" => "completed",
            "content" => arr![content(text)],
        };
        let begun = item.clone().with("status", "in_progress").with("content", arr![]);
        let part = |key: &str, value: Value| {
            obj! { "item_id" => &id, "output_index" => 0, "content_index" => 0, key => value }
        };
        self.stream(
            item,
            begun,
            [
                ("response.content_part.added", part("part", content("").into())),
                ("response.output_text.delta", part("delta", text.into())),
                ("response.output_text.done", part("text", text.into())),
                ("response.content_part.done", part("part", content(text).into())),
            ],
        )
    }

    /// The events that deliver the item: how it begins, its parts and the whole.
    fn stream<const N: usize>(&self, item: Object, begun: Object, parts: [(&str, Object); N]) -> String {
        let usage = obj! {
            "input_tokens" => 1,
            "output_tokens" => 1,
            "total_tokens" => 2,
            "input_tokens_details" => obj! { "cached_tokens" => 0 },
            "output_tokens_details" => obj! { "reasoning_tokens" => 0 },
        };
        let response = obj! {
            "id" => format!("resp_native_{}{}", self.job.name(), self.number),
            "object" => "response",
            "created_at" => system_now() / 1000,
            "status" => "completed",
            "model" => "milo-native-fixture",
            "output" => arr![&item],
            "usage" => usage,
        };
        let created = response.clone().with("status", "in_progress").with("output", arr![]);
        let mut events = vec![
            ("response.created", obj! { "response" => created }),
            ("response.output_item.added", obj! { "output_index" => 0, "item" => begun }),
        ];
        events.extend(parts);
        events.push(("response.output_item.done", obj! { "output_index" => 0, "item" => item }));
        events.push(("response.completed", obj! { "response" => response }));
        let numbered = events.into_iter().enumerate().map(|(number, (kind, members))| {
            let mut event = obj! { "type" => kind, "sequence_number" => number };
            event.extend(members);
            format!("event: {kind}\ndata: {}\n\n", event.to_json())
        });
        numbered.collect()
    }
}

/// What the job ends with. The checking step of a workflow delivers no candidate.
pub fn final_answer(job: Job, is_checking: bool, bun: &str) -> Object {
    let probe = |file: &str| {
        let probe = obj! { "scenarioId" => "answer-after", "paths" => arr![file], "command" => arr![bun, file] };
        obj! { "probes" => arr![probe] }
    };
    let candidate = obj! {
        "kind" => "change",
        "changes" => arr![],
        "checks" => arr![],
        "summary" => "Native fixture complete.",
        "scopeChanged" => false,
    };
    match job {
        Job::Plan => {
            let scenario = obj! {
                "scenarioId" => "answer-after",
                "interface" => "answer.txt at the repository root holds the stored answer as plain text.",
                "testMethod" => "Read answer.txt with node:fs from the repository root and compare it to after.",
            };
            obj! {
                "scenarios" => arr![scenario],
                "notes" => "No dependency is needed to read the answer.",
                "scenarioProblems" => arr![],
            }
        }
        Job::Probes => probe(PROBE_FILE),
        Job::UiProbes => probe(UI_PROBE_FILE),
        Job::Judge => obj! {
            "next" => "rebuild", "feedback" => "The stored answer is still before; the build must store after.",
        },
        Job::Workflow => {
            obj! { "candidate" => Value::or_null((!is_checking).then_some(candidate)), "artifacts" => arr![] }
        }
        Job::Review => obj! { "kind" => "review", "assessment" => assessment() },
        Job::Ontology => ontology::sound(),
        Job::UnsoundOntology => ontology::unsound(),
        Job::Business | Job::Cancel | Job::Complete => candidate,
    }
}

/// A review that leaves the one observation open, as the fixture has no business scope.
fn assessment() -> Object {
    let finding = obj! {
        "id" => "native-finding",
        "verdict" => "unknown",
        "summary" => "The source scope requires owner confirmation.",
        "contextIds" => arr![],
        "ruleIds" => arr![],
        "handoffIds" => arr![],
        "scenarioIds" => arr![],
        "evidenceIds" => arr!["native-observation"],
    };
    let unknown = |reason: &str| obj! { "status" => "unknown", "reason" => reason };
    obj! {
        "summary" => "Read-only native review observed the fixed evidence.",
        "findings" => arr![finding],
        "impacts" => obj! {
            "ontology" => unknown("Ontology is disabled."),
            "workflow" => unknown("No complete business scope was supplied."),
        },
        "proposals" => arr![],
        "uncertainties" => arr!["Business scope is unavailable in this native fixture."],
    }
}
