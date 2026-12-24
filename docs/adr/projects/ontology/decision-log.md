# Decision Log: projects/ontology

This document is the **major decision-change history** of the projects/ontology category. Each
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

## 2026-12-12 — Ticket requests wait when there is no adopted business model

- **Current ADR**: [ontology](./0001-ontology.md)
- **Change type**: requirement rule change
- **What**: When on and there was no adopted business model for the current baseline and source, every request was analyzed and showed the missing model as needs confirmation → the analysis of a ticket request (ticket review) waits for adoption or for the ontology to be turned off and shows the wait reason on the ticket, and other requests are analyzed as before and show it as needs confirmation.
- **Why**: Needs confirmation on a ticket request becomes something the requester must supplement, but the requester cannot adopt a business model. In a new project, where the ontology is on by default, every ticket before the business model was adopted was blocked this way.

## 2026-11-13 — Business model adoption by domain experts

- **Current ADR**: [ontology](./0001-ontology.md)
- **Change type**: permission change
- **What**: Only administrators adopted business models and created candidates → administrators or domain experts designated by an administrator.
- **Why**: The business people who know a business process change first must confirm business meaning directly, without a developer translating, for DDD's ubiquitous language to carry through to the code.

## 2026-11-13 — Automatic re-evaluation and location updates after source changes

- **Current ADR**: [ontology](./0001-ontology.md)
- **Change type**: requirement rule change
- **What**: An administrator started re-evaluation and adopted every result → re-evaluation is automatic when a request is waiting for analysis, and only location moves with the same meaning and the same quoted bytes are updated automatically.
- **Why**: If merging an approved change alone stops every later analysis because of an outdated model, the improvement iteration does not continue.

## 2026-11-09 — Reflect the business boundary and iterative improvement contracts

- **Current ADR**: [ontology](./0001-ontology.md)
- **Change type**: requirement rule change
- **What**: A model centered on concepts, relationships and importance → a model that also preserves bounded contexts, business rules and processes, and the correspondence to ADRs.
- **Why**: Reviewed business meaning must lead to the scope and contract of actual agent work.
