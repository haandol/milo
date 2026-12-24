# Decision Log: requests/ticket-review

This document is the **major decision-change history** of the requests/ticket-review category. Each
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

## 2026-12-12 — Separate Milo-side causes from needs completion

- **Current ADR**: [ticket-review](./0001-ticket-review.md)
- **Change type**: requirement rule change; behavior-changing bug fix
- **What**: every needs-clarification item from the analysis became needs completion on the ticket request, so an unadopted business model, a fixed input that changed during the run and evidence Milo could not verify were also recorded as questions to the requester, and the ticket was reviewed again only after it was edited → needs completion contains only the blanks the requester can answer. If the ontology is on and there is no adopted business model, the review does not start and the wait reason is shown; the review continues once the model is adopted or the ontology is turned off. A review left with only verification failures of the control service is retried within the limits without a verdict, and ends as a review failure when the limits are exhausted. A needs-completion verdict recorded only for Milo-side causes is withdrawn and the ticket is reviewed again.
- **Why**: The ontology is on by default in a new project, so before a business model was adopted every ticket became needs completion with a question the requester could not answer, and even after the administrator adopted one, each ticket needed an edit.

## 2026-12-01 — A single review that reads the repository, and label-based re-review

- **Current ADR**: [ticket-review](./0001-ticket-review.md)
- **Change type**: replacing the adopted alternative; requirement rule change
- **What**: the control step judged the intent, goal and evaluation method from the title and body alone with the ticket review model (GPT-6 Luna), reviewed again whenever the content changed, and ran the analysis separately after a pass → the ticket review is an analysis run in which the work model reads the repository, organizes the success conditions into scenarios and pre-merge check methods and supplements them, and a ticket that passed is not analyzed again. While the reviewed label is present, a content change is not reviewed again and work uses the reviewed revision; when a person removes the label, the request is held and then reviewed again. Decision confirmation for new functionality and contract changes is kept. Needs completion is resolved only by editing the ticket, and the seal binds the verdict together with the section's items and that ticket.
- **Why**: Whether a success condition can be checked in this repository cannot be judged from the title and body alone, and the review and the analysis read the same content twice. The user decided to leave a passed judgment as a label and not to review again on every edit.
