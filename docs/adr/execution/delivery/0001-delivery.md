# ADR 0001: Deliver one logical change as a PR without duplicates

## Status

Accepted (2026-12-08)

## Purpose

Developers must be able to review the result of an automated change as a PR in the repository they already know. A lost publish response or a follow-up request must not publish the same change twice or overwrite edits that a person added.

## Decision Drivers

- A lost write response must be distinguished from an actual remote failure.
- Edits that a person adds to the same remote branch are not owned by the automated change.
- Development checks and the acceptance verdict of external CI are different things.
- Before production use, the operator decided that the CodeCommit delegated role must not be able to write directly to any branch other than Milo work branches. The naming rule for work branches therefore becomes the boundary of provider permissions.

## Decision

The control service checks the current permissions, remote state and check evidence, then delivers the work branch and PR of one logical change. When a remote response is uncertain, it blocks new writes for the same logical change until a lookup or an administrator's confirmation settles the outcome.

### Requirement contract

#### Required guarantees

| Contract                                                                                                                                                                                                                                                                                                                                                                                                   | Observable evidence                                                                                                                                                                                                              |
| ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Immediately before publishing, the current user permissions, connection, repository and base branch are checked again. The worker returns only a candidate.                                                                                                                                                                                                                                                | After a permission is revoked, nothing is published and the candidate remains.                                                                                                                                                   |
| The only branches the control service writes to in the remote repository are Milo work branches (names starting with `milo/`). The base branch and all other branches change only through PR merges. Publishing, updating, capability checks and cleanup never send a commit, branch creation, branch deletion or branch merge to any other branch.                                                        | During publishing, PR updates, connection checks and canary cleanup, every branch write request the provider receives targets a `milo/` branch, and the head of the base branch moves only through PR merges.                    |
| The PR links the original request, the required approved ADR revisions, the baseline, the purpose of the change, the actual development checks and what is unconfirmed.                                                                                                                                                                                                                                    | The remote PR can be compared with the check evidence for the same code.                                                                                                                                                         |
| Only a change that passes every required development check becomes a regular PR. A change that failed, exhausted a limit or is unconfirmed is preserved as a Draft when it can be delivered safely. A regular PR that is already open is not turned into a Draft when target branch integration or a CI fix reaches the request's limits: it stays as it is, with the reason shown, and is left to people. | The remote PR of a failed check is a Draft and is excluded from tier processing and from Milo merges. An open regular PR of a request that used up its limits is still a regular PR and shows why Milo does nothing more for it. |
| One logical task has at most 1 active PR. A new input revision preserves its relationship to the previous runs and safely updates the same unmerged PR.                                                                                                                                                                                                                                                    | There is one active PR even after a lost response, a duplicate request or a restart.                                                                                                                                             |
| An update checks for remote changes by people, the current base and conflicts, and never reuses an earlier tier, approval or CI verdict for a new diff.                                                                                                                                                                                                                                                    | A safe update uses the same PR, and the versions of the checks and the tier verdict are updated.                                                                                                                                 |
| External CI is shown separately as unconfirmed, pending or successful. The full diff of a PR can be read.                                                                                                                                                                                                                                                                                                  | The management API gives development checks, external CI and acceptance evidence as separate values, so that a passed development check cannot be mistaken for a passed acceptance test.                                         |

#### Prohibitions

| Contract                                                                                                                                                         | Observable evidence                                                                                                                           |
| ---------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------- |
| Remote changes by a person or another run are never overwritten. No change never creates an empty PR, and an already merged PR is never reused for a new change. | There is no improper write for a remote conflict, an empty change or an already merged result.                                                |
| While a request is held or after it is canceled, nothing is published for it: no new branch write, PR or PR update.                                              | A change that finished while its request was held is not published before the hold ends, and a change of a canceled request is not published. |

#### Failure guarantees

| Contract                                                                                                                                                                                                                                                                                                                                                                  | Observable evidence                                                                                                                                                                   |
| ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| When the response to a push, creation or update is lost, the actual remote state is looked up. If it cannot be confirmed, the outcome needs confirmation, and it is never resolved by retrying the write.                                                                                                                                                                 | A lost response after a remote success does not cause a duplicate publish.                                                                                                            |
| A candidate that exceeds the provider's commit limit (for CodeCommit, 100 files per commit and 6MB per file) is rejected before any branch or commit is written, and that rejection is a confirmed non-publication. One candidate is never split into several commits for publishing. A write that the provider rejects because of a limit is also a confirmed rejection. | A candidate that changes 101 files ends with the limit-exceeded reason and without an outcome that needs confirmation, and the next write for the same logical change is not blocked. |
| A mismatch between the checks and the change denies regular PR eligibility, and a remote error or conflict preserves the original candidate and the changes made by people.                                                                                                                                                                                               | After an evidence mismatch or a write failure, the original state and evidence can be retrieved.                                                                                      |

### Behavior Flow

```mermaid
flowchart LR
  N0["Candidate change and checks"]
  N1["Check current permissions and remote"]
  N2["Regular or Draft PR"]
  N3["Record the actual remote result"]
  N0 --> N1 --> N2 --> N3
```

## Alternatives

Resending the same write when a publish response is missing can duplicate a PR that was already created. The adopted delivery method links the logical task to its remote identifiers and checks the existing remote state first.

## Consequences

Follow-up input with the same purpose is linked to the unmerged PR, and additional changes by people are protected. When the remote outcome is uncertain or a person has made edits, automatic delivery must be held and confirmed.

## Related

- [execution/change](../change/0001-change.md)
- [projects/connection](../../projects/connection/0001-connection.md)
