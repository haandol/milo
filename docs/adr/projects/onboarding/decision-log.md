# Decision Log: projects/onboarding

This document is the **major decision-change history** of the projects/onboarding category. Each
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

## 2026-12-12 — Also register GitHub checks skipped on some PRs as required external CI

- **Current ADR**: [onboarding](./0001-onboarding.md)
- **Change type**: requirement rule change
- **What**: Only checks that ran without being skipped on every recent PR that has checks were registered → checks reported as completed (skipped included) on all of those PRs and run on at least one PR are registered. A check that was only skipped on every recent PR is not registered.
- **Why**: The required CI contract now treats a GitHub check that ended as skipped or neutral as a pass, so a check that is skipped when unrelated to the change does not keep a PR waiting either. If such a check is not registered, its failure on a related PR does not enter Milo's merge conditions.

## 2026-12-08 — A TOTP for the agent and a delegated role that denies everything outside working branches

- **Current ADR**: [onboarding](./0001-onboarding.md)
- **Change type**: requirement rule change
- **What**: The agent performed administrator authentication with only the password from the secret → the installation step registers a TOTP for the agent user and keeps the TOTP secret in the same agent secret as the password, and the skill answers the TOTP request with a code made from that secret. The delegated role allowed creating branches, committing, merging branches and deleting across the whole repository → in addition to the same allowance, it explicitly denies actions that change a reference that does not start with `milo/` (or requests that do not state the reference). PR merges are not denied.
- **Why**: Chosen by the operator before production use. The user pool's MFA requirement applies to the whole user pool, so the agent must also pass TOTP. A separate user pool was not chosen because it adds an issuer that the API trusts, and it was recorded that a TOTP in the same secret is not an independent factor. The only boundary that prevented direct writes to the base branch was the branch name check in Milo's code.
- **What is now void**: The premise that the agent secret is a single password, and the scope in which the delegated role can write to every branch of the repository.

## 2026-12-05 — Definition check before push

- **Current ADR**: [onboarding](./0001-onboarding.md)
- **Change type**: requirement rule change
- **What**: Definition files were checked only by the observation after a merge → a pre-push hook that the skill installs in the local clone checks both definition files for errors before a push, with the same parser as the observation, bundled in the plugin, and blocks the push.
- **Why**: The user decided that it must be possible to validate a `MILO.md` change before it goes to the remote. An offline check was chosen so that it works without credentials.

## 2026-12-04 — Define the defaults of the initialization PR

- **Current ADR**: [onboarding](./0001-onboarding.md)
- **Change type**: requirement rule change
- **What**: The initialization PR contained a `MILO.md` with only the checks that passed → it contains a `MILO.md` with the remaining keys filled with defaults and, when absent, also a `.milo/factory/MILO.md` filled with defaults.
- **Why**: The user decided that, like Symphony's `WORKFLOW.md`, the definitions of both loops are filled with defaults and an administrator can edit them.

## 2026-12-04 — First commit of an empty repository

- **Current ADR**: [onboarding](./0001-onboarding.md)
- **Change type**: requirement rule change
- **What**: The skill did not write to the base branch → only in a repository with no commits at all, it creates a first commit with a single README after the operator confirms.
- **Why**: A repository without a base branch can have no connection, baseline or PR. The user decided to make it possible to start a new project with the skill. On the same day, the skill came to take an installation namespace and handle only that installation (following the platform contract that allows multiple installations).
