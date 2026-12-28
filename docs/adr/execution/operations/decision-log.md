# Decision Log: execution/operations

This document is the **major decision-change history** of the execution/operations category. Each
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

## 2026-12-28 — Measure the display of a state change without a built-in screen

- **Current ADR**: [operations](./0001-operations.md)
- **Change type**: requirement rule change
- **What**: the 5 seconds at p95 end when Milo's screen shows a change → they end when a screen that reads as the specification says shows it.
- **Why**: The user decided that Milo ships no management screen and that each user has one built from the API's document and specification.

## 2026-12-24 — A write whose response was lost is not confirmed as not applied right away

- **Current ADR**: [operations](./0001-operations.md)
- **Change type**: bug fix that changes behavior
- **What**: only a write still being sent waited 16 minutes, and a write whose response was lost could be confirmed as not applied as soon as a lookup showed nothing → both wait until 16 minutes after the write was last recorded. Confirmations of a write that the lookup shows as applied do not wait.
- **Why**: Model checking of external writes produced a counterexample in which the request took effect after the lookup, so the record said not applied while the change was on the provider. The user decided to fix it.

## 2026-12-23 — Contention on canonical record writes does not end a run

- **Current ADR**: [operations](./0001-operations.md)
- **Change type**: bug fix that changes behavior
- **What**: when canonical record writes failed repeatedly because of contention, the run failed with the same `conflict` as a semantic conflict and publishing stopped → contention is distinguished from conflict, the run is left as it is, and the next control step repeats the same record and publish. A finished model run is not repeated.
- **Why**: Model checking of round recording produced counterexamples in which a single write that lost to other writes several times in a row discarded the result of an already finished round and ended the run as failed, or left a completed run unpublished. The user decided to fix it.

## 2026-12-08 — A 24-hour token ceiling for the whole installation

- **Current ADR**: [operations](./0001-operations.md)
- **Change type**: requirement rule change
- **What**: the only installation-wide limit was the number of concurrent runs → while token usage over the last 24 hours is at or above the ceiling set by the operator (default 400,000,000; deployment parameter `DailyTokenLimit`; install command `--daily-token-limit`; kept when not given), the canonical state check does not start new waiting work, leaves running work as it is, and assigns work again when the window falls. The window is the sum of the cumulative total tokens of runs that are in progress or whose record changed within the last 24 hours.
- **Why**: Chosen by the operator before production use. Even with a limit per request, nothing capped the installation's daily usage when child and discovery requests or a burst of intake piled up.
- **What is now void**: the premise that the installation has no usage ceiling other than the number of concurrent runs.

## 2026-11-26 — When a cancellation or deadline whose notification was lost is judged

- **Current ADR**: [operations](./0001-operations.md)
- **Change type**: requirement rule change
- **What**: termination, or a mark that termination cannot be confirmed, within 30 seconds after a cancellation or deadline was guaranteed regardless of lost notifications → when every notification is lost and the next tick is the first to judge it, within 30 seconds of that judgment.
- **Why**: Decided by the user when orchestration changed to ticks at the project polling interval (the same-day decisions in platform/runtime and requests/intake). The 30 seconds for the case where the notification arrives are unchanged.
- **What is now void**: the reading that 30 seconds from the time of cancellation are guaranteed even for a cancellation that lost every notification.

## 2026-11-26 — Confirming a write that could not be read because of the provider's listing limit

- **Current ADR**: [operations](./0001-operations.md)
- **Change type**: requirement rule change
- **What**: confirmation as applied with an unidentifiable commit was possible only when the effect was visible → it can also be confirmed as applied (commit unidentifiable) when the provider's listing limit prevents reading the PR's commits to the end.
- **Why**: The implementation review reproduced a counterexample in which no confirmation could end the write once commits by people piled up beyond the provider's limit (CodeCommit 100, GitHub 250), and the user decided to allow this confirmation.
- **What is now void**: writes that cannot be ended on a PR that exceeded the limit.

## 2026-11-26 — Confirming an applied write whose commit cannot be identified

- **Current ADR**: [operations](./0001-operations.md)
- **Change type**: requirement rule change
- **What**: when the effect was visible, confirmations as not applied and as rewritten by a person were both rejected → when the effect is visible but the commit cannot be narrowed down to one, it can be confirmed as applied (commit unidentifiable).
- **Why**: The implementation review reproduced a counterexample in which no confirmation could end the write when a person had piled up many commits or when two commits had the same tree, and the user chose this confirmation.
- **What is now void**: applied writes that cannot be ended.

## 2026-11-26 — Confirming a publish that a person rewrote as applied, and a failed lookup right before confirmation

- **Current ADR**: [operations](./0001-operations.md)
- **Change type**: requirement rule change
- **What**: the administrator could confirm only as not applied or terminated → a publish without Milo's tree because a person rewrote the branch can be confirmed as applied (rewritten by a person). If the lookup right before confirmation fails, the confirmation is rejected.
- **Why**: The implementation review reproduced a counterexample in which no confirmation could end a publish after a rebase or force push, and another in which a confirmation during a lookup failure opened a second initialization PR. The user chose to confirm it as applied through a person's change.
- **What is now void**: confirmation while the lookup is failing, and rewritten publishes that cannot be ended.

## 2026-11-26 — Administrator confirmation of external outcomes that never settle

- **Current ADR**: [operations](./0001-operations.md)
- **Change type**: requirement rule change
- **What**: uncertain write outcomes and run terminations waited indefinitely until a lookup confirmed them → they are looked up again periodically, and if they never settle, the administrator checks the provider and confirms them as not applied or terminated (with another lookup right before confirmation and an audit record).
- **Why**: The implementation review reproduced a counterexample in which a write that a lookup cannot settle and a run whose termination was not confirmed permanently held the writes of the same logical task and an installation run slot, and the user chose an administrator confirmation path.
- **What is now void**: an indefinite wait that a person cannot end.

## 2026-11-24 — Checking the current conductor of each run

- **Current ADR**: [operations](./0001-operations.md)
- **Change type**: algorithm
- **What**: a single installation-wide controller lease blocked stale orchestrators → the current conductor of each run is recorded in the canonical state and checked at every control step. Starting a run checks the concurrency limits, the limit of 1 writer and the priority in a canonical state transaction.
- **Why**: Because there is no resident orchestrator, stale writes are blocked per run instead of by a lease.

## 2026-11-23 — Priority, concurrency per state, and infrastructure retry wait

- **Current ADR**: [operations](./0001-operations.md)
- **Change type**: requirement rule change
- **What**: intake order and the installation limit only → starting in ticket priority order, concurrency limits per project and per ticket state, exponential retry wait for infrastructure failures (10 seconds×2^(n−1), at most 5 minutes), and a held state.
- **Why**: Reflects Symphony's selection and retry rules in the AWS-native implementation.

## 2026-11-23 — Raise the execution limits

- **Current ADR**: [operations](./0001-operations.md)
- **Change type**: requirement value change
- **What**: 2 runs for the whole installation, 1 code-writing run per repository, 30 minutes of cumulative active time and 3 rounds → installation concurrency set by the operator (default 10), 1 code-writing run per logical change, 240 minutes of cumulative active time and 20 rounds. The load condition for the screen update p95 of 5 seconds changes to 10 runs.
- **Why**: The user chose Symphony-level throughput. Finite limits and the prevention of duplicate writing are kept.
