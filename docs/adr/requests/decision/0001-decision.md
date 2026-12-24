# ADR 0001: User confirmation of the exact ADR revision

## Status

Accepted (2026-11-10)

## Purpose

The user who proposed a requirement must confirm the wanted functionality, impact and completion criteria before code is generated. Turn the terms, rules and responsibilities of each business boundary, and the handoffs that cross boundaries, into concrete implementation contracts, and bind approval to the document revision actually reviewed and its related premises, so that earlier consent is not reused for a changed meaning.

## Decision Drivers

- An approval claim by a model or a ticket cannot stand in for a person's decision.
- The implementation scope is complete only when each of several prerequisite decisions is confirmed.
- A choice of implementation detail is not subject to additional requirement approval as long as it does not change the approved contract.

## Decision

From the existing ADRs, the code and the active ontology, produce candidates that carry the decision, impact, completion criteria and prerequisite decisions for each business boundary. Reuse or revise the ADR that owns the same decision. Only an administrator, or a contributor who started the requirement or was assigned to it, approves, requests changes to, or rejects the current candidate.

### Requirement contract

#### Required guarantees

| Contract                                                                                                                                                                                                                         | Observable evidence                                                                                                                                                              |
| -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| New requirements from direct input and from events go through the same analysis. The candidate shows the reuse, revision or addition of existing decisions, the impact and the completion criteria.                              | For a functional requirement such as a delivery status filter, a candidate that preserves the original text and the related decisions can be reviewed.                           |
| Approval is bound to the reviewed body, revision and related premises and to the approver's current permission.                                                                                                                  | The approved revision matches the revision in the code task's input.                                                                                                             |
| Each required decision is identified individually, and reviewing them as a group is supported. Only a scope whose prerequisite decisions are all confirmed is implemented.                                                       | If one prerequisite decision is unconfirmed, that implementation waits.                                                                                                          |
| A meaningful change to a document or premise causes re-review of only the affected approvals. An implementation choice that preserves the contract keeps the existing approval.                                                  | A change of meaning invalidates the outdated approval, but a mere implementation change does not require repeated approval.                                                      |
| Change requests, rejections, and the history of earlier candidates and judgments are preserved. The confirmation screen supports keyboard operation and keeps the input after an error.                                          | After a rejection the history can be viewed with no code generated, and the input remains after a save error.                                                                    |
| Each decision candidate presents the implementation contract for its business boundary, business rules and handoff conditions, and independent observation criteria.                                                             | In a requirement that spans several contexts, it is clear which decision implements which rule or handoff and what determines completion.                                        |
| An ADR that covers the same decision question and the same business and system boundary is reused or revised. An ADR is added only for a decision with no separate owner or for a branch that is to be maintained independently. | Changing a business rule does not create a new authoritative document that duplicates an existing decision, and only the new decisions that are needed are confirmed separately. |
| A candidate that changes the business meaning or process in the ontology, or the contract of the agent workflow, shows the separate adoption conditions and impact of the related model or profile.                              | Even after the ADR is confirmed, a model or profile that needs administrator adoption waits, and that confirmation does not stand in for permission to run code.                 |

#### Prohibitions

| Contract                                                                                                                                                                         | Observable evidence                                                                                   |
| -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------- |
| Consent from a user without approval permission, a model or a ticket body is never recorded as approval. Code never starts in an unapproved, rejected or change-requested state. | There are 0 cases of code generated without approval and 0 approval records without permission.       |
| A model never reduces a requirement or weakens a verification criterion and substitutes the result as approved.                                                                  | If the candidate omits or weakens anything in the approved scope, it is not passed to implementation. |

#### Failure guarantees

| Contract                                                                                                                                               | Observable evidence                                                                                      |
| ------------------------------------------------------------------------------------------------------------------------------------------------------ | -------------------------------------------------------------------------------------------------------- |
| A tool or analysis failure, or a conflict with an existing decision, preserves the original text, the candidate and the reason confirmation is needed. | After a failure or conflict the original requirement remains, and there is no new approval or code task. |
| If the outcome of saving an approval is uncertain, the approval state of the current candidate is looked up and approval is never assumed.             | After a lost response, approval is not applied to a new revision.                                        |

### Behavior Flow

```mermaid
flowchart LR
  N0["New requirement"]
  N1["Owning ADR candidates and prerequisite decisions"]
  N2["Review of the current revision"]
  N3["Check permission, premises and related adoption conditions"]
  N4["Fixed implementation input"]
  N0 --> N1 --> N2 --> N3 --> N4
```

## Alternatives

The required decisions can be confirmed individually or reviewed as a group. Both ways must preserve the body, the revision, the related premises and the approval state of each prerequisite decision, and neither approves a new revision on the basis of broad past consent.

## Consequences

The contract the user confirmed can be connected to the actual code work. If the meaning changes or a prerequisite decision is unconfirmed, the affected scope needs re-review, and rejections and change requests also remain in the history.

## Related

- [requests/analysis](../analysis/0001-analysis.md)
