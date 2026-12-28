# Console verification scenarios

Each scenario starts from `seed.spec.ts` in a fresh browser context and owns a distinct project. Both `pnpm test:e2e` and `pnpm test:browser` run the real console and the Go API against a fresh table of the loopback test DynamoDB; `pnpm test:e2e` refuses an endpoint that is not on loopback. Source providers and model results are controlled substitutes in both suites. Native execution, provider wire protocols, and live AWS readiness have separate checks.

## Project preparation

Start with a fresh isolated browser context and fixture operator. Log in, connect a repository, prepare a baseline, inspect all file coverage, and adopt the unchanged harness. Verify no initialization PR is created. Disable ontology explicitly for the later documentation policy scenario.

In `project-lifecycle.spec.ts`, keep ontology enabled, generate a candidate, inspect its source evidence, and adopt it. Save and activate a finite profile revision while preserving earlier runs' frozen profiles. Pause and resume the project, renew its credential, and disconnect it. A paused or disconnected project must reject new work; existing baseline and ontology evidence must remain readable, and the credential must never appear in state responses.

In `domain-expert-model.spec.ts`, log in as a plain contributor and see neither model generation nor the ontology switch. After the administrator designates that contributor a domain expert, the console offers model generation but still no switch; the expert generates a candidate and adopts it, and the adoption is recorded as the expert's. In a second scenario, approve a request's decision while code work is held, then adopt a model that restates the request's rule: the request must show the meaning-confirmation reasons, offer re-analysis and no code work, and its decision must be back under review without a PR.

In `baseline-harness.spec.ts`, prepare a baseline whose controlled result proposes harness changes. Each change must show whether it is the `/init` AGENTS.md or an additional preparation output, and the reviewed candidate must offer delivery as an initialization PR.

In `factory-draft-verification.spec.ts`, submit a factory-definition draft for a repository without `MILO.md`; the project shows that a draft exists. Prepare a baseline whose controlled verification finds that every draft check needs a database server: the candidate's verification must list each check excluded with its reason and show 검사 없음 ("no checks").

In `project-permissions.spec.ts`, assign a viewer through the console and log in through a separate browser context. The viewer can inspect the project but cannot submit work. Revoke that membership from the administrator's context. The API must deny further project reads and the viewer's screen must clear that project's old details. Logout must end the browser session.

## Request and decision

Submit a feature request through the console. Verify the request and proposed decision appear, inspect its exact revision and verification criteria, approve it, and observe an actual persisted code-run result and linked PR. A stale revision must be rejected without losing input.

In `event-intake.spec.ts`, connect a GitHub issue tracker without any webhook field and pause the project. A webhook delivery must find no route and create no request. Five polls that each read the same issue must produce one request and one receipt, preserving the original body without starting work. Resume the project and observe one analysis and one proposed decision, with no code change before approval.

In `clarification-answer.spec.ts`, file a request whose controlled analysis asks one business question. The requester sees the question and the answer form. Another contributor's answer is refused with the typed text kept, and an administrator who neither filed nor was assigned the request is refused as well. The requester's answer becomes a new revision that is analysed again; the answered revision keeps its question, shows that a newer revision exists and offers neither an answer form nor new work. In `context-analysis.spec.ts`, every open question of an analysis and the absence of an ontology are visible.

In `round-progress.spec.ts`, approve a change whose controlled first round corrects the guide in a new workspace but fails its probe, and whose second round adds an FAQ in the reused workspace. The PR must hold both files. Open the run and both rounds with the keyboard: the first must show the base commit as its start point, only the guide as its changed file and a new workspace; the second must show the first round's accepted result as its start point, only the FAQ and a reused workspace.

In `scenario-evidence.spec.ts`, approve a change with three scenarios: one whose fixed probe fails on the base and passes on the change, one whose probe already passes on the base, and a preserved behavior whose probe passes on the base and fails on the change, so the run ends as a draft at its round limit. Open the run: each scenario must show its own evidence kind (executed, static only, failed), whether its behavior changes or is kept, and its probe's result and exit code on each side; the failing probe's output excerpt opens with the keyboard.

In `change-phases.spec.ts`, approve a change whose first plan revision's evaluation fails a scenario and asks for a re-plan, and hold that re-plan. While it is held, the run's plan area shows the current phase as planning, the revision and plan attempts so far, and the latest evaluation's choice, followed step and feedback. Once released, the second revision proves one scenario and accepts the other without execution evidence. Open both revisions with the keyboard: the second shows why it was made, after which build round, the scenario results and probe receipts of the evaluation that asked for it and its own interfaces and test methods; the first shows its own and no reason. The latest verification marks the accepted scenario as without execution evidence.

In `screen-evidence.spec.ts`, approve a change whose controlled runner captured both sides of `/` and only the base of `/orders`. The project state names the captures without their images. Open the run and its screen evidence with the keyboard: each route shows its before and after side by side, the captured images load from Milo, and the change side of `/orders` shows why it was not captured instead of an image.

For review failures, edit an ADR with the keyboard, inject one failed save, and assert the body, verification criteria, and reviewed revision remain unchanged. Apply a concurrent server revision and retry the stale save; retain the newer server version and edited form, and start no code work. Open the current revision: it cannot be rejected without an opinion. Reject it with one, keep the opinion through one failed call, and observe one redraft of the same request that waits for confirmation with that opinion, with no code work.

For bundled review, create a prerequisite and dependent requirement, link their exact revisions, inspect both complete bodies, and approve them through the keyboard. Both stored decisions must be approved; the HTTP regression separately proves rollback on stale or unauthorized bundle members.

## Policy validation

Mark one training example and independent positive/negative validation examples. Derive a policy, validate the independent cases, activate label-only mode, classify a delivered PR, and verify the automatic label appears while the provider remains unmerged.

In `policy-merge.spec.ts`, deliver a reviewed change and attempt a merge before an eligible policy exists; the PR must remain open with a blocked result. Validate separate positive and negative examples, activate merge mode, and observe a merge only with current development checks and trusted external-CI evidence. Record feedback against the resulting PR and verify that it does not change the active policy.

In `apply-capability-halt.spec.ts`, put a delivered change's project in apply mode and let the provider stop confirming the conditional merge. Checking the merge from the PR detail must show why Milo stops review requests and merges while the mode stays apply and nothing merges; once the provider confirms it again and the head is checked again, the reason must be gone.

In `review-rubric.spec.ts`, adopt a model the examples map to, mark a training example and separate low, medium and high cases, and save a rubric revision naming a core boundary and rule and an extra escalation. The activation screen must show both. Validate and activate with the keyboard: the results must be told apart by text and the over-tier count shown, and the revision must become active. Archive it with the keyboard; it must no longer be offered for activation.

In `review-tier.spec.ts`, deliver a change whose controlled review suspects a defect and check its review tier from the PR detail. The PR must stay above low, and the detail must show the defect's summary and path next to the per-perspective judgment. Deliver a change whose controlled review finds a weakened test: the detail must show high with two required approvals and that Milo does not merge it and a person merges it. Deliver another change, check its tier, then let a person commit after the request used its whole allowance and check again: the detail must show high with two required approvals, the used allowance and that a person handles it.

## Keyboard, isolation, and status

Complete login and primary actions with keyboard-accessible controls. Run five separate contexts against two active jobs and measure durable state-to-visible-state latency; p95 must remain below five seconds. Verify responsive pages, visible status text, preserved error input, and project changes clearing previous selections.

In `cancellation-resume.spec.ts`, hold one task-owned run at the execution boundary, cancel it through the console, and observe cancellation within 30 seconds. Release the fixture and resume with the remaining budget. The run must retain its identity, budget, profile and accumulated usage, record the resuming actor, preserve its cancelled revision in history, and create no empty PR.

In `console-language.spec.ts`, open the console in a browser that prefers English, sign in with a wrong token first, and submit a request written in Korean that ends in a PR. Every area, the run and PR details with all their parts open, and the server's refusal must show no Korean except that request's title and body and the name of the Korean language choice. In a second scenario, type a request title in the Korean console and switch to English: the texts change at once, the typed title and the selected project stay, and the project's stored state is the same. After a reload the console is still English, and it can be switched back with the keyboard.
