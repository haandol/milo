# ADR 0001: The console in Korean and English

Date: 2026-12-24

## Status

Deprecated (2026-12-28)

## Purpose

Milo's console, and the reasons and results its API reports there, were written only in Korean. A member who does not read Korean could not judge a baseline, a decision, a review tier or an uncertain outcome, although those judgments belong to people. This decision protects that judgment: each member reads the console in Korean or English and sees the same facts, values and conditions in either language, while the canonical records stay one and the same for everyone.

## Decision Drivers

- The user decided that the console screens and the server's messages support both Korean and English.
- Members of one project may read different languages at the same time, so the language belongs to the member's browser and not to the project or the installation.
- Reasons and results are part of the canonical records, and recorded behavior is compared byte for byte. Changing the language of a record would make the same event look different by who caused it.
- Requests, decisions, plans and reviews are text that people and agents wrote. An automatic translation of that text could change a contract that someone approves.

## Decision

The console shows its own texts, and the fixed texts Milo's server supplies, in the language the member chose. The server keeps recording and answering in one language, Korean, and the console finds the English text of a supplied message when it shows it. Records, permissions, approvals and stored evidence therefore do not depend on a language.

### Requirement contract

**Required guarantees**

| Contract                                                                                                                                                                                                     | Observable evidence                                                                                                  |
| ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | -------------------------------------------------------------------------------------------------------------------- |
| The console offers exactly Korean and English, before and after sign-in, each under its own name.                                                                                                            | The sign-in screen and the signed-in console both offer "한국어" and "English".                                      |
| The language a member chose applies at once and is kept in that browser.                                                                                                                                     | After choosing English and reloading, the console opens in English.                                                  |
| Without an earlier choice, the console uses the first of the browser's preferred languages that it offers, and English when there is none.                                                                   | A browser that prefers Korean opens in Korean, one that prefers French opens in English.                             |
| The fixed texts of the console and the fixed messages of the server that it shows, including errors, reasons, activity and check results, appear in the chosen language with the same values and conditions. | In English, no fixed console text or server message appears in Korean, and each keeps the values of its Korean text. |
| Numbers and dates follow the chosen language.                                                                                                                                                                | The same time and token count appear in each language's format.                                                      |

**Prohibitions**

| Contract                                                                                                                                                                 | Observable evidence                                                                        |
| ------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | ------------------------------------------------------------------------------------------ |
| Text that people or agents wrote (requests, decisions, plans, review findings, names, source and logs) is shown as written and is never translated, in whole or in part. | A Korean request title and an agent's Korean summary are unchanged in the English console. |
| The chosen language changes no record, permission, approval or API answer.                                                                                               | Two members using different languages read the same stored values for the same project.    |
| Changing the language does not discard form input or the reviewed revision.                                                                                              | Text typed in a form before the change is still there after it.                            |

**Failure guarantees**

| Contract                                                                                   | Observable evidence                                                |
| ------------------------------------------------------------------------------------------ | ------------------------------------------------------------------ |
| A supplied message without an English text is shown as recorded, never hidden or replaced. | An unknown message appears in Korean in the English console.       |
| When a language cannot be loaded or the choice cannot be stored, the console stays usable. | The console opens in Korean when the English texts cannot be read. |

**Relied-on boundary**

Text Milo writes outside the console — PR bodies and comments, commit messages, ticket comments and the ticket review section — is owned by the delivery, merge and ticket-review decisions. This decision does not change its language. Agents write a ticket's review in the ticket's language, as the ticket-review decision states.

### Alternatives

**The server answers in the member's language.** API clients other than the console would also get English. However, reasons are stored when an event happens, before anyone reads them, so the server would have to store every message as an identifier with values and migrate the existing records.

**One language per installation.** It is the simplest to operate, but members of one project who read different languages could not use it together.

**Translate everything with a model.** It would cover text written by people and agents too, but it could change the meaning of a contract under approval and would send project text through one more model call.

## Consequences

### Positive

- Members who read only English can make the judgments Milo leaves to people.
- Existing records become readable in English without a migration.

### Negative

- A new server message needs its English text in the same change. The repository's checks fail when it is missing.
- An API client other than the console still reads Korean messages.

### Risks

- A supplied message that is rephrased no longer matches its English text and appears in Korean until the text is updated. The same check catches it.

## Related

- [Factory dashboard and telemetry](../observability/0001-observability.md)
- [Servers that run on Rust, and tools that run on Bun](../server-language/0001-server-language.md)
- [Ticket review](../../requests/ticket-review/0001-ticket-review.md)
