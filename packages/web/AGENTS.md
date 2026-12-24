# Browser Console

Follow root `DESIGN.md`. Components render state and emit intent; client/composables own HTTP access. The server owns permissions, approval, policy, and job state. Never infer authority from a button's visibility or a PR label.

Preserve form input and the reviewed revision on errors. Clear project-specific transient selections when switching projects. Use labelled native controls, visible keyboard focus, text status, and live announcements. Render untrusted content as text. Test the actual browser flow in isolated contexts, including denied actions and stale revisions.

Write every fixed text in Korean in the code and give its English in `src/messages/en/` in the same change. Use ``t`…${value}…` `` for the console's own texts and `say(text)` for texts the server or `@milo/core` supplies and for texts kept in module constants; call both while rendering, never at module load. Translate a whole sentence, not joined fragments. Never pass text that people or agents wrote to either. `src/messages/messages.test.ts` fails on a text without English and on English no text uses.
