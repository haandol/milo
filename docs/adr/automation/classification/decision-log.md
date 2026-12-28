# Decision Log: automation/classification

This document is the **major decision-change history** of the automation/classification category. Each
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

## 2026-12-28 — Skip the review of a head that fails its checks

- **Current ADR**: [classification](./0001-classification.md)
- **Change type**: requirement rule change
- **What**: every new head goes through the development checks and the review → a head that fails the development checks is not reviewed; it stays high with the reason, and the head that passes is reviewed.
- **Why**: Such a head cannot be merged, so a review of it only spends the request's tokens. The user chose to skip it.

## 2026-12-09 — A confirmed pre-existing defect does not block low and becomes a discovery request

- **Current ADR**: [classification](./0001-classification.md)
- **Change type**: requirement rule change
- **What**: every suspected defect left by the review blocked low → the review marks for each defect whether it is pre-existing, and a pre-existing defect for which the control service confirmed that all evidence citations are in the same file at both head and the base commit is shown separately without changing the tier and becomes a discovery request (at most 3 across the PR reviews of a request, excluding child, discovery and canary requests). A mark that could not be confirmed is a suspected defect of this change.
- **Why**: In the Claude Code team's code review case, 59% of the points the review repeated were code that had been there since the first review. In Milo too, changes that would have merged directly went to human review because of old defects in files the PR touched. The user chose citation confirmation and creating discovery requests. Tension metric: among PRs merged directly with only confirmed pre-existing defects, the number linked to a revert or defect after merge.
- **What is now void**: the reading that a suspected defect always means not low.

## 2026-12-09 — Verification strength becomes a low condition for projects that declare check types

- **Current ADR**: [classification](./0001-classification.md)
- **Change type**: requirement rule change
- **What**: verification strength was display-only in the current release and a low condition for all in the next stage → in a project where at least one registered check declares its type, the verification evidence perspective is not low if static checks or tests are missing, and a project that declares no types only displays it (also displaying that types are undeclared).
- **Why**: The user chose flexible application. A project in operation is subject to enforcement from the moment it declares types, so direct merges do not suddenly stop. In exchange, a project that declares no types is not subject to enforcement, and the undeclared-types display on the screen reveals that fact.

## 2026-12-09 — Show verification strength in the tier rationale

- **Current ADR**: [classification](./0001-classification.md)
- **Change type**: requirement added
- **What**: no project verification strength in the tier rationale → the review fixes and shows the verification strength, and PRs of a project that lacks static checks or tests display that fact. For now it is only displayed and does not change the tier; in the next stage it becomes a low condition of the verification evidence perspective.
- **Why**: The user decided to block direct merges in projects with a weak inner loop, and to give projects in operation a display period of one release.

## 2026-11-29 — New test files are not counted in size or in the limits of a direct-merge category

- **Current ADR**: [classification](./0001-classification.md)
- **Change type**: requirement rule change
- **What**: complexity and direct-merge categories also counted new test files in the numbers of lines and files and in the allowed paths → test files that were not in the base commit (excluding check and CI configuration) are not counted, and only the category's excluded paths and the fixed risk categories apply.
- **Why**: On the same day, a build that changes code came to be required to leave new test files (execution/change), so in a category limited to one file a code change could not become low. The user chose to exclude new tests from the limits. Tension metric: among PRs merged directly, the number of PRs with large new test files is viewed together with the number of PRs reverted after merge.

## 2026-11-26 — Scenarios accepted without execution evidence instead of on static evidence

- **Current ADR**: [classification](./0001-classification.md)
- **Change type**: requirement rule change
- **What**: if a scenario was satisfied only on static evidence, the verification evidence perspective was not low → if there is a scenario the evaluation accepted without execution evidence, it is not low, and the review judges whether that scenario is satisfied by reading the code.
- **Why**: The evaluation of a change run came to test from the plan alone without knowing the code, so the independent evaluation's static judgment is gone. The user decided to pass scenarios for which no way to run was found to a tier that needs human review.

## 2026-11-26 — A new head of a stopped PR with neither a reviewer nor a Milo rule

- **Current ADR**: [classification](./0001-classification.md)
- **Change type**: requirement rule change
- **What**: a new head of a stopped CodeCommit PR was never merged without 2 approvals → while apply mode has neither an active reviewer nor a Milo rule, there is no provider enforcement, and Milo does not merge and shows the reason.
- **Why**: On the same day the user decided in automation/merge that a new head with neither a reviewer nor a Milo rule has no provider enforcement, and the implementation review found a conflict between this ADR's hold guarantee and that decision. The decision was applied to this ADR too.
- **What is now void**: the reading that 2 approvals are enforced on a new head of a stopped PR even in that state.

## 2026-11-26 — Scope of the dependency declaration formats the control service judges

- **Current ADR**: [classification](./0001-classification.md)
- **Change type**: requirement rule change
- **What**: the control service judged new dependencies of every ecosystem from the actual diff → it judges them in the registered declaration formats (the implementation manages the list), and for other formats the tier is high if the review points it out.
- **Why**: Every implementation review found the declaration format of a new ecosystem, and the list grew without end. The user decided to set the scope as the registered formats plus what the review points out.
- **What is now void**: the reading that the control service judges every ecosystem.

## 2026-11-26 — Approval rule hold on a stopped PR, and a citation for each package

- **Current ADR**: [classification](./0001-classification.md)
- **Change type**: requirement rule change
- **What**: no tier-related remote write on a stopped PR → the CodeCommit approval rule hold, which only raises the required number of approvals, is done. A similar implementation citation could also be confirmed by a location in another package of the same business boundary → it is confirmed, for each package or service, by a location inside that unit (the business boundary applies only to files outside a package).
- **Why**: The implementation review found that the rules of two ADRs conflicted on a new head of a stopped PR, and the user decided to allow the hold. As for the citation for each package, the wording of the 2026-11-26 decision left a counterexample in which one business boundary covered several packages, so it was corrected to match the decision.
- **What is now void**: the ban on the hold for a stopped PR, and a citation in which one business boundary covers several packages.

## 2026-11-26 — Require a similar implementation citation for each changed unit

- **Current ADR**: [classification](./0001-classification.md)
- **Change type**: requirement rule change
- **What**: one confirmed similar implementation citation made the whole PR medium → each package or service unit whose code changed must have a confirmed citation for medium, and if even one lacks it, the tier is high.
- **Why**: The implementation review reproduced a counterexample in which, for a PR across several packages, the citation for one package alone made even never-seen code in another package medium, and the user chose citations per unit.
- **What is now void**: a single citation that covers the whole PR.

## 2026-11-25 — Require the control service to check the category conditions for a direct-merge category low

- **Current ADR**: [classification](./0001-classification.md)
- **Change type**: requirement rule change
- **What**: low for the difference from existing code perspective was judged only on the review's claim that the change type matches → it is judged only when the change meets all the direct-merge category conditions the control service can check (allowed and excluded paths, numbers of lines and files) and the review confirms with evidence that the type matches. The review task's installation run ceiling of at most 2 → the installation-wide concurrent run ceiling (the same value as the operations contract).
- **Why**: The implementation review reproduced a counterexample in which even never-seen code outside the category paths became low on the review's claim alone, reducing the required reviewers from 2 to 1, and the user decided to add the check of the category conditions. The run ceiling was an old value left in this ADR after the operations contract changed to an installation ceiling set by the operator.
- **What is now void**: low obtained only on a claim that the type matches, and the ceiling of 2 for review tasks alone.

## 2026-11-23 — Exclude scenarios with only static evidence from low

- **Current ADR**: [classification](./0001-classification.md)
- **Change type**: requirement rule change
- **What**: low for the verification evidence perspective was possible if the scenario results for the changed behavior were on the same change → it is not low if any required scenario was satisfied only on static evidence without execution evidence.
- **Why**: A scenario judgment that was not executed does not prove the behavior, so it cannot be the basis for a merge without human review.

## 2026-11-20 — Replace the eligibility judgment with a multi-perspective review tier judgment

- **Current ADR**: [classification](./0001-classification.md)
- **Change type**: algorithm
- **What**: eligible, ineligible or undeterminable by the policy conditions, choosing in the order manual review > label only > auto-merge → an isolated review task judges business importance, complexity, difference from existing code and verification evidence as low, medium, high or unverified, and after the control service directly checks the specified locations, new dependencies, new paths and citation locations, the tier is set by the fixed escalation rules and the maximum over the perspectives. Unverified is high. The judged value changes from eligible, ineligible or undeterminable → low, medium or high. A PR to which a person added commits is checked and reviewed again at the new head.
- **Why**: The user asked for the tier to be set by reviewing from several perspectives, for example always 2 reviewers for new code and 1 reviewer for code similar to existing patterns, and for another review after a person's commit.
- **What is now void**: the automatic mark and the label-only behavior based on that label.
