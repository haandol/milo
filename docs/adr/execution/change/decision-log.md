# Decision Log: execution/change

This document is the **major decision-change history** of the execution/change category. Each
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

## 2026-12-28 — State when planning starts without a decision and what a hold stops

- **Current ADR**: [change](./0001-change.md)
- **Change type**: requirement rule clarification
- **What**: the start of a restoration and the effect of a hold were described only by the contracts of other steps, and a limit was said to leave every change as a Draft or failure evidence → a restoration starts planning on the difference the analysis found, a held or canceled request starts nothing, and an open regular PR at the limit stays as it is.
- **Why**: The business process requires these, and the change contract must state them where the work starts.

## 2026-12-28 — A round without time left records its `after_run` as not run

- **Current ADR**: [change](./0001-change.md)
- **Change type**: requirement rule change
- **What**: `after_run` in every round after Codex → not in a round whose time ended or that was canceled, whose record then says that it did not run.
- **Why**: A hook that starts after the limit would use active time the request no longer has, and a record without the hook could not be told from a profile without it.

## 2026-12-16 — UI test reports that operate the app with a test account

- **Current ADR**: [change](./0001-change.md)
- **Change type**: requirement rule change
- **What**: screen evidence was only still captures of the declared paths, and the evaluation, probe and preview workspaces were all prepared without hooks → in projects with UI tests turned on, the plan sets the screen paths and the roles and names of elements (input for the build and for probe writing), and the evaluator, who does not know the code, writes declarative UI steps in the same call that writes the probes (names instead of account values; 5 tests per evaluation, 30 steps per test, 3 capture steps). The runner prepares a new workspace per side with `after_create`, and in the local app (loopback only) of the base commit and of the candidate, where test accounts were created with `MILO_UI_ACCOUNTS`, it first performs the login declared by the administrator if the test names an account, then runs the steps, and keeps a report with captures per step (16 per evaluation) in Milo. The PR body states only the round, the counts and the location. The result does not change scenario verdicts, regular PR eligibility, the review tier or retry evidence.
- **Why**: For human review of changes that alter the UI, the user required a step-by-step screen report of actually operating the app with a test account. It starts as report-only so that reproducibility can be observed before it is used for verdicts. Tension metric: completion rate on both sides ↔ UI test active time per evaluation, disk usage and the share of requests that ended at a limit.
- **What is now void**: the premise that every workspace in the evaluation step is prepared without hooks (still valid for probes and previews), and the reading that the workspace hook rules apply to every workspace (limited to round workspaces).

## 2026-12-12 — Own loopback for registered checks, output excerpts between turns, and a time limit per check

- **Current ADR**: [change](./0001-change.md)
- **Change type**: requirement rule change
- **What**: registered checks and evaluation probes ran in an empty network with even loopback down → registered checks, evaluation probes and previews use only the loopback that is up in a new network namespace per execution, and still cannot reach any other address. Failure evidence between turns was only the check name, result and summary, without check output → for each check that did not pass, an excerpt of the end of its output (4,000 UTF-16 code units per check, 16,000 in total) is added as untrusted data, but it is not kept in round results, the canonical state or logs. A registered check could use all the time left in the round → each check has a time limit, 15 minutes by default and 1 second to 60 minutes through the definition, and a check that reaches its limit is recorded as a failure with its whole process tree stopped, and the round continues.
- **Why**: Chosen by the operator before putting Milo on a production repository. Tests that open a loopback server inside their own process all failed and could not be registered even though that is not an external network, the next turn did not know which test had failed, and one hung check used all the remaining time of the round.
- **What is now void**: the premise that the network of registered checks and evaluation probes has no loopback either, and the rationale that when a check that prints a test secret fails, its output is not in the next turn's input (the output excerpt now goes to the next turn, and the guarantee that it holds no secret comes from the isolation that keeps checks from reaching secrets and credentials).

## 2026-12-08 — Cumulative token limit per request

- **Current ADR**: [change](./0001-change.md)
- **Change type**: requirement value change
- **What**: a request's only limits were rounds (default 20) and cumulative active time (default 240 minutes), with no token ceiling → all model-calling work of a request shares a cumulative token limit (default 40,000,000 total tokens; 1 to 200,000,000 through the profile's `limits.tokens`), and when it is reached the request ends like an existing limit exhaustion, without new work or rounds. Tokens of work whose usage could not be recorded cannot be counted, and a request that lacks the usage of work that produced a model result does not start a new round. As a tension metric, the share of requests that ended at the token limit is viewed next to task completion rate ↔ cost.
- **Why**: Chosen by the operator before production use. Rounds and active time alone put no ceiling on the model cost of one request.
- **What is now void**: the premise that rounds and cumulative active time are a request's only limits.

## 2026-12-04 — Bootstrap changes for projects without checks

- **Current ADR**: [change](./0001-change.md)
- **Change type**: requirement rule change
- **What**: without registered checks, no change could produce a result → a change in a project without registered checks has its scenarios judged only by the execution evidence of the evaluation, is published as a bootstrap Draft PR, and is merged by a person. Regular PR eligibility and Milo merges still require registered checks to pass.
- **Why**: The user decided that a new project's first PR brings in its checks, CI and factory definition, which are registered through the existing adoption flow after the merge.

## 2026-12-01 — Declared language tools

- **Current ADR**: [change](./0001-change.md)
- **Change type**: requirement rule change
- **What**: only the tools in the execution image were used → the runner gets the language tools declared in the factory definition through mise and uses them in hooks, registered checks, evaluation probes and previews alike.
- **Why**: Projects that need language tools missing from the execution image must also be able to become factories, and evaluation workspaces, which run without hooks, also need language tools.

## 2026-11-30 — Evaluation judges only the approved expected results

- **Current ADR**: [change](./0001-change.md)
- **Change type**: requirement rule change
- **What**: the scope of what test methods and probes judge was not defined → a test method adds no verdict condition that is not in the approved scenario, a probe judges only what the expected result and the criteria define (it does not judge wording, format, order or extra values that are left open, and its result does not vary with time, execution order or random values), and for a failure caused by a condition that is not in the expected result, the evaluation agent chooses re-plan, not re-build.
- **Why**: The user decided to apply to Milo's evaluation the evaluation writing and judging criteria that treat excessive constraints and unstable verdicts as defects of the evaluation itself. A verdict narrower than the contract fails a correct candidate and makes re-build fit the implementation to the evaluation method.
- **What is now void**: probes that failed a correct candidate over wording, format or order that was left open, and re-build for such failures.

## 2026-11-29 — Leaving regression tests, evaluating variant inputs, and stopping when the same failure repeats

- **Current ADR**: [change](./0001-change.md)
- **Change type**: requirement rule change
- **What**: the build was not required to add tests, and evaluation probes were kept only outside the PR → a build that has changed behavior and changed a non-documentation file goes to evaluation only if it leaves at least one test file that did not exist in the base commit (otherwise it is rebuilt with that evidence; a new test file is in scope even outside the business paths). Evaluation probes used only scenario inputs → they also check variant inputs the build has not seen and rejection cases. Failures were rebuilt up to the limit (default 20 rounds) → 3 consecutive rounds with the same failure evidence in the same plan revision stop the run regardless of the remaining limit.
- **Why**: The user compared Milo with other software factories (which leave a test with every change, block regressions before release, and give up after the same deterministic failure happens 3 times) and asked for improvements. After a merge, the repository had no test to protect the new behavior; the build receives the scenario inputs, so hard-coding could not be filtered out; and the same failure used up the whole limit. Tension metrics: satisfying the requirement with empty tests (number of changes whose new tests did not run in the registered checks) and stopping too early (number of stopped runs that a person continued to a pass).
- **What is now void**: the path by which a change with changed behavior became a regular PR without a test, probes that judged with a single scenario input, and exhausting the limit on the same failure.

## 2026-11-29 — The control step that follows the work judges stalls

- **Current ADR**: [change](./0001-change.md)
- **Change type**: architecture
- **What**: the model process supervisor in the work session measured the stall time and stopped itself → the work session only answers status queries with how long the running model process has produced no output, and the control step that follows the work judges with the fixed stall time and sends the stall instruction. A status query that goes unanswered for the whole stall time is also treated as a stall and the work is stopped (only time actually queried counts). If termination is confirmed, the round is a stalled round; if it is not confirmed within 30 seconds, the outcome needs confirmation.
- **Why**: The user decided that the work session focuses on the work, and that judging and stopping long-running work, such as stalls, belongs to a control step outside the loop. When the work session itself hung or disappeared, a timer measured inside it left nobody to stop the work until the cumulative active limit (240 minutes) or the execution platform's maximum lifetime (8 hours). For the ambiguous parts, following the criterion of implementing Symphony natively on AWS, Milo adopted Symphony's arrangement in which the orchestrator's run orchestration judges stalls. Tension metric: to expose cases in which failed status queries cut off healthy work as stalled, the number of stalled rounds judged as unresponsive is viewed as well.
- **What is now void**: the timer by which the work session received the stall time and measured it itself, and following an unresponsive work session up to the cumulative active limit.

## 2026-11-26 — When a stop whose notification was lost is judged

- **Current ADR**: [change](./0001-change.md)
- **Change type**: requirement rule change
- **What**: termination within 30 seconds after a stop or deadline was guaranteed regardless of lost notifications → if every notification of that stop is lost, within 30 seconds of the judgment in the next tick.
- **Why**: Aligned with the user's same-day decisions (platform/runtime, execution/operations) that changed orchestration to ticks at the project polling interval.
- **What is now void**: the reading that 30 seconds from the time of the stop are guaranteed even for a stop that lost every notification.

## 2026-11-26 — Plan → build → evaluate steps and evaluation that does not know the code

- **Current ADR**: [change](./0001-change.md)
- **Change type**: core algorithm change
- **What**: within one round, after the build, the evaluator read a copy of the candidate code, wrote probes and also judged with static evidence, and a failure always led to the next round → plan (interface and test method for each scenario) → build → evaluate steps repeat as run steps in the canonical state, the evaluator receives only the plan, without code, to write probes, and on failure chooses re-build or re-plan (at most 3 per request). Probes are fixed per plan revision, not for the whole run, and a scenario without execution evidence is accepted as having no execution evidence after re-plan, instead of being judged by static evidence.
- **Why**: The user required the plan → build → evaluate structure of long-running agents. The test must not follow the implementation, so the test method is set before the build and an evaluation that does not know the code tests with only the interface and the test method. The user chose automatic adoption of plans, 3 re-plans, a human review tier for no execution evidence, and canonical records of the steps.
- **What is now void**: static evidence verdicts in the independent evaluation, probes fixed for the whole run, and evaluation in which the evaluator reads the candidate code.

## 2026-11-25 — Preparing evaluation and probe workspaces

- **Current ADR**: [change](./0001-change.md)
- **Change type**: requirement rule change
- **What**: whether hooks run in evaluation, probe and preview workspaces was undecided → they run in a new workspace without hooks, and the evaluator uses only probes that run without installed dependencies.
- **Why**: The user adopted the current implementation after the implementation review. Evaluation and probes are separated from the caches and hook results of the change workspace so that results on the base commit side are not affected by the change rounds.

## 2026-11-24 — Carrying the workspace over between rounds

- **Current ADR**: [change](./0001-change.md)
- **Change type**: algorithm + requirement rule change
- **What**: there was no contract for the next round's starting point (the change of the previous round was carried over as is, so even an out-of-scope result could become the starting point for resuming) → only in-scope results accepted by the control service are kept as checkpoints, and the next round starts on top of them (after a PR, from the confirmed PR head). Rounds of the same request reuse the workspace in session storage as a cache only when it matches the starting point. `after_create` ran every round → only when the workspace is created or recreated.
- **Why**: A request that does not finish within the turns of one round completes only if accepted progress is carried over, and an out-of-scope result must not carry over to the next round. Session storage is a Preview feature and is emptied on deployment, so it is used only as a cache, not as the canonical state.

## 2026-11-23 — Conversation continuity within a round, and workspace hooks

- **Current ADR**: [change](./0001-change.md)
- **Change type**: requirement rule change
- **What**: Codex ran once per round → up to 20 turns in the same conversation within a round, passing only check failure evidence between turns. No hooks → hooks run in an isolated environment with public internet access through a filtering proxy. Stall time fixed at 5 minutes → default 5 minutes, 1 to 30 minutes through the operating settings.
- **Why**: The user decided to limit conversation continuity to within a round, and to introduce hooks with isolation and network access.

## 2026-11-23 — Higher execution limits, stall detection and screen evidence

- **Current ADR**: [change](./0001-change.md)
- **Change type**: requirement value change
- **What**: 3 rounds including the first, 30 active minutes, 2 runs per installation and 1 writer per repository → 20 rounds, 240 active minutes, installation concurrency set by the operator (default 10) and 1 writer per logical change. Stall detection after 5 minutes without output and preview screen captures are added.
- **Why**: The user chose Symphony-level throughput. Finite limits are kept, and cost is adjusted with operator settings.

## 2026-11-23 — Independent evaluation that executes, and retries with confirmed failure evidence

- **Current ADR**: [change](./0001-change.md)
- **Change type**: algorithm
- **What**: a read-only verifier in the same workspace judged scenarios by reading the code and check receipts, and a retry received the change agent's previous summary → a separate evaluation session fixes evaluation probes per scenario and the runner executes them on the base commit and the candidate change; a scenario is judged with execution evidence when changed behavior fails before the change and passes after it, and when preserved behavior passes on both sides. Without execution evidence, it is marked separately as static evidence. A retry receives the failure evidence confirmed by the control service.
- **Why**: Tests written by the change agent itself and code reading alone cannot single out tests that always pass, and a retry that receives only its own summary repeats the same failure.

## 2026-11-13 — Requiring an approved decision for request statement rules

- **Current ADR**: [change](./0001-change.md)
- **Change type**: requirement rule change
- **What**: all work needed a realization basis in an approved ADR of the repository → a rule or handoff based only on a request statement uses the current approved decision that includes its scope as the realization basis.
- **Why**: A new business rule has no contract in the repository before decision confirmation, so the requirement owner's exact decision confirmation is used as the approval boundary for code work.

## 2026-11-10 — Settle the source scope on GitHub

- **Current ADR**: [change](./0001-change.md)
- **Change type**: requirement rule change
- **What**: a pilot scope of five event providers and two source providers → a scope of four event providers and GitHub. The same 10 requests, the 80% hypothesis target and the condition that failures are included are kept.
- **Why**: The user confirmed that the pilot proceeds with GitHub and does not use GitLab.

## 2026-11-09 — Reflect the business boundary and iterative improvement contracts

- **Current ADR**: [change](./0001-change.md)
- **Change type**: requirement rule change
- **What**: execution centered on fixed documents and registered development checks → execution that binds business boundaries and workflows to the run conditions and confirms regular PR eligibility with the actual change and the required business scenarios.
- **Why**: Having passed on the business model does not establish that the code realizes its rules.
