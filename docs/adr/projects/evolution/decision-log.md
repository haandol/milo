# Decision Log: projects/evolution

This document is the **major decision-change history** of the projects/evolution category. Each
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

## 2026-12-09 — Enforcement method of improvement items and mechanical checks on recurrence

- **Current ADR**: [evolution](./0001-evolution.md)
- **Change type**: requirement rule change
- **What**: A registered check was proposed first only for guidance-not-followed causes → every profile-target improvement item has an enforcement method (registered check, harness check or guidance sentence) shown in the bundle PR and the console, and when a cause fixed with a guidance sentence appears again in 2 different requests after activation, the next pattern review does not propose a guidance sentence again and proposes a check or sends it to administrator confirmation.
- **Why**: The user decided to prevent repeated failures with checks that turn a violation into a failure rather than sentences an agent can ignore. In exchange, checks that a bundle added can block work needlessly, so the number of those failures is viewed together.

## 2026-12-04 — Default tension metrics of the factory Milo loop

- **Current ADR**: [evolution](./0001-evolution.md)
- **Change type**: requirement rule change
- **What**: Periodic improvement observed only the number of recurrences, the first-pass CI rate and the number of rounds → the `metrics` of the active definition (default task completion rate ↔ cost) are shown side by side in the benchmark comparison and in the windows before and after activation. The activation conditions do not change.
- **Why**: The user decided that the loop that improves the whole factory must be managed with task completion rate and cost as its default tension metrics.

## 2026-12-04 — The factory Milo loop with the same behavior and the same definition format as the product Milo loop

- **Current ADR**: [evolution](./0001-evolution.md)
- **Change type**: architecture + requirement rule change
- **What**: The improvement run was a separate iteration with at most 2 attempts and a commit per improvement item, was compared once after publishing, on a regression an administrator removed the improvement item and compared again, the schedule was a console setting and the guidance was built into Milo → an improvement bundle is one improvement request that uses the same plan → build → evaluate (the evaluation probe is a rerun of benchmark cases, and the control service judges deterministically), checkpoints, limits and publishing as a product request, continues with a re-build on a regression or weakening, and links evidence in one PR without commits per improvement item. The schedule, limits and guidance are set by the `.milo/factory/MILO.md` that an administrator activated. The administrator merge of improvement PRs is kept.
- **Why**: The user decided that the two loops differ only in target code and purpose and must behave the same. A separate iteration implements dispatch, publishing, limits and stall detection twice and drifts apart, and improvement guidance fixed in code cannot be reviewed in the repository.
- **What is now void**: Commits per improvement item, 2 attempts per improvement item in the improvement run, the comparison done only once after publishing, and the pattern review schedule setting in the console.

## 2026-11-26 — Clear a bundle publish whose commit cannot be identified by ending the bundle as well

- **Current ADR**: [evolution](./0001-evolution.md)
- **Change type**: requirement rule change
- **What**: Only a bundle publish that a person rewrote was cleared by ending the bundle → a bundle publish whose effect is visible but whose commit cannot be identified or read is also cleared by ending the bundle.
- **Why**: The implementation review reproduced a counterexample in which a bundle publish whose commit could not be identified could be neither settled nor ended, so the improvement cycle stopped. The same exit is provided for the same reason as the user's existing decision that a bundle publish cannot be matched to improvement items.
- **What is now void**: A bundle publish with an unidentifiable commit that cannot be ended.

## 2026-11-26 — Ending a rewritten bundle publish and the wait of the next bundle

- **Current ADR**: [evolution](./0001-evolution.md)
- **Change type**: requirement rule change
- **What**: Ending a bundle was rejected when there was a publish with an uncertain outcome → when the read immediately before ending shows that a person rewrote it, an administrator ends the bundle and that publish together, and while the person's PR is open, the next bundle waits to publish.
- **Why**: The implementation review found a counterexample in which a bundle that a person rewrote could be neither settled nor ended and so remained forever. It was decided to actually open the exit the user had chosen (ending the bundle), and to have the next bundle wait so that there are never two open improvement PRs.
- **What is now void**: A rewritten bundle that cannot be ended.

## 2026-11-26 — Clear a rewritten bundle publish by ending the bundle

- **Current ADR**: [evolution](./0001-evolution.md)
- **Change type**: requirement rule change
- **What**: It was undecided whether settling a publish as rewritten by a person also applies to bundles → a bundle publish is not settled as rewritten by a person and is cleared by an administrator ending the bundle.
- **Why**: A bundle publishes a commit per improvement item, so a result that a person rewrote cannot be matched to improvement items. The user decided to keep the rejection and make ending the bundle the exit.
- **What is now void**: Settling a bundle publish as rewritten by a person.

## 2026-11-26 — Ending an improvement bundle by an administrator

- **Current ADR**: [evolution](./0001-evolution.md)
- **Change type**: requirement rule change
- **What**: An improvement bundle ended only by activation, rejection or closing → an administrator can end it with a reason (except while waiting for a decision or with an unknown outcome), and a bundle whose publishing was rejected because of a baseline change ends by itself.
- **Why**: The implementation review found a counterexample in which a bundle whose publishing was rejected did not end, so all later periods waited, and the user decided to keep ending by an administrator as the exit for cases that automatic ending does not cover.
- **What is now void**: A bundle in progress that cannot be ended.

## 2026-11-26 — Do not restart the comparison of the same bundle after seeing the results

- **Current ADR**: [evolution](./0001-evolution.md)
- **Change type**: requirement rule change
- **What**: The comparison was restarted with a new limit when the cases changed or a regression was suspected → there is no path to restart the comparison of the same bundle with other cases or limits after the results are seen, and comparing again is done only with a bundle that has an improvement item removed.
- **Why**: The implementation review reproduced a counterexample in which, even after the user decided to remove the manual comparison path, the remaining comparison start API could leave out the case that regressed, compare again and activate the bundle. The wording is aligned with the decision that removed the path.
- **What is now void**: Comparing the same bundle again with a new limit or new cases.

## 2026-11-25 — Comparison scope, limits and rollback of an improvement bundle

- **Current ADR**: [evolution](./0001-evolution.md)
- **Change type**: requirement rule change
- **What**: An administrator specified the comparison limit for each comparison → it equals the active time limit of the improvement bundle. Whether the comparison includes the bundle's repository changes was undecided → only the profile is compared, and harness guidance and mechanical check changes are reviewed through the weakening judgment and administrator confirmation. The rollback scope was undecided → only the profile selection is rolled back. Recounting the findings of a rejected or closed bundle was undecided → they are counted again. The files an improvement run may modify, and the exclusion of request-level workflow changes that do not reference a changed element, are stated.
- **Why**: The user adopted the current implementation after the implementation review. The comparison does not run with the repository changes applied on top of an old base commit, and administrator review stays at once per bundle.

## 2026-11-24 — Periodic pattern review and an improvement bundle in one workspace

- **Current ADR**: [evolution](./0001-evolution.md)
- **Change type**: algorithm + requirement rule change
- **What**: A pattern review started by an administrator created a profile candidate per cause → at every period an administrator sets (daily, weekly or monthly, off by default), the pattern review evaluates the requests that ended in that period and collects improvement items, and the improvement items of repeated causes are presented as one PR that one improvement run fixed in one workspace. An improvement bundle PR is a Draft before the comparison and is not merged without administrator approval. When a cause recurs after activation, a rollback is proposed. 2 runs in the whole installation and 1 write to the same repository → aligned with the run operations contract as the installation concurrency cap and 1 write to the same logical change.
- **Why**: The user decided on periodic evaluation and bundled fixes. Fixing each cause separately multiplies comparisons and reviews by the number of causes, and a review that an administrator must start makes the loop wait for a person.

## 2026-11-23 — Repeated evidence and benchmark comparison for improvements to how work is run

- **Current ADR**: [evolution](./0001-evolution.md)
- **Change type**: requirement rule change
- **What**: Request-level session and workflow reviews created business model, ADR and profile candidates together, activated with administrator confirmation → review findings are given one of 7 failure cause types. A profile candidate is created only in a pattern review started by an administrator when the same cause exists in 2 or more different requests. Workflow steps that must be compatible with a change of business meaning stay in the request-level bundle. Evaluation cases fixed before activation are run with the current and candidate profiles under the same conditions to confirm 0 regressions, and whether the cause cases improved is shown. The execution evidence scenarios of merged requests are preserved as evaluation cases.
- **Why**: Changing guidance at every single failure turns even accidental failures into rules, and without a comparison on the same cases and the same scoring, improvement and regression in how work is run cannot be distinguished.

## 2026-11-13 — Reviews started by feedback

- **Current ADR**: [evolution](./0001-evolution.md)
- **Change type**: requirement rule change
- **What**: A user requested a review run → a workflow review of a request with feedback or PR closing evidence starts automatically within the permission of the contributor responsible for the request and the remaining limits.
- **Why**: A domain expert's feedback must lead to model and workflow improvement candidates without someone's separate operation for the self-improvement iteration to hold.

## 2026-11-13 — Activation of business model bundles by domain experts

- **Current ADR**: [evolution](./0001-evolution.md)
- **Change type**: permission change
- **What**: Only administrators activated every review bundle → a domain expert also activates a bundle that changes only the business model and requirement ADRs.
- **Why**: The iteration that improves business meaning must be reflected in the next run by a domain expert's confirmation, without going through an administrator every time.

## 2026-11-13 — User feedback and PR closing results as review evidence

- **Current ADR**: [evolution](./0001-evolution.md)
- **Change type**: requirement rule change
- **What**: Only run results were review evidence → user feedback on runs, PRs and requests, human comments on the provider PR, and the merged or unmerged closing of a PR are also linked as review evidence and queue a new review revision.
- **Why**: If direct and indirect feedback from the business people does not lead to model and workflow improvement candidates, business changes cannot be reflected without developers.
