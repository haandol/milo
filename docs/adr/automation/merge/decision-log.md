# Decision Log: automation/merge

This document is the **major decision-change history** of the automation/merge category. Each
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

## 2027-01-01 — Show flaky CI for confirmation only while all failing required CI is flaky

- **Current ADR**: [merge](./0001-merge.md)
- **Change type**: requirement rule clarification
- **What**: failing flaky CI was shown as needing a person's confirmation, with nothing said of other failures on the same head → it is not shown that way while required CI that is not flaky CI is failing there too.
- **Why**: The other failure is handled first. A fix round for it makes a new head on which every required CI is judged again, and if no round can fix it, that failure is what is left to a person. The user confirmed the rule.

## 2026-12-28 — State that a held or canceled request is not merged

- **Current ADR**: [merge](./0001-merge.md)
- **Change type**: requirement rule clarification
- **What**: the merge conditions did not name the state of the request → no merge, target branch integration, CI rerun or round while the request is held or after it is canceled.
- **Why**: The person who takes a ticket out of work must be able to rely on nothing being merged for it.

## 2026-12-23 — Merge only when the GitHub protection rule requires as many approvals as the tier

- **Current ADR**: [merge](./0001-merge.md)
- **Change type**: requirement rule change
- **What**: on GitHub, Milo merged once it had counted the qualifying approvals even if the protection rule required fewer approvals than the tier → Milo merges only when the number of approvals the protection rule requires is at least the number the tier requires, and if it is lower, Milo shows the reason and leaves the PR to people. low, which needs no approval, and CodeCommit, where the provider enforces Milo's PR approval rule, stay the same.
- **Why**: Model checking of the merge protocol produced a counterexample in which, if an approval is withdrawn between the last count and the merge taking effect, a repository whose protection rule requires less than the tier merges with fewer approvals than the tier. The user decided to fix it.
- **What is now void**: the premise that Milo can merge medium and high PRs in a GitHub repository whose protection rule requires no approval.

## 2026-12-12 — In single-operator mode, count 1 approval of a requester who is the only member eligible to review

- **Current ADR**: [merge](./0001-merge.md)
- **Change type**: requirement rule change
- **What**: the requester's approval was never counted → in single-operator mode, which an administrator turns on per project (off by default, and off if there is no record), if the requester is the only human administrator and the only active reviewer, 1 approval the requester left on the current head counts as a qualifying approval. It is at most 1, so a PR that needs 2 or more approvals keeps waiting, and it is not counted on a head to which the requester added commits or in a project where another person eligible to review has appeared.
- **Why**: A user who wants to bring Milo to a production repository run by one person decided to allow merges in single-operator mode. If the requester's approval is not counted, medium and high PRs wait forever for lack of reviewers and only low PRs, which need no approval, are merged.

## 2026-12-12 — GitHub required CI that ended as skipped or neutral passes

- **Current ADR**: [merge](./0001-merge.md)
- **Change type**: requirement rule change
- **What**: of completed GitHub check runs, only success (`success`) passed and every other conclusion was a failure → success, skipped (`skipped`) and neutral (`neutral`) pass, and other conclusions such as `failure`, `cancelled`, `timed_out`, `action_required`, `stale` and `startup_failure` are failures. Skipped and neutral are not subject to reruns, flaky CI or fix rounds.
- **Why**: A check before use on a production repository showed that Milo could read as a failure the required CI of a repository that conditionally skips jobs unrelated to the change, stopping a PR the protection rule allows and opening fix rounds that cannot fix anything. GitHub protection rules treat skipped and neutral as passing required checks.

## 2026-12-08 — Record flaky required CI and open no fix round

- **Current ADR**: [merge](./0001-merge.md)
- **Change type**: requirement rule change
- **What**: required CI that still failed after a rerun always went to a fix round within the limits → if the result of required CI that Milo reran on the same head differs from the first failure, it is recorded as flaky CI in the PR record, console and telemetry, no fix round is opened for that check on that head, and if it is failing it is left for a person's confirmation. The merge conditions stay the same, and a new head does not inherit the record and starts again from the rerun.
- **Why**: Decided by the user after seeing factory cases that failed because of flaky tests. A fix round opened for a failure whose cause is not in the change easily makes the check pass by weakening it, so a flaky check is shown to people and rerunning or fixing it is left to them.

## 2026-12-04 — No hold rule on bootstrap PRs

- **Current ADR**: [merge](./0001-merge.md)
- **Change type**: requirement rule change
- **What**: in apply mode a CodeCommit bootstrap PR also got the hold rule of 2 high approvals, like a head not yet judged → Milo sets no hold or tier approval rule on a bootstrap PR, and a person merges it directly under the repository's rules.
- **Why**: A bootstrap PR gets no tier, so the hold was never released, and a new project with only one person could not merge it. The user decided to let a person merge a bootstrap PR directly.

## 2026-12-04 — Record the PR landing settings in the contract

- **Current ADR**: [merge](./0001-merge.md)
- **Change type**: requirement rule change
- **What**: integration, CI rerun (1 per head) and CI fixes in apply mode were always done → the active profile can turn PR landing off (`landing.enabled`) and sets the number of reruns to 0 or 1 (`landing.ciRetries`, default 1).
- **Why**: Per-project settings that already existed in the implementation and the configuration reference were missing from the contract. The user decided to align the contract with the implementation.

## 2026-11-27 — Hold on the same head whose judgment became void

- **Current ADR**: [merge](./0001-merge.md)
- **Change type**: requirement rule change
- **What**: only a new head and a head whose judgment was cleared by a criteria revision change were held at 2 until rejudged → even if the head is the same, when its judgment becomes void (members, reviewers, baseline, profile, criteria revision) it is held at 2 within the next dispatcher pass until rejudged. The same head of a stopped PR keeps its existing rule.
- **Why**: The implementation review reproduced a counterexample in which a low head whose judgment was cleared by another input change stayed at 0 approvals until rejudged, opening a person's direct merge without approval, and the user chose the same hold for every invalidation.
- **What is now void**: the reading that the same head whose judgment alone became void keeps its earlier rule until rejudged.

## 2026-11-26 — Limit of provider enforcement on a PR with neither a reviewer nor a rule

- **Current ADR**: [merge](./0001-merge.md)
- **Change type**: requirement rule change
- **What**: observable evidence that the provider always enforces approvals → the absence of provider enforcement on a new head of a PR with neither an active reviewer nor a Milo rule is kept as a limitation, and Milo does not merge and shows the reason.
- **Why**: An approval rule with no approvers lets anyone's approval pass, so no rule that would block this case can be made. The user decided to record it as a limitation and show the reason.
- **What is now void**: provider enforcement in this case.

## 2026-11-26 — The rule on the same head of a stopped PR, and CodeCommit apply without reviewers

- **Current ADR**: [merge](./0001-merge.md)
- **Change type**: requirement rule change
- **What**: the rule on the same head of a stopped PR and projects without reviewers were undefined → the same head keeps the rule of its judgment, and CodeCommit apply mode can be turned on only with an active reviewer, and if all of them are removed Milo's requests and merges stop.
- **Why**: The implementation review showed that an approval rule with no approvers lets anyone's approval pass, so an unsatisfiable rule cannot be made that way, and the user decided to reject apply without reviewers. The same head of a stopped PR is code already judged, so it keeps its existing rule.
- **What is now void**: CodeCommit apply turned on without reviewers.

## 2026-11-26 — Block direct merges of a PR with neither a rule nor an eligible reviewer

- **Current ADR**: [merge](./0001-merge.md)
- **Change type**: requirement rule change
- **What**: a PR that had no Milo rule got no approval rule if there was no eligible reviewer → direct merges are blocked with a rule whose approvers are the project reviewers and whose required number is larger than the number of them.
- **Why**: The implementation review reproduced that when a PR that was originally low got a new head and there was no eligible reviewer, the person who pushed could merge without approval, and the user decided to block it with a rule that cannot be satisfied.
- **What is now void**: direct merges left possible without a rule.

## 2026-11-26 — Time the approval rule hold to the next dispatcher pass

- **Current ADR**: [merge](./0001-merge.md)
- **Change type**: requirement rule change
- **What**: hold immediately when the head changes → hold within the next dispatcher pass that sees that head (at most 1 minute), and keep the short window before it as a known limitation.
- **Why**: The implementation review showed a window from a person's push until the first processing in which the earlier number of approvals remains, and the user decided to hold within the next pass without additional event infrastructure.
- **What is now void**: the reading that the hold is immediate.

## 2026-11-26 — Set the CodeCommit approval rule to 2 while judging again

- **Current ADR**: [merge](./0001-merge.md)
- **Change type**: requirement rule change
- **What**: while a new head was being judged again, the previous head's required number of approvals was kept → it is raised to the number for high (2) until the judgment and adjusted after it.
- **Why**: The implementation review showed a gap in which a person could merge in CodeCommit with only the previous number of approvals while the PR was being judged again, and the user decided to raise it to 2 until the judgment.
- **What is now void**: keeping the previous number of approvals during rejudgment.

## 2026-11-25 — PRs with a person's commits, and approval rules without an eligible reviewer

- **Current ADR**: [merge](./0001-merge.md)
- **Change type**: requirement rule change
- **What**: Milo always integrated a Milo PR that had fallen behind → for a PR to which a person committed after Milo's last publication, integration and CI fixes are left to people. The CodeCommit approval rule was always updated to the current eligible reviewers → if there are 0 eligible reviewers, the previous rule is kept and Milo's merge is blocked.
- **Why**: The user adopted the current implementation after the implementation review. Milo does not integrate on top of a person's commit or modify that head, and a rule with no approvers lets any approval pass.

## 2026-11-24 — Fix rounds for CI that still fails after a rerun

- **Current ADR**: [merge](./0001-merge.md)
- **Change type**: requirement rule change
- **What**: if required CI still failed after 1 rerun per head, it was left as a failure → in apply mode, within the remaining rounds and active time, a fix round is opened at the verified PR head with the CI name, conclusion and a log excerpt with secrets removed as evidence. There is 1 fix round for the same head and the same failure.
- **Why**: The user decided that, as in Symphony, the agent fixes CI failures too. This keeps an approved request from stopping until a person fixes it.

## 2026-11-23 — Automate PR landing

- **Current ADR**: [merge](./0001-merge.md)
- **Change type**: requirement rule change
- **What**: when the target branch moved, the PR waited as needing integration → in apply mode Milo updates the PR with an integration commit that preserves the history, an isolated task resolves conflicts, and failed required CI is rerun 1 time per head.
- **Why**: So that an approved PR does not stop at the merge step because of integration, conflicts or flaky CI.

## 2026-11-20 — Add human approval per tier and approval eligibility

- **Current ADR**: [merge](./0001-merge.md)
- **Change type**: requirement rule change
- **What**: conditional merge only for PRs eligible under the auto-merge policy → Milo conditionally merges PRs of every tier after the approvals the tier requires (0 for low, 1 for medium, 2 for high, or the protection rule's number if larger) are met. Approvals are a project reviewer's approvals of the current head, counted per member, and exclude the requester, authors of people's commits, Milo and automation accounts. On CodeCommit the provider enforces the number of approvals with a PR approval rule and only fast-forward merge is used. On GitHub it is enforced only in Milo's merge. Milo does not merge a weakening change.
- **Why**: The user asked that Milo also merge PRs of the 1-reviewer and 2-reviewer tiers once the required approvals are gathered, and that GitHub protection rules not block PRs outside Milo.
- **What is now void**: the scope in which Milo merged only PRs eligible under the auto-merge policy.
