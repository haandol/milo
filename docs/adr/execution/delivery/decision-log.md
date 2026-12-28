# Decision Log: execution/delivery

This document is the **major decision-change history** of the execution/delivery category. Each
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

## 2026-12-28 — State what holds, cancellations and used-up limits do to a PR

- **Current ADR**: [delivery](./0001-delivery.md)
- **Change type**: requirement rule clarification
- **What**: a held or canceled request and an open regular PR at the limit were described only by the contracts of other steps → nothing is published for a held or canceled request, and an open regular PR stays a regular PR at the limit and is left to people.
- **Why**: The business process requires both, and the delivery contract must state them where a change is published.

## 2026-12-08 — The control service writes only to work branches

- **Current ADR**: [delivery](./0001-delivery.md)
- **Change type**: requirement rule change
- **What**: work branch names were an implementation convention → the only branches the control service writes to in the remote repository are work branches starting with `milo/`, and no request, including capability checks, sends a commit, branch creation, branch deletion or branch merge to the base branch or any other branch. The base branch changes only through PR merges.
- **Why**: Chosen by the operator before production use. Because the CodeCommit delegated role denies ref writes outside work branches, this naming rule became the boundary of provider permissions. The commit attempt that the publish capability check used to send to the base branch also moves to a work branch.
- **What is now void**: the allowance that a capability check may send a commit that is bound to fail to the base branch.

## 2026-12-04 — Confirmed rejection of candidates over the provider's commit limit

- **Current ADR**: [delivery](./0001-delivery.md)
- **Change type**: requirement rule change
- **What**: a provider rejection of a commit over the limit was left as an outcome that needs confirmation and blocked writes for the same logical change → a candidate over the limit is rejected before writing, and the provider's limit rejection is also treated as a confirmed rejection. It is never published split into several commits.
- **Why**: A rejection that wrote nothing was made to wait for an administrator's confirmation. The user chose decomposition in the analysis step instead of split publishing.

## 2026-11-26 — Administrator confirmation of writes that could not be settled

- **Current ADR**: [delivery](./0001-delivery.md)
- **Change type**: requirement rule change
- **What**: a write with an uncertain remote response blocked new writes until a lookup confirmed it → new writes for the same logical change are blocked until a lookup or an administrator's confirmation settles the outcome.
- **Why**: The implementation review produced a counterexample in which a write that a lookup cannot settle permanently blocked every write for the same logical change, and the user chose an administrator confirmation path. The operations contract defines the confirmation rules.
- **What is now void**: a block that nothing but a lookup can end.
