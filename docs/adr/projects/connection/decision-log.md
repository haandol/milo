# Decision Log: projects/connection

This document is the **major decision-change history** of the projects/connection category. Each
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

## 2026-12-12 — Total size limit of the repository snapshot and omission of binary content

- **Current ADR**: [connection](./0001-connection.md)
- **Change type**: requirement value change
- **What**: A GitHub snapshot carried the content of files of 2 MiB or less with no total limit, and a CodeCommit snapshot carried content in path order up to 64 MiB of raw size and replaced the rest (text included) with blob identifiers → for both providers, only binary content is left out, largest first, so that the encoded size fits within the 48 MiB limit, keeping the content digest, kind and mode, and when text alone exceeds it, no snapshot is created and the work fails with the limit-exceeded reason.
- **Why**: For a repository with many binaries, the snapshot written in base64 exceeded the 64 MiB work input limit, so work from the baseline on was retried endlessly as an infrastructure failure. The user decided to leave out binary content, largest first, and to fail with a clear reason when text alone exceeds the limit.
- **What is now void**: The behavior of leaving out the content of text files over the limit in a CodeCommit snapshot and continuing, and the comparison in which the same file was carried with a different digest in each snapshot.

## 2026-11-26 — Stop merging and requesting reviews on a connection that loses a capability after apply mode is on

- **Current ADR**: [connection](./0001-connection.md)
- **Change type**: requirement rule change
- **What**: Capabilities confirmed only when apply mode is activated → when any capability becomes unconfirmed after apply mode is on, the mode is kept and Milo's review requests and merges stop.
- **Why**: The implementation review reproduced a counterexample in which Milo merged even though the capability to read CI or confirm review approvals had become unconfirmed after apply mode was on, and the user decided to stop while keeping the mode.
- **What is now void**: The behavior of continuing to merge on the capability confirmation at activation alone.

## 2026-11-20 — Tier handling on CodeCommit and project reviewer registration

- **Current ADR**: [connection](./0001-connection.md)
- **Change type**: requirement rule change
- **What**: CodeCommit was manual review only, because labels, reading CI and conditional merge were unavailable → build results of the exact source commit from registered CodeBuild projects are read as CI, PR approval rules are used to request reviewers and confirm approvals, and apply mode is used with a fast-forward conditional merge. Requesting reviewers and confirming approvals is added as an independent capability. The administrator registers as a reviewer, regardless of role, a provider user linked to a project member (1 per provider) and the commit author email. CodeCommit reviewers are limited to IAM users of the same account and IAM Identity Center sessions, and only administrators see the commit author email.
- **Why**: The user required that, on both GitHub and CodeCommit, PRs be merged directly or merged after approval by 1 or 2 reviewers, depending on the review tier, and decided to allow every member as a reviewer and exclude only the requester. The implementation review confirmed the risk of impersonation through ordinary role session names, so the user decided to accept only IAM users and SSO sessions, and decided to limit the visibility of reviewer emails to administrators.
- **What is now void**: The rejection of activating label and automatic merge policies for CodeCommit projects.

## 2026-11-13 — Add AWS CodeCommit connections

- **Current ADR**: [connection](./0001-connection.md)
- **Change type**: requirement rule change
- **What**: New connections and work supported on GitHub → new connections and work supported on GitHub or AWS CodeCommit, selected by the administrator. The rejection of GitLab and the preservation of its history remain.
- **Why**: The user required that a CodeCommit repository can also be selected and connected in the project connection.

## 2026-11-10 — Settle the source scope on GitHub

- **Current ADR**: [connection](./0001-connection.md)
- **Change type**: requirement rule change
- **What**: GitHub and GitLab supported → new connections and work supported on GitHub, and existing GitLab history preserved.
- **Why**: The user confirmed that work proceeds on GitHub and that GitLab is not used.
