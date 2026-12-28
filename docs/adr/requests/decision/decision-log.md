# Decision Log: requests/decision

This document is the **major decision-change history** of the requests/decision category. Each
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

## 2026-12-28 — State how a disputed scenario leads on

- **Current ADR**: [decision](./0001-decision.md)
- **Change type**: requirement rule clarification
- **What**: a scenario that planning disputes returns the request to decision confirmation, without saying what ends the wait → the request waits for the requirement owner, the scenario changes only through a new input revision, and that revision's code work replaces the returned work.
- **Why**: A model never changes an approved scenario, so only the source of the request can. The code work of the corrected revision was refused while the returned work still waited, so the request stopped for good.

## 2026-12-28 — Redraft a returned decision candidate

- **Current ADR**: [decision](./0001-decision.md)
- **Change type**: requirement rule change
- **What**: a change request or rejection without a recorded opinion, after which the request keeps waiting for a decision → a change request or rejection that states an opinion, from which Milo redrafts the candidate once for the same request within its limits.
- **Why**: The person who returned the candidate has already said what is wrong, and the request must not stop until someone restarts it by hand.

## 2026-11-09 — Reflect the business boundary and iterative improvement contracts

- **Current ADR**: [decision](./0001-decision.md)
- **Change type**: requirement rule change
- **What**: confirming a revision of the requirement and completion criteria → a confirmation that ties the rules and handoffs of each business boundary to the owning ADR and also presents the adoption conditions of the related model and workflow.
- **Why**: Lost meaning and duplicate decisions between the business model and the code contracts must be prevented.
