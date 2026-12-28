# Decision Log: platform/observability

This document is the **major decision-change history** of the platform/observability category. Each
ADR body describes only the current state, while the timeline of "what changed and why"
accumulates here, newest first. Git preserves the individual diffs.

The current Purpose, all still-valid Decision Drivers, adopted choice, rationale,
and requirement contract remain together in the ADR body. Reading this log is
optional for understanding the current decision.

<!-- Rules:
  - Reverse order (newest first). Major changes only — replacing the adopted alternative,
    inverting a Driver, a core algorithm/architecture change, a bug fix that changes
    behavior, a requirement value change, a requirement rule change (allowed set added or
    removed, mandatory → optional, a permission change, a forbidden transition allowed),
    a supersede, and retirement with no replacement.
    Minor items (correcting implementation facts, renaming an enum identifier, refining
    boundary wording, rephrasing) are not recorded — Git preserves them. For the criteria
    see authoring-rules.md "What to log — minor vs major".
  - Never duplicate the current state (that is the ADR body's job) — the currently valid
    requirements live in the ADR body, so do not copy them here. No implementation
    constants or field tables. But for a transition where a requirement value or rule
    changed, write it on the "What" line as old → new (that is the content of the transition).
    This log and the ADR's Alternatives section are the only places where a replaced
    identifier or previous value should be named for comparison.
    A reason that explains this transition and still supports the current choice
    also belongs in the ADR's current Purpose, Drivers, or adoption rationale.
    Do not remove it from the body merely because it appears on this log's "Why" line.
  - Never reference the PRD (ALPS).
  - Never embed an ADR number in the prose — point at it only through the single
    "Current ADR" link.
  - This file is a convention file — it is not registered in .mapping.json and
    adr-structure-lint does not check it (it is not enumerated as an ADR because it does
    not start with NNNN-).
  - Replace the example entry below with real content when recording the first major transition. -->

## 2026-12-28 — Give the dashboard as data

- **Current ADR**: [observability](./0001-observability.md)
- **Change type**: requirement rule change
- **What**: a dashboard screen with a canvas of the workflow → the management API gives the workflow, progress and metrics, and the screen specification describes how a screen draws them.
- **Why**: The user decided that Milo ships no management screen and that each user has one built from the API's document and specification.

## 2026-12-08 — Daily token gauges and two alarms

- **Current ADR**: [observability](./0001-observability.md)
- **Change type**: requirement rule change
- **What**: The scheduled dispatcher pass also writes the installation's token usage of the last 24 hours (`DailyTokens`) and its ceiling (`DailyTokenLimit`) as factory gauges, and two alarms are added, `daily-tokens-near-limit` (at least 80% of the ceiling) and `daily-tokens-at-limit` (at or above the ceiling) (one 5-minute period, missing data is unknown, the same alarm topic). Number of installation alarms 16 (17 with the canary) → 18 (19 with the canary).
- **Why**: Chosen by the operator before going into production. New assignment stops when the installation token ceiling is reached, so the operator must know before that.
- **What is now void**: the scope in which the factory gauges are only in progress, outcomes needing confirmation, consecutive infrastructure failures and the canary.

## 2026-12-08 — Canary cost lines also mark the canary's child and discovery requests as canary

- **Current ADR**: [observability](./0001-observability.md)
- **Change type**: requirement rule change
- **What**: The canary flag of a `run.cost` line is true only when the run's request itself has the canary mark → it is true when the request or an ancestor request (the original request of a split or a discovery, following the parent links for a finite number of steps and safely with cycles) is a canary.
- **Why**: Approved by the user. When a canary request was split or produced discovery work, the run costs of those child requests mixed into the operations guide's 'excluding canary' query. Canary cleanup already ends the child and discovery requests together as canary work.
- **What is now void**: the reading that the canary flag looks only at the mark of the run's one request.

## 2026-12-08 — Merge API throttles into the API error alarm

- **Current ADR**: [observability](./0001-observability.md)
- **Change type**: requirement rule change
- **What**: The API error alarm (`go-api-errors`) watches only the API Lambda's `Errors` → it watches the sum of the same function's `Errors` and `Throttles` through metric math and alarms when the sum is at least 1 in two of three 5-minute periods (the threshold, periods, treatment of periods without data and status as a rollback trigger are unchanged). The rest of the AWS recommended alarms (the duration of the API and conductor step Lambdas, AgentCore system errors and throttles of the Code Runtime) are not added. The number of installation alarms stays 16 (17 with the canary).
- **Why**: User decision (2026-12-08). In a comparison with the AWS recommended alarms, only API throttles were watched by no alarm. A Lambda invocation that times out is already counted in `Errors` and is reported by the error alarms and the conductor execution failure alarm, and Milo classifies AgentCore throttles and failures as infrastructure failures and retries them, with the repeated infrastructure failure alarm reporting them when they affect work. Separate alarms would therefore report the same outage twice, and a transient error that passes with a retry needs no action.
- **What is now void**: the scope in which only errors of the API Lambda are watched by an alarm.

## 2026-12-08 — One root span per run

- **Current ADR**: [observability](./0001-observability.md)
- **Change type**: requirement rule change
- **What**: In a run's trace, the execution segment spans and the rounds' `invoke_agent` spans each sit without a parent (several roots) → one root span, whose identifier is determined by the run identifier alone, covers the time from the run's creation to its end, and the execution segment spans and `invoke_agent` spans are its child spans (`chat` stays under `invoke_agent`). Every record that ends the run sends the root with the same identifier up to that end (it is sent again when the run ends again after a resume), and it counts toward the number of sent spans. Its attributes use only existing keys (project, work type, result). The trace of a tier criteria validation is unchanged.
- **Why**: Approved by the user. When one run's trace has several roots, Omni's application map does not connect the call relationships between components. Sending it only at the run's first end would require adding a mark to the canonical state that the run has ended before, so sending it with the same identifier at every end was chosen.
- **What is now void**: the structure in which a run's spans are only the execution segment spans, and the recorded TypeScript replay expectations that followed that structure (execution segment and `invoke_agent` spans have no parent, and the export at a run's end contains no root span and does not count it).

## 2026-12-08 — Agent traces carry only metadata, without content

- **Current ADR**: [observability](./0001-observability.md)
- **Change type**: adopted alternative replaced, requirement rule change
- **What**: Model call spans carry the content of new messages and tool calls with secrets removed (4,000 characters per message, up to 16 attributes of 16,000 characters per side, 8 million characters per round) → they carry only metadata. The metadata is the role and order of each message and the type and length of its parts, the name and call identifier of a tool call, the exit code of a tool response (only when reported), and the changed file paths and the added and removed line counts of a patch tool call (only the length when it cannot be parsed); one side is up to 16,000 characters in one attribute. The trusted model gateway carries no content from the moment it records, so the model call records in the work objects have no content either. The 7-day deletion of work objects stays as it is, because they contain the inputs and results of rounds. Model, tokens, duration, failure and the exclusion of reasoning are the same.
- **Why**: User decision. A single span with content grew to about 510,000 characters, exceeding the X-Ray OTLP limit of 200 KB per span, and moved file contents, generated code and command output into operational data. For debugging, the call order, tools, sizes, exit codes and changed files are enough.
- **What is now void**: the earlier user decision that Omni's agent traces carry model inputs and outputs and tool call content, and the replay expectation of the recorded TypeScript agent traces that followed that content (the bytes of the message attributes).

## 2026-12-08 — A cost estimate per run, frozen at the unit prices of its end

- **Current ADR**: [observability](./0001-observability.md)
- **Change type**: requirement rule change
- **What**: Run cost is only tokens and active time (no amount, cached input tokens not recorded) → with four unit prices as installation parameters (input, cached input and output tokens in USD per 1 million tokens, Code Runtime in USD per hour, empty by default), the write that ends a run computes the amount and freezes it with the unit prices in the run record (frozen again when the run ends again after a resume; "no unit price" when any unit price is missing), cached input tokens are added to run usage, a `run.cost` line is written to the operational log at every run end, and the console's request screen shows the estimated total. Totals per ticket, ADR and project come from Logs Insights queries. Cost is not a condition of anything, and the improvement loop's tension metric cost stays tokens and active time.
- **Why**: The user decided to make cost per ticket and per feature queryable later (C1–C6 approved). Unit prices differ by account and contract, so they cannot be in code, and if past amounts changed after a unit price change they would disagree with past queries, so the amount is frozen at the unit prices of the end. Tension metric: cost per ticket also falls by giving up on hard tickets or cutting rounds, so it is watched together with the work completion rate.
- **What is now void**: the premise that run cost cannot be seen as an amount and cached input is not distinguished from input, and the premise that the API does not write the operational log.

## 2026-12-08 — A factory canary that runs once a day

- **Current ADR**: [observability](./0001-observability.md)
- **Change type**: requirement rule change
- **What**: No means of measuring the factory's normal path (alarms see only component failures and stops) → an installation that names a project with the deployment parameter `CanaryProject` (empty by default, off) sends one fixed canary request per UTC date through that project's normal path, limits and approval rules, and judges it as passed when it becomes a normal PR that passed the registered checks (including required external CI) within 6 hours. After the verdict, the PR is closed without a merge and the branch is deleted, and when the canary fails or cannot start, the `canary-failing` alarm goes off. The canary does not merge or write to the tracker.
- **Why**: The user decided on this installation option after seeing how another team checks its factory with a canary. When people send no work, nobody knows that something in analysis, checks or publication has silently broken. The 6-hour deadline is the default active limit of 240 minutes plus 2 hours for the waiting excluded from active time. Tension metric: outages not missed (days when both the canary and people's work failed) and the canary's own flakiness (days when only the canary failed) are watched together.
- **What is now void**: the premise that the operational alarms cannot detect a broken normal path without people's work.

## 2026-11-29 — Operational alarms and the alarm topic

- **Current ADR**: [observability](./0001-observability.md)
- **Change type**: requirement rule change
- **What**: No operational alarms (telemetry is only evidence for the dashboard) → the installation creates an SNS alarm topic and an optional email subscription (`AlarmEmail`, none by default) and alarms on platform component failures (two of three 5-minute periods) and factory state (no progress for 3 hours, outcomes needing confirmation for 15 minutes, 6 consecutive infrastructure failures, 3 tasks stopped by unanswered reads in 1 hour, 15 minutes of dispatcher silence). The Milo metrics that the alarms watch are written, separately from OTLP, in the Lambda logs with the Embedded Metric Format, and the dispatcher schedule moves to the installation's schedule group. Alarms do not block work.
- **Why**: The user required the necessary alarms. Following Symphony, infrastructure failures are retried endlessly, and a run whose end was not confirmed was in no gauge, so nobody knew. Whether an alarm can be set on OTLP metrics is not confirmed, so EMF, which becomes a metric without new permissions, was chosen. Scheduler metrics exist only per schedule group, so with the default group the failures of other schedules would also be counted. Tension metric: notifications so frequent that they are ignored (the number of alarms that returned to normal without action) and missed outages (the number of outages a person found before an alarm) are watched together.
- **What is now void**: the reading that all of Milo's metrics are sent only through OTLP, and the premise that the dispatcher schedule is `<namespace>-dispatch` in the default schedule group.

## 2026-11-27 — Shared observability resources are created when missing and used when present

- **Current ADR**: [observability](./0001-observability.md)
- **Change type**: requirement rule change
- **What**: The installation owns the span log group (90 days) and Transaction Search, and the operator creates the Omni space in advance → the installation creates any of the three that is missing in the operating Region (spans 90 days), and uses it as is when it exists, without owning it or changing its settings. An existing shared span log group must have a retention period of 1 to 90 days.
- **Why**: In the Tokyo deployment, the span log group and Transaction Search, which are unique in the account, were shared with another system, and the installation failed on a name conflict. The user defined Milo as a harness that goes into any account and chose "create when missing, use when present". The price is that the traces of an installation that uses an existing group may be deleted earlier than 90 days. Tension metric: the abuse of switching the shared group to indefinite retention is prevented by the release verification through the 1-to-90-day condition.
- **What is now void**: the condition that the span log group's retention is always 90 days, and the premise that the operator creates the Omni space by hand.

## 2026-11-26 — The canvas's plan stage and re-plan edge

- **Current ADR**: [observability](./0001-observability.md)
- **Change type**: requirement rule change
- **What**: The stages decision confirmation → code change → … and a retry edge from evaluation to code change → a plan stage is placed between decision confirmation and code change, and a re-plan edge from evaluation to plan is added. Without a runtime report, the run is placed at the stage recorded in the canonical state.
- **Why**: A change run now repeats the plan → build → evaluate stages, so the canvas must show the actual stage and the re-plan.

## 2026-11-26 — A cap of 16 messages per side of a call

- **Current ADR**: [observability](./0001-observability.md)
- **Change type**: requirement value change
- **What**: The cap on the number of messages per side of a call is not in the ADR → at most 16 per side, and beyond that only the most recent messages stay, with a mark that only a part was included.
- **Why**: The implementation review revealed that a call with more than 17 parallel tool calls keeps only some of them. Raising the cap would enlarge the fixed attribute keys and the span size, so the user decided to record the cap.
- **What is now void**: the reading that all messages of one side of a call are included.

## 2026-11-26 — Agent traces that carry only new messages per model call

- **Current ADR**: [observability](./0001-observability.md)
- **Change type**: requirement rule change
- **What**: Each call carries the recent messages, and the content of older calls is dropped when the round budget is full → each call carries only the newly added messages, so most rounds are carried in full, and only a very long round that overflows drops the older content with a mark.
- **Why**: The implementation review reproduced a counterexample in which the content of earlier tool calls was dropped even in an ordinary round of 60 calls. Carrying the conversation history again for every call caused heavy duplication, and the user decided to record only new messages.
- **What is now void**: the recording that carries overlapping history again for every call.

## 2026-11-26 — Agent traces for every work round that calls a model

- **Current ADR**: [observability](./0001-observability.md)
- **Change type**: requirement rule change
- **What**: Agent traces of run rounds → agent traces of every work round that calls a model, including PR review.
- **Why**: The implementation review found a counterexample in which the traces of CI fix, conflict resolution and improvement batch rounds were missing, and the user decided to include PR review work as well.
- **What is now void**: the possible reading that only code change rounds are covered.

## 2026-11-25 — Delete within 7 days the work objects that agent trace content passes through

- **Current ADR**: [observability](./0001-observability.md)
- **Change type**: requirement value change
- **What**: Agent trace content is stored only in CloudWatch (no retention limit for work objects) → it is stored in CloudWatch for 90 days, and the work objects that the content passes through on its way to the control service are deleted within 7 days, both current and previous versions.
- **Why**: The implementation revealed that model call content reaches the control service through the work Runtime's output object, and that this object keeps the original text from before secrets are removed, with its versions, without a limit. Work objects are read only while a round is being followed (at most 8 hours), so the user chose deletion after 7 days.
- **What is now void**: the retention that keeps work objects without a limit.

## 2026-11-25 — Include PRs left to people in the waiting-for-people metric

- **Current ADR**: [observability](./0001-observability.md)
- **Change type**: requirement value change
- **What**: Waiting for people = runs waiting for confirmation, requests waiting for a decision, and PRs waiting for review or short of reviewers → PRs in which Milo left failed required CI or target branch integration to people are added to these.
- **Why**: The user adopted the current implementation after the implementation review. The merge ADR decided that those PRs appear as waiting for a person's confirmation, so the metric counts the same set.

## 2026-11-25 — CloudWatch Omni observability and agent traces

- **Current ADR**: [observability](./0001-observability.md)
- **Change type**: architecture change
- **What**: Sending to the CloudWatch OTLP metric and trace endpoints → the same telemetry appears in the operating Region's CloudWatch Omni space as a service per component and is indexed with Transaction Search. Run rounds are sent as agent traces that carry model inputs and outputs and tool call content with secrets removed (exporting model output forbidden → allowed for agent traces only, reasoning stays forbidden), are kept for 90 days and are read only by those with access to the Omni space. Transaction Search and the Omni space become release conditions.
- **Why**: The user specified operating observability with AWS CloudWatch Omni and decided to put execution content in the traces for agent analysis.

## 2026-11-23 — State snapshot and operational log keys

- **Current ADR**: [observability](./0001-observability.md)
- **Change type**: requirement rule change
- **What**: Only the canvas, the run list and the top metrics → a project status read that returns running and retry-waiting runs, cumulative tokens and run time, and the latest rate limit, and an operational log keyed by request, ticket and session identifiers, are added.
- **Why**: This reflects the run state snapshot and log key conventions that Symphony recommends in the AWS-native implementation.
