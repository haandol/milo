# Decision Log: requests/analysis

This document is the **major decision-change history** of the requests/analysis category. Each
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

## 2026-12-12 — A Milo-side cause is not a question on a ticket request

- **Current ADR**: [analysis](./0001-analysis.md)
- **Change type**: requirement rule change
- **What**: every needs-clarification item of a ticket request was a needs-completion question on the ticket → only questions the requester can answer become needs completion; an unadopted business model is handled as a wait before analysis, and evidence or input the control service could not verify is handled as a retry without a verdict (the ticket review rule). Requests from other entry points are still shown as needing clarification.
- **Why**: A ticket requester answers only by editing the ticket, so a question about Milo's readiness or its own verification failure left them no way to answer.

## 2026-12-09 — A pre-existing defect confirmed by the PR review is also a discovery task

- **Current ADR**: [analysis](./0001-analysis.md)
- **Change type**: requirement rule change
- **What**: only the analysis left discovery tasks → a pre-existing defect confirmed by the Milo PR review also becomes a discovery task left by that PR's request, with the same title comparison and duplicate records as the analysis's discovery tasks.
- **Why**: When the user excluded pre-existing defects in the PR review from the tier, they decided to keep them as follow-up work so that they are not discarded.

## 2026-12-04 — New business boundaries proposed by a request, and splitting by the commit limit

- **Current ADR**: [analysis](./0001-analysis.md)
- **Change type**: requirement rule change
- **What**: a request statement could not become a new business boundary and could only propose within existing boundaries → a new business boundary can be put forward as a proposed boundary, and it becomes work scope only after the requirement owner's decision confirmation. A change that would exceed the provider's limit on files per commit is split into child tasks. In a bootstrap project, a new-test check method can cite the request statement as evidence.
- **Why**: So that requests such as a new service can proceed, the user decided that the request proposes the boundary and decision confirmation approves it. They also decided that a change of more than 100 files is not published as several commits but is split by the analysis.

## 2026-12-01 — Check methods for success conditions, and where ticket requests are analyzed

- **Current ADR**: [analysis](./0001-analysis.md)
- **Change type**: requirement rule change
- **What**: required scenarios had no pre-merge check method requirement → each required scenario has a pre-merge check method judged on repository evidence (or not checkable before merge, with the reason); missing success conditions are supplemented from the intent and goal, and a success condition without a criterion is asked about as needs clarification. A ticket request is analyzed by the ticket review and a ticket that passed is not analyzed again, and clarification on a ticket request is accepted only through a ticket edit, not through an answer in Milo.
- **Why**: To settle the criteria and methods the evaluation will judge by before code work, and to let the business side see and correct the result in the ticket.

## 2026-11-29 — Exclude duplicate discovery tasks by title

- **Current ADR**: [analysis](./0001-analysis.md)
- **Change type**: requirement rule change
- **What**: only a discovery task that the same parent produced again with exactly the same title was skipped → titles are compared ignoring leading and trailing spaces, consecutive spaces and letter case, and a discovery task whose title matches an unfinished request in the same project also creates no new request and is left as a duplicate record pointing to that request.
- **Why**: If the analysis produces the same work again in different words, or the analysis of another request rediscovers work that is already open, the same work runs as two requests and spends the cumulative limits and human review twice.

## 2026-11-26 — Judging a scenario without a behavior classification

- **Current ADR**: [analysis](./0001-analysis.md)
- **Change type**: requirement rule change
- **What**: a scenario without a behavior classification was judged on static evidence only → it cannot have execution evidence, so if the evaluation accepts it, it is recorded as having no execution evidence.
- **Why**: On the same day, execution/change switched to an evaluation that does not know the code and removed the static judgment that read the code. The observable evidence in this ADR was aligned with that decision.
- **What is now void**: the reading that a scenario is judged satisfied on static evidence.

## 2026-11-26 — Reanalyze finished child tasks whose goal changed

- **Current ADR**: [analysis](./0001-analysis.md)
- **Change type**: requirement rule change
- **What**: a finished child task was carried over as finished even in a new revision of the parent → if the goal changed it is analyzed again as a new revision; if it is the same it is carried over.
- **Why**: The implementation review reproduced a counterexample in which a new revision of the parent changed the goal of a finished child task but the task was not analyzed again, so the parent finished without the changed goal; the user chose reanalysis.
- **What is now void**: carrying over a finished child task whose goal changed.

## 2026-11-23 — Work decomposition and automatic creation of discovery tasks

- **Current ADR**: [analysis](./0001-analysis.md)
- **Change type**: requirement rule change
- **What**: one request was handled as one task → the analysis creates child requests with dependencies (at most 8) and out-of-scope discovery requests (at most 3) without confirmation and puts them in the analysis queue. The depth is 1, and the boundaries of decision confirmation, tier and approval stay the same.
- **Why**: So that people do not have to split up the order of a large change and the follow-up work discovered by hand. The user chose automatic decomposition and automatic execution.

## 2026-11-23 — Distinguish changed behavior from preserved behavior in scenarios

- **Current ADR**: [analysis](./0001-analysis.md)
- **Change type**: requirement rule change
- **What**: required scenarios were connected to business rules, handoffs and registered checks → whether each required scenario is changed behavior or preserved behavior is also fixed before code work.
- **Why**: For the independent evaluation to judge execution evidence by distinguishing fail-before/pass-after from pass-on-both-sides, what is expected must be set before the result of the fix is seen.

## 2026-11-13 — Cite the request statement as evidence for a business rule

- **Current ADR**: [analysis](./0001-analysis.md)
- **Change type**: requirement rule change
- **What**: only repository files were evidence for a business rule → a rule or example without repository evidence is cited as a statement of the fixed request revision and classified as a contract change.
- **Why**: If a new business rule stated by the business side stops at needs clarification merely because it is not in the code, business knowledge does not spread to the model and the code.

## 2026-11-13 — The path for answering clarification questions

- **Current ADR**: [analysis](./0001-analysis.md)
- **Change type**: requirement rule change
- **What**: needs clarification resumed only through an edit of the source → an answer from the requester or the assigned contributor is recorded as a new input revision and analyzed again.
- **Why**: The business meaning can be confirmed only if the question reaches the business side and the answer becomes a fixed input of the next analysis.

## 2026-11-09 — Reflect the business boundary and iterative improvement contracts

- **Current ADR**: [analysis](./0001-analysis.md)
- **Change type**: requirement rule change
- **What**: classification centered on evidence and file impact → a work scope judgment that connects the rules and interactions of each business boundary to the check criteria.
- **Why**: The responsibility boundaries confirmed through DDD must determine how the actual work is divided and what is verified.
