# Relationship to OpenAI Symphony

Milo implements the orchestration, execution and integration layers of the Symphony SPEC on AWS managed services. For the trust level, it fills in more strictly what the SPEC leaves to implementations.

| Topic               | Symphony                                                               | Milo                                                                                                 |
| ------------------- | ---------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------- |
| Orchestrator state  | In memory; recovered from the tracker and the file system on a restart | Aurora DSQL canonical state, the current conductor recorded per run, external write intents recorded |
| Workspace           | Reuses a directory per issue                                           | AgentCore session (microVM) per request + bubblewrap; the accepted checkpoint is canonical           |
| Applying a workflow | Applies the repository file immediately                                | Only operating settings immediately, the rest after administrator adoption                           |
| Hooks               | Trusted shell scripts                                                  | Inside the isolated session, public addresses only, through a filtering proxy                        |
| Ticket writes       | The agent writes with provider tools                                   | The control service writes one comment and forward-only transitions                                  |
| End of success      | The handoff state the workflow defines                                 | Decision confirmation, approvals by review tier, merge                                               |
| Remote workers      | SSH host extension                                                     | AgentCore sessions are the execution pool                                                            |
| Orchestration loop  | Resident orchestrator                                                  | Dispatcher passes woken by Scheduler and notifications + Step Functions per run                      |
| Stall judgment      | The orchestrator judges by the time of the last event                  | The conductor step judges by the no-output time that the Runtime reports                             |

The intended differences are in the contracts that the [ADR index](adr/.mapping.json) points to. `MILO.md` is interpreted as Symphony does: an unknown key is ignored without effect, a number outside the range is set to the bound of the range Milo accepts, and the console shows both. A `codex.stall_timeout_ms` of 0 or less turns stall judgment off, and `tracker.required_labels` applies regardless of `active_states` ([Configuration reference](configuration.md)).

## Can I use Symphony's `WORKFLOW.md` as it is?

Mostly. Rename the file to `MILO.md` and the keys Milo accepts apply. Keys that Milo decides in another way, such as the tracker kind, the workspace path and the Codex command, and unknown extension keys appear in the list of ignored keys, and numbers outside Milo's range appear as the adjusted values. A variable in the body other than `issue` and `attempt` is a template error.

## Why AgentCore?

To run generated code in an isolated microVM session per task, and to orchestrate with events, schedules and a state machine per run instead of a resident process. The model is called on Bedrock with the execution role, so generated code never reaches AWS credentials. The rationale is in the `platform/runtime` decision of the ADR index.
