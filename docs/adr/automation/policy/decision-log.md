# Decision Log: automation/policy

This document is the **major decision-change history** of the automation/policy category. Each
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

## 2026-11-26 — Pause an active revision for which under-tiering is recorded later

- **Current ADR**: [policy](./0001-policy.md)
- **Change type**: requirement rule change
- **What**: a revision stayed active even if a validation that overlapped the activation recorded under-tiering → it is paused in the same write and open PRs are judged again.
- **Why**: The implementation review reproduced a merge with 0 approvals in which two validations of the same revision overlapped and a revision activated by the clean validation stayed active despite the later under-tiering; the user chose to pause it.
- **What is now void**: staying active after under-tiering is recorded.

## 2026-11-26 — Include under-tiered cases in the validation of every later revision

- **Current ADR**: [policy](./0001-policy.md)
- **Change type**: requirement rule change
- **What**: a new revision chose its validation cases freely → a case for which under-tiering was recorded is included in the validation of every later revision, and a revision with the same content as an under-tiered revision is not activated.
- **Why**: The implementation review reproduced a counterexample in which saving criteria with the same content as a new revision and validating it without the under-tiered case activated it, so a diff a person had confirmed as medium was merged with 0 approvals. The user decided to keep including the counterexample.
- **What is now void**: validating a new revision without the under-tiered case.

## 2026-11-25 — The low path of validation judgments, revalidation of the same revision, mode switches, and ownership of the per-perspective conditions

- **Current ADR**: [policy](./0001-policy.md)
- **Change type**: requirement rule change
- **What**:
  - A validation judgment could not produce low because of the verification evidence perspective, which had no execution evidence → the execution evidence of changed behavior, which validation cases do not have, is taken as present for the judgment, and a revision with a direct-merge category is activated only if there is at least 1 low judgment.
  - Validating the same revision again replaced the earlier result with the latest → a revision for which under-tiering was recorded even once cannot be activated, and revalidation after an unverified result uses only the full set of the same cases.
  - Remote marks of the previous mode remained even after the processing mode changed → Milo labels, review requests and approval rules that the new mode does not allow are withdrawn, and the comment shows that the judgment is void.
  - The criteria stated the low and medium conditions of each of the four perspectives → the criteria state the complexity conditions, and the other three perspectives follow fixed rules that are shown on the activation screen. The impact condition of a direct-merge category is stated per category as its allowed impact.
- **Why**: The implementation review reproduced counterexamples in which the low path, the basis for merging with 0 human approvals, was activated without ever being judged in validation; the same revision was activated by removing the under-tiered case and validating again; and a CodeCommit approval rule left after a mode change blocked a person's direct merge. The user chose the recommended option for each item. The conditions of the three perspectives are safety rules of the classification judgment, so an administrator cannot loosen them through the criteria.
- **What is now void**: validation that cannot judge low, replacement by the latest revalidation, marks left after a mode switch, and the requirement for per-perspective condition fields in the criteria.

## 2026-11-20 — Redefine the automation policy as review tier criteria

- **Current ADR**: [policy](./0001-policy.md)
- **Change type**: requirement rule change
- **What**: each policy made from examples had a manual review, automatic label-only or auto-merge mode and was validated with eligible and ineligible cases → a project's single active tier criteria judge low (merge directly), medium (1 reviewer) and high (2 reviewers), and separate cases whose tier a person confirmed must include at least 1 for each tier that can be judged and 0 under-tiered cases. The processing mode is manual review, label only or apply, per project. The evaluation sample stays at 40 PRs (20 eligible and 20 ineligible → 20 low and 20 medium or high), and 0 misjudgments of ineligible cases → 0 under-tiered cases, and 60% recall of eligible cases → a goal of 60% low recall.
- **Why**: The user asked for PRs to be divided into direct merge, 1 reviewer and 2 reviewers, with the tier set by business importance, complexity and difference from existing code.
- **What is now void**: a mode of action per policy and choosing the conservative mode among several active policies.
