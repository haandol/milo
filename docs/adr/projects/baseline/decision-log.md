# Decision Log: projects/baseline

This document is the **major decision-change history** of the projects/baseline category. Each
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

## 2026-12-12 — Own loopback and per-check time limits for validation checks

- **Current ADR**: [baseline](./0001-baseline.md)
- **Change type**: requirement rule change
- **What**: Each check of the factory definition validation ran on an empty network with even the loopback off, with 15 minutes per check → it runs, like registered checks, on a network that has only its own loopback and within the time limit the definition states for that check (15 minutes when absent).
- **Why**: Chosen by the operator before production repositories were brought in. Registered checks now use their own loopback and per-check time limits, so if validation used different conditions, a check that passed validation could fail in a round, or a check that would pass in a round could be excluded in validation.

## 2026-12-08 — Chosen by the operator before production use: automatically update versions that include human commits

- **Current ADR**: [baseline](./0001-baseline.md)
- **Change type**: requirement rule change
- **What**: Automatic update only when the new version adds to the previously adopted version exactly Milo changes whose merge was confirmed and the candidate has no document changes, conflicts or unconfirmed scope → automatic update whoever created the commits, when the candidate has no document changes, conflicts or unconfirmed scope. However, when a harness or decision document (`AGENTS.md` or `AGENTS.override.md` in any directory, DESIGN.md or `docs/development.md`, under `.codex/` or `.agents/`, under `docs/adr/`) or the factory definition (`MILO.md` or under `.milo/`) changed between the two versions, automatic update happens only when exactly Milo changes were added. An update that includes human commits records the changed paths and is recorded as a different audit action. While administrator adoption is awaited, the ticket comments of unfinished requests show waiting for baseline adoption.
- **Why**: Chosen by the operator before production use. Analysis, decision confirmation, tier assessment and merging all require an adopted baseline of the current base branch version, so in a repository where people also commit, every human hotfix stopped the workflow until an administrator adopted again. The Milo-changes-only condition also guaranteed that harness and decision documents and the factory definition change only through Milo's review, so human changes to those files still go through administrator adoption.
- **What is now void**: The rule that a version including commits other than Milo changes always waits for administrator adoption, and the recorded TypeScript replay expectation that followed that rule (a version in which only business documents changed is not updated when Milo changes do not explain it).

## 2026-12-04 — Define the defaults of the initialization PR

- **Current ADR**: [baseline](./0001-baseline.md)
- **Change type**: requirement rule change
- **What**: The initialization PR contained a `MILO.md` with only the checks that passed → it contains a `MILO.md` with the remaining keys filled with defaults and, when absent, also a `.milo/factory/MILO.md` filled with defaults.
- **Why**: The user decided that, like Symphony's `WORKFLOW.md`, the definitions of both loops are filled with defaults and an administrator can edit them.

## 2026-12-01 — Isolated validation of the factory definition draft

- **Current ADR**: [baseline](./0001-baseline.md)
- **Change type**: requirement rule change
- **What**: Unconfirmed commands were not run → the language tools, installation hook and checks of the factory definition draft are run at the baseline commit with the same isolation as registered checks, only the checks that pass are registered in the candidate, and they are still not run outside that isolation.
- **Why**: Whether a check passes in Milo's isolation is settled only under those conditions, and registering a failing check makes all work of that project fail.

## 2026-11-13 — Automatically create baseline candidates for waiting requests

- **Current ADR**: [baseline](./0001-baseline.md)
- **Change type**: requirement rule change
- **What**: An administrator created and adopted baseline candidates → candidate creation starts automatically when a request is waiting for analysis, and a version that adds only Milo changes whose merge was confirmed to the previously adopted version is updated automatically. Any other adoption is left to an administrator.
- **Why**: If every baseline made outdated by a Milo change that went through approval, checks and a merge had to go through an administrator, the improvement iteration that starts from a business request would not continue without developers and administrators.
