# Decision Log: projects/profile

This document is the **major decision-change history** of the projects/profile category. Each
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

## 2026-12-28 — An improvement build keeps the product's hook time limit

- **Current ADR**: [profile](./0001-profile.md)
- **Change type**: requirement rule change
- **What**: The hook time limit of an improvement build, unrecorded → the product Milo loop's active value unless the factory Milo loop definition states one other than the default.
- **Why**: The definitions Milo writes state every default, so a stated default cannot be told from a choice, and it must not shorten the time the product's own hooks need.

## 2026-12-16 — UI test configuration keys

- **Current ADR**: [profile](./0001-profile.md)
- **Change type**: requirement rule change
- **What**: The front matter accepted settings only up to the preview → UI tests (`uiTest`: at most 5 non-secret test accounts, a seed command, a seed time limit of 1 to 300 seconds with a default of 60 seconds, and an optional login declaration) are accepted as a Milo key. Declaring them without a preview is a definition error (administrator revisions included), and they are ignored and shown in a factory loop definition. They are not operational settings, account values also go through the secret check, and the pre-push check also blocks values that look like secrets.
- **Why**: The UI test report of change execution operates the app with the local seed accounts and login that an administrator declared.

## 2026-12-12 — Time limit key for registered checks

- **Current ADR**: [profile](./0001-profile.md)
- **Change type**: requirement rule change
- **What**: A check entry accepted only a name, command and kind → each check accepts the Milo key `timeoutMs` (1 second to 60 minutes, 15 minutes when absent), and a value outside the range is a definition error.
- **Why**: Chosen by the operator before production repositories were brought in. Registered checks in a round now have per-check time limits, so a normal check that takes longer than the default 15 minutes must raise the limit for that check alone.

## 2026-12-09 — Kinds of registered checks and verification strength

- **Current ADR**: [profile](./0001-profile.md)
- **Change type**: requirement added
- **What**: A registered check had only a command and a name → it can declare a kind (`type`, `lint`, `test`, `architecture`, `build` or `other`, default `other`), and whether the active checks include both a static check and a test is shown as the project's verification strength.
- **Why**: The user decided to block direct merge for repositories with weak verification. The first release only shows it, so that projects in operation can declare kinds.

## 2026-12-08 — Lower bound and default of 60 seconds for the polling interval

- **Current ADR**: [profile](./0001-profile.md)
- **Change type**: requirement value change
- **What**: Polling interval of 10 seconds to 10 minutes, default 30 seconds → 60 seconds to 10 minutes, default 60 seconds. An existing value outside the range becomes 60 seconds, following the existing rule that adjusts it to the end of the range.
- **Why**: An interval below Scheduler's 1-minute lower bound can be kept only if a scheduled invocation stays awake for the whole minute, so it cost wait time even while idle. The user decided this for efficiency. In exchange, detection of ticket changes is delayed by up to 60 seconds.

## 2026-12-08 — Cumulative tokens in the limits

- **Current ADR**: [profile](./0001-profile.md)
- **Change type**: requirement rule change
- **What**: The limits of the factory definition and profile were rounds and cumulative active time → cumulative tokens (`limits.tokens`) are added. Like the other limits, when absent it inherits the active profile's value, an empty value returns it to the default, and it changes only when an administrator activates it. Definitions that Milo writes also fill in this key with its default.
- **Why**: Chosen by the operator before production use. An administrator must set a request's cumulative token limit in the profile.
- **What is now void**: The format in which the only limit keys were `rounds` and `activeMinutes`.

## 2026-12-04 — Names of the two loops, default tension metrics and definitions filled with defaults

- **Current ADR**: [profile](./0001-profile.md)
- **Change type**: requirement rule change
- **What**: Improvement goal definition path `.milo/improvement/MILO.md` → `.milo/factory/MILO.md` (factory Milo loop), and the root `MILO.md` is the product Milo loop. No metrics key → both definitions have `metrics` (default task completion rate ↔ cost, 7 days, administrator adoption). Definitions that Milo writes held only the necessary keys → they fill every key with its default and hold the default prompt, and the initialization PR also adds a default `.milo/factory/MILO.md`.
- **Why**: The user decided to distinguish the two loops by name, to have an administrator edit definitions filled with defaults like Symphony's `WORKFLOW.md`, and to view the completion rate and cost together.

## 2026-12-04 — Factory definition of the factory Milo loop

- **Current ADR**: [profile](./0001-profile.md)
- **Change type**: requirement rule change
- **What**: The factory definition was the root `MILO.md` alone → `.milo/factory/MILO.md`, with the same format and the same adoption rules, defines the factory Milo loop (pattern review schedule, limits, additional registered checks, hooks and tools, and the improvement work template), and its active definition is fixed and selected separately from the product profile. The schedule is subject to administrator adoption.
- **Why**: The user decided to run the factory Milo loop from a repository definition like the product Milo loop, and not to have a different name or format.

## 2026-12-04 — Symphony-style handling of unknown keys and out-of-range values

- **Current ADR**: [profile](./0001-profile.md)
- **Change type**: requirement rule change
- **What**: An unknown key or out-of-range value was a definition error (the whole definition invalid) → an unknown key is ignored and shown, an out-of-range number that is valid in Symphony is adjusted to the end of the range, an invalid per-state concurrency entry is ignored on its own, and a stall time of 0 or less turns stall detection off. A format error and a value that Symphony considers invalid are still definition errors.
- **Why**: Symphony recommends ignoring unknown keys and defines a stall time of 0 or less as off. An existing Symphony definition that uses extension keys or a different interval should not become invalid as a whole.

## 2026-12-01 — Language tools in the factory definition

- **Current ADR**: [profile](./0001-profile.md)
- **Change type**: requirement rule change
- **What**: Language tools are added to the configuration keys of the factory definition (subject to administrator adoption).
- **Why**: To set the language tools each project needs in the repository's factory definition.

## 2026-11-27 — When a changed polling interval takes effect

- **Current ADR**: [profile](./0001-profile.md)
- **Change type**: requirement rule change
- **What**: A polling interval applied immediately is used from the next poll → it is used from the polling schedules set after it is applied, and a next poll already scheduled is left as it is.
- **Why**: It was ambiguous whether "from the next poll" meant also changing the time of a next poll already scheduled, and the implementation review repeatedly saw the same row as a violation under that reading. Following the user's criterion (follow Symphony when ambiguous), it was aligned with "future tick scheduling" in Symphony SPEC 5.3.2.
- **What is now void**: The reading that the time of a next poll already scheduled must also be pulled forward to the new interval.

## 2026-11-26 — Reject profiles that reference extensions until there is an extension registration path

- **Current ADR**: [profile](./0001-profile.md)
- **Change type**: requirement rule change
- **What**: An extension whose required contract cases were confirmed was activated → while there is no extension registration path, profiles and candidates that reference an extension are rejected, and the extension contract is decided when the registration path is built.
- **Why**: The implementation review showed that an extension's contract case results are the extension's own declaration and so cannot distinguish an actual run from provider acceptance, and that there is no product path to register extensions either. The user decided not to support extensions in this scope.
- **What is now void**: The rule of activating with an extension declaration and confirmation of 100% of the contract cases.

## 2026-11-25 — Clearing inherited settings in a definition

- **Current ADR**: [profile](./0001-profile.md)
- **Change type**: requirement rule change
- **What**: A setting the definition omits inherits the active profile's value, with no decided way to clear it → giving a key an empty value (null, an empty list or an empty object) clears the inherited setting.
- **Why**: The user decided this after the implementation review. Omission still inherits, and the intent to clear remains explicit in the definition.

## 2026-11-23 — Symphony workflow keys and immediate application of operational settings

- **Current ADR**: [profile](./0001-profile.md)
- **Change type**: requirement rule change
- **What**: Every `MILO.md` change was applied after administrator adoption → operational settings (polling interval, concurrency, Codex timeouts) are applied immediately, and the rest after adoption. Symphony keys are accepted, and keys that are not accepted are reported as ignored. The body becomes a strict template with the `issue` and `attempt` variables.
- **Why**: The user set the goal of a Symphony-compatible AWS-native factory and chose to apply immediately only the operational keys that do not change permissions, budgets or verification.

## 2026-11-23 — Repository factory definition candidates

- **Current ADR**: [profile](./0001-profile.md)
- **Change type**: requirement rule change
- **What**: Only a profile revision that an administrator created in the console was a candidate → `MILO.md` on the base branch also becomes a factory definition candidate. It still takes effect only when an administrator activates the exact candidate.
- **Why**: The way each customer operates the factory is reviewed and kept in history in the repository together with the code, while write permission to the repository does not become permission to change how work is done.

## 2026-11-09 — Reflect the business boundary and iterative improvement contracts

- **Current ADR**: [profile](./0001-profile.md)
- **Change type**: requirement rule change
- **What**: A profile centered on allowed steps and guidance → a profile that also validates the responsibilities, handoffs and preconditions of the agent workflow and fixes them as a version.
- **Why**: Problems found in a workflow review must be reflected as changes to reviewable run conditions.
