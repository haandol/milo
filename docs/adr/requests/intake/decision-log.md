# Decision Log: requests/intake

This document is the **major decision-change history** of the requests/intake category. Each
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

## 2027-01-01 — No confirmation of an event's target or order

- **Current ADR**: [intake](./0001-intake.md)
- **Change type**: requirement rule change
- **What**: at intake, an event with no mapping or with several candidate repositories waited for target confirmation → no such wait; the target is the repository of the connection's project. An event whose revision order cannot be determined needed a contributor's confirmation → an event that is not newer than the newest one recorded for the same source object on the same connection is only recorded and changes no request.
- **Why**: A connection belongs to one project and a project to one repository, so the target is never open. The order is decided by the time the source gives each event, so there is nothing for a person to confirm. The user decided to remove both confirmations.

## 2026-12-28 — Tell the requester why planning returned the request

- **Current ADR**: [intake](./0001-intake.md)
- **Change type**: requirement rule change
- **What**: the status comment held no model output but the ticket review items → while a request waits on a scenario that planning reported as impossible, it also shows planning's reasons, with secrets removed, and what the requester must do.
- **Why**: Only an edit of the ticket ends that wait, and the comment said only that a decision was awaited, so the requester could not know it.

## 2026-12-12 — Scope of the Linear write permission check and classification of permission denials

- **Current ADR**: [intake](./0001-intake.md)
- **Change type**: behavior-changing bug fix
- **What**: every write that Linear rejected with a GraphQL error was a conflict (for reads, provider unavailable), and a conflict on a comment update was taken as a deleted comment → permission and authentication errors (`forbidden`, `authentication error`) are a provider denial (`provider_denied`) for both reads and writes, and no new comment is created. The contract states that the write permission check for Linear proves only team read access.
- **Why**: A check before use on a production repository found that Linear has no query that reports a key's permissions, so a read-only key also becomes a verified connection, and that key's write denials were recorded as conflicts and did not appear on the connection as a permission problem.

## 2026-12-08 — Remove webhooks, use polling only

- **Current ADR**: [intake](./0001-intake.md)
- **Change type**: requirement rule change
- **What**: authenticated webhook deliveries and authenticated polling → authenticated polling only. Receiving webhooks from GitHub Issues and Linear, the immediate reread of a connection that received a webhook, and the per-connection webhook signing secret are gone. Detection for a running ticket takes at most one polling interval (default 30 seconds → 60 seconds).
- **Why**: The user chose a safer and simpler setup by removing the public receiving path and the secret management. The reread already carried the detection guarantee, and once the entry point becomes a Lambda Function URL behind CloudFront OAC, deliveries from providers that cannot attach a body hash cannot be received anyway.

## 2026-12-08 — ALARM on an alarm with an unfinished request, and the alarm prefix of the installation itself

- **Current ADR**: [intake](./0001-intake.md)
- **Change type**: requirement rule change
- **What**: every CloudWatch ALARM transition created a new input revision (a new request) for the same alarm → if that alarm has an unfinished request, no new request is created and the intake record is linked to that request, and only an ALARM after it has finished creates a new input revision. Also, creating a CloudWatch connection whose alarm name prefix can match the installation's own alarm names (`<namespace>-`) is rejected with invalid_input (previously only a warning in the operations guide).
- **Why**: Chosen by the operator before going into production. A flapping alarm repeatedly started analysis and fix work for the same incident, and if the installation's own alarms are taken in, Milo's failures produce Milo's work.
- **What is now void**: the rule that every ALARM transition creates a new input revision.

## 2026-12-04 — Apply required labels regardless of the active state list

- **Current ADR**: [intake](./0001-intake.md)
- **Change type**: requirement rule change
- **What**: required labels were used for selection and holding only when there was an active state list → even without an active state list, only a ticket that has all the required labels starts work, and it is held if it loses a label.
- **Why**: Symphony uses required labels as a condition for assignment and continued progress separately from the state list. This removes the difference in which every ticket is taken in from a repository that sets only labels and no state list.

## 2026-12-01 — Content changes on a reviewed ticket

- **Current ADR**: [intake](./0001-intake.md)
- **Change type**: requirement rule change
- **What**: a ticket content change was connected to the work in progress as a new input revision → a content change on a ticket with the reviewed label is recorded as a revision but does not become work input while the label is present.
- **Why**: The user wanted unreviewed content never to be implemented, and left the decision to review again to a person through the label.

## 2026-11-29 — Put ticket review results in the comment and do not treat Milo's review writes as content changes

- **Current ADR**: [intake](./0001-intake.md)
- **Change type**: requirement rule change
- **What**: the Milo status comment contains no model output → it contains only the ticket review items, with secrets removed. Only status changes and comments written by Milo were not new revisions → labels and the ticket review section of the body are not new revisions either.
- **Why**: The user decided that the dispatcher sends only tickets that passed review to implementation, that the inferred evaluation methods, KPIs and tension metrics are left in both the comment and the body, and that a label is left so that recovery is possible even if the data is lost.

## 2026-11-26 — Reread running tickets on the polling interval tick

- **Current ADR**: [intake](./0001-intake.md)
- **Change type**: requirement value change
- **What**: the source ticket of running work was reread separately 10 seconds after each last reread → it is reread in a batch per connection on every tick of the project's polling interval (default 30 seconds). The immediate reread for connections with a webhook set up is kept.
- **Why**: The 10-second reread kept orchestration awake for about 55 seconds of each minute while work ran, and it added provider reads on every wake-up, so the load grew in proportion to the amount of work. The user decided to follow Symphony's approach of combining reconciliation and assignment in one tick.
- **What is now void**: the 10-second reread independent of the polling interval and "detection within 10 seconds".

## 2026-11-26 — 10-second reread of running tickets and immediate judgment on webhooks

- **Current ADR**: [intake](./0001-intake.md)
- **Change type**: requirement value change
- **What**: tickets of running work were also reread every polling interval (10 seconds to 10 minutes, default 30 seconds), and webhooks immediately reflected only closing and deletion → tickets of running work are reread every 10 seconds regardless of the polling interval, and when a webhook arrives, the ticket it concerns is reread immediately if it has work, and judged by the same rules.
- **Why**: The user sees the ticket as a control surface that replaces an interactive CLI, and required that work stop within about 10 seconds when a person moves a running ticket out of work. Webhooks need an integration on the tracker side and can be blocked, so the user decided that without a webhook, polling must keep the same time. A move between Todo and In Progress does not stop the work, because both are states eligible for work.

## 2026-11-26 — Apply a ticket's hold and closing to child requests too

- **Current ADR**: [intake](./0001-intake.md)
- **Change type**: requirement rule change
- **What**: hold and closing applied only to the ticket's request → they also apply to the child requests that came from that ticket and to their runs.
- **Why**: The implementation review reproduced a counterexample in which child requests kept running, publishing and merging even after the decomposed ticket was moved to Backlog or Done. Symphony stops an issue's runs when the issue leaves the active state or closes (SPEC §8.5 Active Run Reconciliation), so following the user's criterion (when in doubt, follow Symphony), the same rule was applied to child requests.
- **What is now void**: child requests that continue regardless of the ticket's state.

## 2026-11-26 — Stop Milo's actions on the PR of a held request

- **Current ADR**: [intake](./0001-intake.md)
- **Change type**: requirement rule change
- **What**: hold blocked only new runs → on the open PRs of a held request, Milo's merge, integration, CI rerun and fix rounds also stop and the reason is shown.
- **Why**: The implementation review showed that Milo could merge, integrate and rerun on that request's PR even while held, and the user decided to stop Milo's actions during a hold.
- **What is now void**: continued PR processing during a hold.

## 2026-11-25 — Hold for tickets that cannot be reread

- **Current ADR**: [intake](./0001-intake.md)
- **Change type**: requirement rule change
- **What**: a ticket missing from the reread result was not judged, and a delivered ticket deletion canceled the request → a ticket that was deleted or that the connection cannot see, and a delivered ticket deletion, all hold the request and send stop intent to running work, and the hold is released when the ticket is visible again.
- **Why**: The user specified that running work must reflect the deletion of its own ticket, as in Symphony. This keeps the work of a deleted ticket from continuing to run and using up the limits.

## 2026-11-23 — Selection and recheck based on ticket state

- **Current ADR**: [intake](./0001-intake.md)
- **Change type**: requirement rule change
- **What**: judged only by creation, content change and closing events → selected by active and terminal state lists and required labels, and tickets being worked on are reread every polling interval: stop if terminal, and hold then resume if inactive or a label is lost.
- **Why**: The user decided that, as in Symphony, work stops and its progress is preserved when a person moves the ticket out of work.

## 2026-11-23 — Reflect status on the ticket

- **Current ADR**: [intake](./0001-intake.md)
- **Change type**: requirement rule change
- **What**: intake only (nothing written to the ticket) → Jira, Linear and GitHub Issue connections with verified write permission by default reflect the Milo status comment and the mapped status transitions on the ticket.
- **Why**: The requester must see the progress inside the ticket tool, and the user chose on by default.

## 2026-11-10 — Settle the source scope on GitHub

- **Current ADR**: [intake](./0001-intake.md)
- **Change type**: requirement rule change
- **What**: five event providers → four providers: Jira, GitHub Issue, Linear and CloudWatch Alarm. Existing GitLab history is preserved.
- **Why**: The user confirmed that they proceed with GitHub and do not use GitLab.
