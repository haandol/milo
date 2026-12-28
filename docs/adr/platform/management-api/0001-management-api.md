# ADR 0001: Management through an API and a specification, without a built-in screen

Summary: Milo ships no management screen or command-line tool. It offers one management API with an OpenAPI document and a screen specification, from which each installation's user has a screen built in the form they want.

Date: 2026-12-28

## Status

Accepted (2026-12-28)

## Purpose

Milo leaves judgments to people: confirming decisions, adopting baselines and models, activating criteria and profiles, naming reviewers, and settling uncertain outcomes. People also have to follow the factory's work. Teams want to do this in different forms: a page of their own portal, a small tool, or a screen with only the parts they use. A screen that Milo builds fits none of them exactly, and it has to be maintained with every change of the server. This decision keeps the judgments and the information the same for everyone while each user gives them the form they want.

## Decision Drivers

- The user decided that Milo provides no management screen of its own, and that a user has one built by their own agent, in the form they want, from an OpenAPI document and `SPEC.md` alone.
- The user decided that Milo provides no other implementation of it either, such as a command-line tool or a sample screen.
- The user decided that the management API stays with all its checks. Permissions, revisions and states were always judged there, so removing the screen removes no protection.
- An agent that builds a screen knows only what the documents say. A document that differs from the server, or that leaves out what a person must know before a judgment, leads to a wrong screen and then to a wrong judgment.
- Constraint: people sign in with the installation's managed login and a session cookie that belongs to the installation's own address ([platform/runtime](../runtime/0001-managed-platform.md)).

## Decision

Milo offers the management API as the only way in for people and tools, and two documents beside it. The OpenAPI document, `contracts/http/openapi.yaml`, is the definition of the API's operations, inputs, answers and required roles. `SPEC.md` describes what a management screen shows and lets a person do, which operation each part uses, and which rules a screen must keep so that a person's judgment stays informed and their own. It refers to the OpenAPI document and does not repeat it.

The form of the screen is the user's choice: its layout, technology, language and the parts it has. An installation keeps an empty place at its own address where the user puts the built screen. Sign-in and the API work at the same address.

```mermaid
flowchart LR
  Spec["SPEC.md"] --> Agent["The user's agent"]
  Api["contracts/http/openapi.yaml"] --> Agent
  Agent -- "builds" --> Screen["The user's own screen"]
  Screen -- "session of a person" --> Management["Management API<br/>permissions · revisions · states"]
  Management --> State["Canonical state"]
```

### Requirement contract

**Required guarantees**

| Contract                                                                                                                                                   | Observable evidence                                                                                                                                                                                              |
| ---------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Milo ships no management screen, command-line management tool or sample of one.                                                                            | A new installation and the local environment answer with no screen, and the repository holds no source of one.                                                                                                   |
| The OpenAPI document describes every operation of the management API and no other: its method, path, inputs, answers and the role it needs.                | The repository's checks fail when an operation is missing from the document, when the document names one the server does not have, and when a recorded answer or an accepted input does not fit its description. |
| `SPEC.md` describes every judgment Milo leaves to people in the management API, with what the person must see before it and the operation that carries it. | Every operation `SPEC.md` names is in the OpenAPI document, and every operation that writes for a person is named in `SPEC.md`.                                                                                  |
| `SPEC.md` separates the rules every screen must keep from the parts whose form is free.                                                                    | A reader finds the binding rules in one place, and the rest is marked as a description that a screen may follow, change or leave out.                                                                            |
| The installation serves the screen the user put in its place at the installation's address. A person who opens it can sign in there and use the API.       | A page put in that place is served at the installation's address, and requests under `/api` at the same address reach the API.                                                                                   |
| The fixed texts the API supplies are Korean.                                                                                                               | A reason or an error in an answer is the Korean text the record holds.                                                                                                                                           |

**Permission rules**

| Contract                                                                                                                                          | Observable evidence                                                                                     |
| ------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------- |
| The API checks permission, revision and state for every request in the same way, whatever sends it. What a screen shows or hides decides nothing. | A request below the role the document states is refused and changes nothing, whichever client sends it. |

**Prohibitions**

| Contract                                                                         | Observable evidence                                                     |
| -------------------------------------------------------------------------------- | ----------------------------------------------------------------------- |
| Installing or updating Milo does not write, replace or delete the user's screen. | After an update the files in the screen's place are the same as before. |

**Failure guarantees**

| Contract                                                                                                                   | Observable evidence                                                                                                                                      |
| -------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Without a screen, or with a broken one, the factory goes on working and keeps waiting where a person's judgment is needed. | A ticket is taken in and worked on to its PR in an installation without a screen, and a request that needs a decision stays waiting and is not approved. |

**Relied-on boundary**

- Hosting and sign-in ([platform/runtime](../runtime/0001-managed-platform.md)): the installation's address serves static files from a private store and sends `/api` to the API. The managed login with MFA gives a person a session cookie for that address. A screen at another address receives no session.
- Preparation of a project ([projects/onboarding](../../projects/onboarding/0001-onboarding.md)): the installation agent connects a project without a screen. It makes none of the judgments that belong to people.

## Alternatives

**Keep the built-in console.** People could judge right after the installation without building anything. However, every user gets the same form, and each change of the server also needs a change of the screen, of its two languages and of its browser checks. The user chose to leave the form to each user.

**Provide a small command-line tool for people's judgments.** People could decide without a screen. However, it is one more form that Milo chooses and maintains, and its sign-in would need another way to receive a session. The user decided against any implementation.

**Provide only the OpenAPI document.** It is the smallest thing to maintain. However, it says what can be sent, not what a person must see before sending it, such as the exact revision or the difference between an unknown and a failed result.

## Consequences

### Positive

- A user gets the form they want, and can change it without waiting for a Milo release.
- Milo's change of an operation is complete with the server, the OpenAPI document and `SPEC.md`.

### Negative

- After an installation, people cannot confirm decisions, adopt a business model or name reviewers until their screen is built.
- The user maintains the screen. An update of Milo can add states or operations that an older screen does not show.
- A screen in another language needs its own translation of the Korean texts the API supplies.

### Risks

- A screen can show wrong information, for example an old revision as the current one. The API refuses a judgment on an old revision, but it cannot know what the person saw. `SPEC.md` therefore states these rules as binding.

## Related

- [Operating platform](../runtime/0001-managed-platform.md)
- [Dashboard data and telemetry](../observability/0001-observability.md)
- [Factory preparation](../../projects/onboarding/0001-onboarding.md)
