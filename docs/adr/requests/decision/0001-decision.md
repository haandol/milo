# ADR 0001: User confirmation of the exact ADR revision

Summary: The requirement owner confirms only an exact revision of the owning ADR; unrelated approvals are kept, model and profile adoption stay separate, and a returned candidate is redrafted from the owner's opinion.

## Status

Accepted (2026-12-28)

## Purpose

The user who proposed a requirement must confirm the wanted functionality, impact and completion criteria before code is generated. Turn the terms, rules and responsibilities of each business boundary, and the handoffs that cross boundaries, into concrete implementation contracts, and bind approval to the document revision actually reviewed and its related premises, so that earlier consent is not reused for a changed meaning. When the user returns a candidate, their opinion leads to a new candidate for the same request, so that the request does not stop there.

## Decision Drivers

- An approval claim by a model or a ticket cannot stand in for a person's decision.
- The implementation scope is complete only when each of several prerequisite decisions is confirmed.
- A returned candidate that only waits stops the request until someone restarts it by hand, although the person who returned it has already said what is wrong (user decision).
- A choice of implementation detail is not subject to additional requirement approval as long as it does not change the approved contract.

## Decision

From the existing ADRs, the code and the active ontology, produce candidates that carry the decision, impact, completion criteria and prerequisite decisions for each business boundary. Reuse or revise the ADR that owns the same decision. Only an administrator, or a contributor who started the requirement or was assigned to it, approves, requests changes to, or rejects the current candidate.

A change request and a rejection carry the person's opinion. Milo takes it up in a new candidate for the same request, and that candidate waits for confirmation like the first one. To end the request instead, the person cancels it or closes its ticket.

### Requirement contract

#### Required guarantees

| Contract                                                                                                                                                                                                                                                                                     | Observable evidence                                                                                                                                                                                 |
| -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| New requirements from direct input and from events go through the same analysis. The candidate shows the reuse, revision or addition of existing decisions, the impact and the completion criteria.                                                                                          | For a functional requirement such as a delivery status filter, a candidate that preserves the original text and the related decisions can be reviewed.                                              |
| Approval is bound to the reviewed body, revision and related premises and to the approver's current permission.                                                                                                                                                                              | The approved revision matches the revision in the code task's input.                                                                                                                                |
| Each required decision is identified individually, and reviewing them as a group is supported. Only a scope whose prerequisite decisions are all confirmed is implemented.                                                                                                                   | If one prerequisite decision is unconfirmed, that implementation waits.                                                                                                                             |
| A meaningful change to a document or premise causes re-review of only the affected approvals. An implementation choice that preserves the contract keeps the existing approval.                                                                                                              | A change of meaning invalidates the outdated approval, but a mere implementation change does not require repeated approval.                                                                         |
| Change requests, rejections, and the history of earlier candidates and judgments are preserved. A refused save changes nothing and names the reason, so the input can be sent again.                                                                                                         | After a rejection the history can be viewed with no code generated, and after a refused save the candidate and its revision are as before.                                                          |
| A person who requests changes to a candidate or rejects it states their opinion.                                                                                                                                                                                                             | A change request or rejection without an opinion is not accepted, and the candidate stays as it was.                                                                                                |
| When a candidate or a group of candidates is returned (changes requested or rejected), Milo redrafts what was returned once for the same request with the opinion as input, without anyone restarting the request. The opinion is not an approval of the new candidate.                      | After one return there is one redraft, the new revision is shown with the opinion it took up, and no code starts before that revision is confirmed.                                                 |
| A redraft counts against the request's cumulative token limit and never resets it.                                                                                                                                                                                                           | The usage after a redraft is the earlier usage plus that of the redraft.                                                                                                                            |
| A redraft keeps the goal, required scenarios and completion criteria fixed in the request's input. They change only through a new input revision of the request; for a ticket request, that is an edit of the ticket.                                                                        | When an opinion asks to drop a required scenario, the new candidate still has the scenario and says that the ticket has to change for it.                                                           |
| When planning reports that an approved scenario cannot be carried out or must change, the request waits for the requirement owner again and no code work starts. The scenario changes only through a new input revision of the request, whose code work replaces the work that was returned. | After a plan that disputes a scenario there is no code change and no PR; after the requester corrects the ticket and it passes its review, the corrected scenario is planned, delivered and merged. |
| Each decision candidate presents the implementation contract for its business boundary, business rules and handoff conditions, and independent observation criteria.                                                                                                                         | In a requirement that spans several contexts, it is clear which decision implements which rule or handoff and what determines completion.                                                           |
| An ADR that covers the same decision question and the same business and system boundary is reused or revised. An ADR is added only for a decision with no separate owner or for a branch that is to be maintained independently.                                                             | Changing a business rule does not create a new authoritative document that duplicates an existing decision, and only the new decisions that are needed are confirmed separately.                    |
| A candidate that changes the business meaning or process in the ontology, or the contract of the agent workflow, shows the separate adoption conditions and impact of the related model or profile.                                                                                          | Even after the ADR is confirmed, a model or profile that needs administrator adoption waits, and that confirmation does not stand in for permission to run code.                                    |

#### Prohibitions

| Contract                                                                                                                                                                         | Observable evidence                                                                                   |
| -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------- |
| Consent from a user without approval permission, a model or a ticket body is never recorded as approval. Code never starts in an unapproved, rejected or change-requested state. | There are 0 cases of code generated without approval and 0 approval records without permission.       |
| A model never reduces a requirement or weakens a verification criterion and substitutes the result as approved.                                                                  | If the candidate omits or weakens anything in the approved scope, it is not passed to implementation. |

#### Failure guarantees

| Contract                                                                                                                                                                      | Observable evidence                                                                                                         |
| ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------- |
| A tool or analysis failure, or a conflict with an existing decision, preserves the original text, the candidate and the reason confirmation is needed.                        | After a failure or conflict the original requirement remains, and there is no new approval or code task.                    |
| If a redraft fails, or the request's limit does not allow one, the returned candidate, the opinion and the reason are preserved and the request keeps waiting for a decision. | After a failed redraft or an exhausted limit there is no new approval or code task, and the reason is shown on the request. |
| If the outcome of saving an approval is uncertain, the approval state of the current candidate is looked up and approval is never assumed.                                    | After a lost response, approval is not applied to a new revision.                                                           |

### Behavior Flow

```mermaid
flowchart LR
  N0["New requirement"]
  N1["Owning ADR candidates and prerequisite decisions"]
  N2["Review of the current revision"]
  N3["Check permission, premises and related adoption conditions"]
  N4["Fixed implementation input"]
  N0 --> N1 --> N2 --> N3 --> N4
  N2 -- "Returned with an opinion" --> N1
```

## Alternatives

A returned candidate can wait until the requester edits the request's source, or be redrafted from the opinion. Waiting spends no tokens, but the person has to say the same thing again in the ticket. Redrafting spends one drafting run per returned candidate, without analyzing the request again, and the request's cumulative limit bounds it. The opinion is about the candidate, not about the requirement, so Milo redrafts; a change to the requirement itself still goes through the source.

The required decisions can be confirmed individually or reviewed as a group. Both ways must preserve the body, the revision, the related premises and the approval state of each prerequisite decision, and neither approves a new revision on the basis of broad past consent.

## Consequences

The contract the user confirmed can be connected to the actual code work. If the meaning changes or a prerequisite decision is unconfirmed, the affected scope needs re-review, and rejections and change requests also remain in the history and lead to a new candidate. Each returned candidate costs one more drafting run from the request's limit.

## Related

- [requests/analysis](../analysis/0001-analysis.md)
