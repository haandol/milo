# Decision log

## 2026-12-28 — Retire the two-language console

- **Current ADR**: [console-language](./0001-console-language.md)
- **Change type**: retirement
- **What**: a console that shows its own texts and the server's messages in Korean or English → no console. The server still records and answers in Korean, and a screen that needs another language translates.
- **Why**: The user decided that Milo ships no management screen and that each user has one built from the API's document and specification.

## 2026-12-24 — The console supports Korean and English

- **Current ADR**: [console-language](./0001-console-language.md)
- **Change type**: new decision
- **What**: A console and server messages in Korean only → a console each member reads in Korean or English, with records and text written outside the console unchanged.
- **Why**: Milo is being prepared as an open-source project, and the user decided that the console screens and the server's messages support both languages.
