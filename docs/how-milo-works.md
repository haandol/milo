# How Milo works: bringing a software factory to your repository

This document is the overall picture a developer new to Milo needs in order to bring a factory to their own repository. The first part explains what happens where as one ticket becomes a PR, and [Adopting Milo](#adopting-milo) gives the steps from the beginning to the first merge. The canonical rules are in the ADRs and detailed documents that each section points to; this document is the guide that connects them.

## Milo at a glance

Milo is a software factory harness that you install in an AWS account. It implements the model of [OpenAI Symphony](https://github.com/openai/symphony) (an orchestration loop that picks tickets from a tracker, runs a coding agent in an isolated workspace and hands the result to a person) on AWS managed services.

- An operator installs Milo in the account with a single `bun run cloud:deploy`.
- An administrator connects a repository (AWS CodeCommit or GitHub) and a tracker (Linear, Jira Cloud, GitHub Issues, CloudWatch Alarm) on your management screen.
- A ticket with the required label becomes a request, and the request becomes a PR through isolated runs.
- People connect, decide and configure through a management screen they had built from [SPEC.md](../SPEC.md) and the [OpenAPI document](../contracts/http/openapi.yaml). Milo ships the API and no screen; until you have one, whatever needs a person's judgment waits.
- People review and merge the PR. Milo merges in their place only when an administrator has configured it so and both the human approvals for the review tier and the required CI are in place.

Milo is not tied to a particular account, Region or repository. Installation-specific values come only from deployment options and connections. A shared resource that exists once per account or Region is created only when it is missing, and used without changes when it exists ([platform/runtime ADR](adr/platform/runtime/0001-managed-platform.md)).

```mermaid
flowchart TD
  Ticket["Tracker ticket<br/>required label + active state"] -->|"polling"| Intake["Intake: create a request"]
  Intake --> Review["Ticket review<br/>analysis · scenarios · check methods"]
  Review -->|"needs more information"| Ticket
  Review -->|"bug fix"| Plan["Plan"]
  Review -->|"new feature · contract change"| Decision{"Decision confirmation<br/>person"}
  Decision -->|"approved"| Plan
  Plan --> Build["Build<br/>Codex + registered checks"]
  Build -->|"passed"| Eval["Evaluation<br/>an evaluator that has not seen the code"]
  Eval -->|"re-build"| Build
  Eval -->|"re-plan, at most 3"| Plan
  Eval -->|"passed"| PR["Regular PR"]
  Build -->|"limit exhausted · same failure 3 times"| Draft["Draft PR or failure evidence"]
  Eval -->|"limit exhausted · same failure 3 times"| Draft
  PR --> Tier["Four-perspective review → tier<br/>low · medium · high"]
  Tier --> Land["Required CI · integration · CI fixes"]
  Land --> Merge["0 · 1 · 2 approvals by tier → merge"]
  Merge --> Done["Ticket moved to its done state"]
  Done -.->|"periodic pattern review"| Loop["Factory loop<br/>improvement PR → administrator merge · activation"]
```

Each box in the diagram is a section of [The overall flow](#the-overall-flow) below. A request that the analysis judges to need no change ends without a PR.

## People and roles

| Role                                        | What they do                                                                                                                                                                      |
| ------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Installation operator                       | Installs, updates and removes Milo, creates users, creates projects, suspends and allows the installation agent                                                                   |
| Project administrator (`admin`)             | Manages connections, members and reviewers, adopts baselines, activates profile candidates, sets tier criteria and the processing mode, merges and activates factory improvements |
| Contributor (`contributor`)                 | Submits requests and confirms the decisions of requests they started or were assigned. Adopts the business model when designated as a domain expert                               |
| Viewer (`viewer`)                           | Reads only                                                                                                                                                                        |
| Reviewer                                    | Approves PRs in the provider. An administrator links a provider account (a GitHub login, or for CodeCommit an IAM ARN of the same account) to each member                         |
| Installation agent (optional, not a person) | A Cognito user that the installation plugin uses. It performs only the installation actions on its allowlist                                                                      |

Login uses Cognito in production and the token in `.milo/admin-token` locally. Cognito groups are not a basis for permissions; project permissions are determined only by Milo's member roles ([operations.md](operations.md)).

## Terminology

| Term                      | Meaning                                                                                                                                                                 |
| ------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Installation              | One Milo deployed in one account and Region. `--namespace` (default `milo`) tells installations apart                                                                   |
| Project                   | One connected repository and its base branch                                                                                                                            |
| Baseline                  | The repository version and the decision and harness candidates that an administrator adopted. The starting point of analysis                                            |
| Business model (ontology) | Business boundaries, rules and processes. The ontology is on by default, and while it is on, a ticket review waits for an adopted model                                 |
| Factory definition        | The repository's `MILO.md` (product loop) and `.milo/factory/MILO.md` (factory loop)                                                                                    |
| Profile                   | The execution conditions an administrator activated (checks, limits, hooks, guidance). Keys of the definition that need adoption apply only through a profile candidate |
| Request                   | One piece of work created from a ticket or entered directly                                                                                                             |
| Run and round             | The unit of work that processes a request, and one fix attempt within it. By default 20 rounds and 240 minutes of cumulative active time per request                    |
| Turn                      | One turn of the Codex conversation within a round. By default 20 turns per round                                                                                        |
| tick                      | One orchestration cycle of a project at its polling interval (default 60 seconds)                                                                                       |
| Conductor                 | The Step Functions execution that follows one assigned run                                                                                                              |
| Registered check          | A `checks` entry of the profile. It runs without secrets on a network that has only its own loopback, and all of them must pass for a regular PR                        |
| Tier                      | The number of human reviews a PR needs: low 0, medium 1, high 2                                                                                                         |
| Processing mode           | How a project handles its PRs: manual review (default), display only, apply                                                                                             |

## The overall flow

### 1. Installation: three stacks

`bun run cloud:deploy` builds an installation from one clean commit, and the same command updates it. There is no resident process; all orchestration runs on events, schedules and a state machine per run.

| Stack (default namespace) | Region           | Contents                                                                                                                                                                                   |
| ------------------------- | ---------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `MiloFoundation`          | Operating Region | Retained resources: the DynamoDB canonical table, artifact S3, secrets (data encryption key), ECR repositories, roles, the shared observability step (Transaction Search, Omni)            |
| `MiloEdge`                | `us-east-1`      | The web application firewall attached to CloudFront (WAF web ACL)                                                                                                                          |
| `MiloPlatform`            | Operating Region | Web S3 and CloudFront, Cognito, the API Lambda and its Function URL, the dispatcher and conductor step Lambdas, the conductor state machine, the one-minute schedule, Code Runtime, alarms |

The command does the following in order ([installation.md](installation.md), [infrastructure guide](../packages/infra/README.md)).

1. Checks that the working tree has no uncommitted changes.
2. Checks with read calls that DynamoDB, AgentCore Runtime and the working model (`MILO_MODEL`, default Bedrock `global.openai.gpt-6.1-sol`) are available in the operating Region. If any one is not, it stops without creating anything.
3. Prepares the CDK environments of the two Regions and deploys Foundation and Edge.
4. An ARM64 CodeBuild builder in the installation account builds only the changed images and Lambda zips. The operator's machine needs neither Docker nor Rust.
5. Deploys Platform, with an empty place for your management screen. From the second deployment on, four core alarms are attached as rollback triggers.
6. Checks that Code Runtime is ready.

If a change set would replace or delete a retained data resource, the command stops without executing it. To have a coding agent (Claude Code, Codex) in the target repository handle everything from installation to connection, use the [installation plugin](../plugins/milo/skills/setup/SKILL.md) ([projects/onboarding ADR](adr/projects/onboarding/0001-onboarding.md)).

### 2. Project connection and baseline

The installation operator connects a repository in the **Projects and baselines** area of your management screen to create a project. For each connection, Milo confirms five capabilities separately (reading, publishing, CI queries, requesting reviewers and checking approvals, conditional merge). A capability it could not confirm stays unconfirmed, and that action is left to people ([projects/connection ADR](adr/projects/connection/0001-connection.md)).

- CodeCommit: instead of a long-lived key, Milo assumes a delegated role in the repository's account with an external ID. Required CI is the result of a registered CodeBuild project building the PR head commit.
- GitHub: enter a token that has only the permissions the repository needs, and register the names of the required checks that actually run on PRs.
- New GitLab connections are not accepted.

After the connection, Milo creates a baseline candidate (the repository's decision and harness candidates), and an administrator reviews and adopts it ([projects/baseline ADR](adr/projects/baseline/0001-baseline.md)).

Analysis, ADR decision confirmation, review tier judgment and merging proceed only while the adopted baseline is the current version of the base branch. When the base branch changes (by merging a Milo PR or by a person's commit) and a request is waiting for analysis, Milo creates a baseline candidate for the new version. It carries the previous adoption over and renews automatically, without an administrator, when:

- the candidate has no harness change proposal, conflict or unconfirmed file, and
- since the previously adopted version, the harness and decision documents (`AGENTS.md` and `AGENTS.override.md` in any directory, `DESIGN.md`, `docs/development.md`, everything under `.codex/` and `.agents/` including the adr-writer settings, everything under `docs/adr/`) and the factory definitions (`MILO.md`, everything under `.milo/`) have not changed, or have changed only through Milo PRs whose merge is confirmed.

An automatic renewal that includes people's commits is recorded, with the changed file paths, as a separate activity "Renewed the baseline, including other commits on the branch". When a person changed these documents or definitions directly, or the candidate is not complete, an administrator must review and adopt the new candidate in **Projects and baselines**. Until then, the ticket comments of unfinished requests show the waiting reason: they are waiting for the baseline to be adopted.

An administrator or a designated domain expert adopts the business model ([projects/ontology ADR](adr/projects/ontology/0001-ontology.md)). The ontology is on by default when a project is created, and the first model is never adopted automatically. While it is on and the current baseline has no adopted model, the review of a ticket request does not start but waits, and the ticket comment shows that waiting reason. When the model is adopted or an administrator turns the ontology off, the review starts without any edit to the ticket. To work without a business model, turn the ontology off when you create the project.

### 3. The factory definition: `MILO.md` and `.milo/factory/MILO.md`

`MILO.md` at the root of the base branch is the project's factory definition. The YAML front matter holds the settings, and the Markdown body is the work prompt template. Most keys of Symphony's `WORKFLOW.md` are accepted as they are. When the base branch moves, Milo reads and validates the file within a minute ([projects/profile ADR](adr/projects/profile/0001-profile.md), [configuration.md](configuration.md)).

Keys fall into three groups by how they take effect.

| Group              | Keys                                                                                                                                                         | Effect                                                                                                             |
| ------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------ | ------------------------------------------------------------------------------------------------------------------ |
| Operating settings | `polling.interval_ms`, `agent.max_concurrent_agents`, `agent.max_concurrent_agents_by_state`, `codex.*_timeout_ms`                                           | From the next poll, assignment or run, without administrator adoption                                              |
| Need adoption      | The other keys (`checks`, `limits`, `tracker`, `hooks`, `tools`, `landing`, `preview`, `uiTest`, `metrics` …) and the body                                   | Become a profile candidate and apply to new work after an administrator activates it in **Projects and baselines** |
| Not accepted       | `tracker.kind`, `provider`, `endpoint`, `api_key` and `project_slug`, `workspace`, `codex.command` and the approval and sandbox policies, `server`, `worker` | Ignored without effect; your management screen shows the list of ignored keys                                      |

These are the commonly used keys and their defaults. The full table is in [configuration.md](configuration.md).

| Key                                        | Default                                       | Meaning                                                                                                                                                                    |
| ------------------------------------------ | --------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `checks[]`                                 | None                                          | Registered checks (`name`, `command[]`, `kind`, `timeoutMs`). They run without secrets on a network that has only its own loopback, within 15 minutes per check by default |
| `requiredCi[]`                             | None                                          | Names of the external CI that must pass before a merge                                                                                                                     |
| `limits.rounds`, `limits.activeMinutes`    | 20, 240                                       | Limits on the rounds and cumulative active time of one request                                                                                                             |
| `limits.tokens`                            | 40,000,000                                    | Limit on the cumulative total tokens used by all model work of one request                                                                                                 |
| `tracker.active_states`, `terminal_states` | None                                          | States to work on and states that are finished                                                                                                                             |
| `tracker.required_labels`                  | None                                          | Labels a ticket must all have before work starts                                                                                                                           |
| `tracker.states.started`, `review`, `done` | Chosen by the provider's state category       | Names of the states Milo moves the ticket to                                                                                                                               |
| `polling.interval_ms`                      | 60000                                         | The project's tick interval                                                                                                                                                |
| `agent.max_concurrent_agents`              | The installation's `Concurrency` (default 10) | Number of concurrent runs in the project                                                                                                                                   |
| `agent.max_turns`                          | 20                                            | Codex turns per round                                                                                                                                                      |
| `codex.stall_timeout_ms`                   | 300000                                        | Time without output that counts as a stall. 0 or less turns stall judgment off                                                                                             |
| `hooks.after_create` and others            | None                                          | Workspace hooks (installing dependencies and so on)                                                                                                                        |
| `tools`                                    | None                                          | Language tools the runtime image lacks (mise name and version)                                                                                                             |
| `landing.enabled`, `landing.ciRetries`     | `true`, 1                                     | Integrating PRs that have fallen behind, and rerunning failed CI                                                                                                           |

Remember these rules.

- The definition cannot change permissions, approvals, review tiers or the merge policy. A definition that contains a token is rejected.
- An omitted key that needs adoption keeps the value of the active profile, and an empty value (`~`, `[]`, `{}`) clears that setting.
- When the definition has an error, Milo keeps working with the last valid settings and shows the reason on your management screen.
- The body is a strict template. The only variables are `issue` and `attempt`, and an unknown variable or filter is a definition error.
- Before pushing, run `bun --no-env-file --config=/dev/null <plugin>/scripts/definitions/check.mjs check` in the target repository to check both files without credentials. The plugin is `plugins/milo` in the Milo repository.

`.milo/factory/MILO.md` uses the same format to define the [factory loop](#11-the-factory-loop-milo-improves-how-it-works). It mainly uses `schedule` (the pattern review interval; off when absent), limits, additional `checks` and `metrics`. Keys for ticket selection, polling and concurrency are ignored in this file.

### 4. How tickets come in

Create a tracker connection under "Ticket and notification connections" in the **Projects and baselines** area of your management screen. The orchestration loop reads each connection with an authenticated query at the project's polling interval. Milo accepts no provider webhooks ([requests/intake ADR](adr/requests/intake/0001-intake.md)).

- Only a ticket that is in an active state, is not in a terminal state and has every required label starts work. Receiving the same ticket several times still maps to one logical task and one active PR.
- A ticket being worked on is read again on every tick. In a terminal state, the work stops. When the ticket is moved out of the active states, a required label is removed or the ticket disappears, Milo holds the work with its work branch, PR and usage preserved, publishes nothing for it, and continues when the ticket comes back.
- Moving between active states, such as Todo and In Progress, does not stop the work. To pause, move the ticket to an inactive state such as Backlog; to give it up, move it to a terminal state.
- You can also enter a request directly on your management screen.

### 5. Ticket review, analysis, decision confirmation

The analysis of a request that came from a ticket is the review of that ticket. The working model reads the repository in Code Runtime, classifies the request, and decides the required scenarios and how each is checked before the merge. The API and the control steps do not call the model ([requests/ticket-review ADR](adr/requests/ticket-review/0001-ticket-review.md), [requests/analysis ADR](adr/requests/analysis/0001-analysis.md)).

- The ticket must state a business intent and a goal. The review does not invent either, so when one is missing it leaves the ticket as needing more information and posts its questions as a comment. Answer by editing the ticket body.
- The questions of a ticket that needs more information contain only what the requester can answer by editing the ticket. When only causes on Milo's side remain, such as no adopted business model or Milo failing to confirm the classification evidence, the affected targets or the importance evidence in the pinned source, Milo records no judgment and reviews again within the remaining limits. When the limits are exceeded, it ends as a review failure, and the reason stays on your management screen's run record. A ticket that earlier became one needing more information for such causes alone is reviewed again without edits once the preconditions are met.
- After passing, the request proceeds by its classification: a bug fix goes straight to the plan, a new feature or a contract change to decision confirmation, and no change needed to the end.
- A ticket that passed gets the `milo-ticket-reviewed` label and a review section, and the same content is not reviewed again. Removing the label makes Milo review the current content again.
- In decision confirmation, an administrator, or the person who started or was assigned the requirement, approves the exact decision revision in **Requests and ADR decisions**. Code work does not start before the approval ([requests/decision ADR](adr/requests/decision/0001-decision.md)).
- Whoever requests changes to a decision or rejects it states an opinion. Milo then redrafts that decision once for the same request, without analyzing the request again, and shows the new revision with the opinion for confirmation. The opinion approves nothing and does not change the required scenarios or completion criteria; for that, edit the ticket. The redraft uses the request's cumulative limit. When it fails or the limit does not allow it, the returned decision and the opinion stay, the request shows why, and `ADR 후보 만들기` in **Requests and ADR decisions** starts another attempt within the limit.
- A large request is split into at most 8 subrequests, and work found outside the scope becomes at most 3 discovery requests.

### 6. Orchestration: dispatcher passes and conductor steps

Two Lambdas share the orchestration. Both run the same code (`server/crates/control`, `server/crates/control-loop`), and only the API and these control steps change the canonical state (DynamoDB) ([execution/operations ADR](adr/execution/operations/0001-operations.md), [architecture.md](architecture.md)).

```mermaid
sequenceDiagram
  participant S as EventBridge Scheduler
  participant D as Dispatcher Lambda
  participant DB as DynamoDB
  participant SF as Step Functions conductor
  participant C as Conductor step Lambda
  participant R as AgentCore Code Runtime
  S->>D: One pass every minute
  D->>DB: tick: judge running work, assign waiting work
  D->>SF: Record the conductor per run, then start it
  loop Until the run ends
    SF->>C: One step
    C->>R: Start · one status query (every 0.5 seconds on end, stop, stall or no answer) · cancel
    C->>DB: Check that it is the current conductor and record the result
    C-->>SF: Ends immediately if the task is running, otherwise within 30 seconds, leaving the task in place
    SF->>SF: Wait 10 seconds
  end
```

- The dispatcher pass (`server/crates/dispatcher`) runs every minute and runs one tick of each project whose polling interval comes due before the next pass. It then waits only for the reads that tick started and the stop deadlines it knows of, and ends. It does not stay awake waiting for the next tick. On a change notification from the API or the end of a conductor, the conductor step Lambda (`server/crates/conductor-step`) immediately runs one tick. A tick holds an installation-wide lease while it runs, so ticks never overlap.
- A tick first reconciles the work that is running (cancellation, ticket status changes, exhausted limits, lost conductors). It then assigns waiting work in ticket priority order, within the installation's concurrency (default 10) and the project and per-state ceilings, and keeps only one writer for the same logical change. Last, it handles CI, integration and merging of PRs.
- A conductor step reads the task status once and, if the task is still running, ends immediately without stopping it; the state machine waits 10 seconds without compute and then calls the next step. Only when the task has finished and its result is being collected, or it is being stopped, has stalled or does not answer the status query, does the step follow it, for up to 30 seconds. A late step of a replaced conductor is rejected in the canonical transaction, so a round is never started twice or accepted twice.
- A stall is judged outside the loop. The Runtime only reports how long the model process has gone without output, and when that time reaches the stall timeout (default 5 minutes) the conductor step instructs it to stop. The round is built again with the stall evidence.
- The dispatcher replaces a conductor that has ended, or that has not been running for more than 2 minutes, with a new one, and cleans up a Runtime execution that no step has followed for 5 minutes.
- Infrastructure failures are retried at intervals of 10 seconds × 2^(n−1), up to 5 minutes, and do not use up a round. When the end of the task cannot be confirmed within 30 seconds of a stop, the result is left as outcome needs confirmation and later external writes for that logical change are blocked.

In local development, the local Worker (`server/crates/worker`) takes this role in one process.

### 7. Code Runtime: isolated work sessions

All work that calls a model (analysis, planning, building, evaluation, review, CI fixes) runs in sessions of AgentCore Code Runtime (`server/crates/rt-app` and the other `server/crates/rt-*`) ([platform/runtime ADR](adr/platform/runtime/0001-managed-platform.md)).

- One task uses one isolated microVM session. Inside the session, Codex starts in app-server mode and continues turns in one conversation.
- Generated code runs inside bubblewrap without network or credentials, and each registered check runs without credentials on a network that has only its own loopback. There is no Docker socket and no path around the isolation.
- A trusted gateway calls the model on Bedrock with the Runtime role. Generated code never reaches AWS credentials.
- Only workspace hooks and the installation of `tools` language tools reach public internet addresses, through a filtering proxy. Loopback, link-local and private addresses are blocked. Checks use the files that hooks install, but those files do not go into the PR.
- Inputs and results are exchanged with S3 permissions signed per task, and the next round continues from the checkpoint the control service accepted. The Runtime has no permission for the canonical table, general S3 or source writes.

The runtime image has Node.js, pnpm, Bun, Git, Chromium, Codex CLI and mise. Milo's own part of it is Rust executables and scripts on Bun; Node.js is there for your repository's commands. Declare other languages with `tools` in `MILO.md`.

### 8. Rounds: plan → build → evaluation

Code work repeats rounds ([execution/change ADR](adr/execution/change/0001-change.md)).

1. **Plan**: decides, for each required scenario, the interface the build must provide and a test method that runs without a network.
2. **Build**: Codex edits the code. The registered checks run after every turn, and when they fail only the failure evidence is sent to the same conversation. A build that changes code must leave a test file that was not in the base commit before it goes to evaluation.
3. **Evaluation**: an evaluator that has not seen the code writes probes from the plan alone. The runner executes the probes on both the base commit and the candidate, and accepts them as execution evidence for a changed behavior only when they fail on the base and pass on the candidate. The evaluator chooses re-build or re-plan (at most 3 per request).

In a project that declares `preview`, the evaluation step starts the app of the base commit and of the candidate change and captures the declared paths. If the project also declares `uiTest`, the evaluator writes declarative UI steps for each scenario in the same call in which it writes the probes. After the judgment is finished, the runner prepares a new workspace for each side with `after_create` and executes those steps in an app where the seed command has created the test accounts. A test that names an account first performs the login that the administrator declared. Both results are kept only in Milo and shown in the **Runs and PRs** area of your management screen as before and after the change; the PR body gives only their count and location. Both are for reporting only, so they do not change scenario judgments, the next step after evaluation, eligibility for a regular PR or the review tier ([configuration.md](configuration.md#ui-tests-uitest)).

A change that satisfies every registered check and scenario becomes a regular PR. When the same failure evidence continues for 3 rounds or a limit is exhausted, the result is a Draft PR or failure evidence. A change in a project without any registered check is a bootstrap change: it is published only as a Draft PR titled `[부트스트랩]` ("bootstrap"), and Milo does not merge it.

### 9. PRs, review tiers, processing modes

The control service publishes the work branch and the PR after checking current permissions and the remote state. A publish whose response is uncertain is never sent again; it is settled only by querying ([execution/delivery ADR](adr/execution/delivery/0001-delivery.md)).

A PR is reviewed from four perspectives: business importance, complexity, difference from the existing code, and verification evidence. The highest of the per-perspective judgments is the tier ([automation/classification ADR](adr/automation/classification/0001-classification.md)).

- The tier is high when a perspective is unconfirmed or there are no active tier criteria. A PR that changes a fixed escalation category, such as a new external dependency, a new package path, or permissions, CI, the harness or infrastructure, is also high.
- A change that weakens permissions, CI, execution guidance or the automation policy is high, and Milo does not merge it.
- A PR with a remaining suspected defect from the review is not low. A defect counts as pre-existing only when the review marks it as "present before this change" and the control service confirms that all of its cited evidence appears verbatim both in that file on the head and in the file at the same path in the base commit. A pre-existing defect does not change the tier, is shown separately from suspected defects, and becomes a discovery request left by that PR's request (at most 3 across all PR reviews of one request; PRs of subrequests, discovery requests and canary requests create none). A pre-existing mark that could not be confirmed stays a suspected defect of this change, and your management screen and the PR comment say that it was not confirmed.
- When a person adds a commit, the PR is reviewed again.

In the **Automation policies** area, tier criteria are drafted from real PRs whose tier a person has set, and an administrator can activate only a revision with 0 under-tiered verification cases. There are three processing modes ([automation/policy ADR](adr/automation/policy/0001-policy.md)).

| Processing mode         | What Milo does                                                                                |
| ----------------------- | --------------------------------------------------------------------------------------------- |
| Manual review (default) | Creates the PR and shows the tier and its evidence only in Milo. Does not merge               |
| Display only            | Publishes the tier and its evidence on the PR. No reviewer requests, approval rules or merges |
| Apply                   | Requests reviewers and sets approval rules by tier, and merges when the conditions are met    |

### 10. PR landing and merging

In apply mode, Milo brings the PR to a mergeable state ([automation/merge ADR](adr/automation/merge/0001-merge.md), [operations.md](operations.md)).

- **Integration**: a PR that is behind the target branch is updated with an integration commit that preserves history. A conflict in the same file is resolved with one isolated fix round. Milo never force-pushes, and when a person's commit follows the head Milo published, it leaves the PR to people.
- **CI reruns and fixes**: when required CI fails on the current head, it is rerun once per head. If it still fails, one CI fix round opens on the same PR with the failure text, with secrets removed. A fix that changed the CI definition or a test file is treated as a weakening change and is not merged.
- **Merge**: Milo counts the approvals for the tier on the current head (low 0, medium 1, high 2, or the protection rule's number when it is larger) per member, and merges when the required CI passes. On GitHub, Milo does not merge when the protection rule's required approvals are fewer than the tier's required approvals. A new head goes through checks, tier and approvals again.
- **Settling outcomes**: a merge or publish with an uncertain outcome is settled by a remote query, and if that does not decide it, an administrator settles it on your management screen, as not applied only 16 minutes after its last record. While the same head has a merge receipt with an uncertain outcome, no new merge is sent.

When the PR is merged, the request ends, the ticket moves to its done state, and the cached workspace is deleted after the `before_remove` hook. The execution evidence scenarios of a merged request are kept as evaluation cases of the factory loop.

### 11. The factory loop: Milo improves how it works

While the product loop fixes product code, the factory loop fixes the factory (`MILO.md`, harness guidance, mechanical checks). Both loops use the same execution kernel ([projects/evolution ADR](adr/projects/evolution/0001-evolution.md)).

1. Reviews attach a failure cause type to every finding. Each owner adopts change candidates of the business model and ADRs per request.
2. A pattern review runs on the `schedule` of `.milo/factory/MILO.md` (or immediately, at an administrator's request). It groups causes that recurred in 2 or more different requests into one improvement request.
3. An improvement request goes through plan → build → evaluation. The evaluation is a benchmark that reruns the same pinned cases with the current definition and with the changed definition; 0 regressions and no weakening are required.
4. The result is one PR. Milo does not merge this PR, whatever its tier. An administrator merges it, and activates it when it equals the definition that was compared.
5. If the same cause appears again in 2 or more different requests after the activation, Milo proposes returning to the previous profile.

The API calls this bundle of changes `evolutions`. It is the unit that its owners confirm and activate together.

### 12. Reflecting progress in tickets

By default, Jira, Linear and GitHub Issues connections write progress to the original ticket ([requests/intake ADR](adr/requests/intake/0001-intake.md)).

- Each ticket has one Milo status comment, which is updated in place. The comment never contains the request body, secrets or model output.
- The status moves forward only, when work starts, the PR is in review and the PR is merged. The names follow `tracker.states`; without it, Milo chooses them by the provider's state category. On GitHub Issues, progress is reflected with the `milo: in progress` and `milo: in review` labels and by closing the issue.
- Transitions, comments and labels that Milo wrote are not treated as a new request revision or a person's change.
- Milo writes only to connections whose permission it confirmed by a query. Turn writing off per connection on your management screen, or for the whole project with `tracker.writeBack: false`.

### 13. Management screen, dashboard, telemetry, alarms

Milo offers the management API and no screen ([platform/management-api ADR](adr/platform/management-api/0001-management-api.md)). [SPEC.md](../SPEC.md) describes one complete screen with the areas below; a screen you build can have all of them, some of them, or another form. This document names the areas in bold.

| Area                           | What it shows                                                                                                                                                                                           |
| ------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Projects and baselines**     | Repository connections and capabilities, ticket and notification connections, members and reviewers, baselines, the ontology, the profile and what Milo observed in the repository's factory definition |
| **Requests and ADR decisions** | New requests, analysis and decision confirmation                                                                                                                                                        |
| **Runs and PRs**               | Run steps, checks, limits and screen evidence, PRs and remote results, pattern reviews and improvement requests                                                                                         |
| **Automation policies**        | Tier examples and tier criteria, the processing mode                                                                                                                                                    |
| **Factory dashboard**          | The workflow canvas, the run list, the activity log, five headline metrics, the tension metrics of the two loops                                                                                        |

- The text Milo itself writes, such as API messages, reasons, PR bodies and ticket comments, is in Korean. A screen in another language translates what it shows; what people and agents wrote stays as written.
- The canvas, run list and activity are read from Milo's canonical state and refresh every 2 seconds.
- `GET /api/projects/:id/dashboard/state` answers running, retry-waiting and held work, cumulative tokens and run time, and the latest rate limits (members only).
- The headline metrics (in progress, waiting for a person, merged in the last 24 hours, CI first-pass rate over the last 7 days, spans in the last 24 hours) are computed only with CloudWatch PromQL, and when they cannot be queried they show as unconfirmed, not as 0.
- The API, the dispatcher and the conductor step send metrics and spans to CloudWatch over OTLP, and the conductor step sends an agent trace, with secrets removed, for every round. View the traces in a CloudWatch Omni space.
- Alarms go to the SNS topic `<namespace>-alarms`. They cover conductor, dispatcher, scheduler and API errors, 3 hours without progress, 15 minutes of waiting for result confirmation, 6 repeated infrastructure failures, dispatcher silence and more. Alarms do not block or change work.

The factory canary is an installation option. When you name a project with `--canary-project <project ID>` at installation (off by default), a scheduled dispatcher pass creates one fixed direct request, titled `팩토리 카나리 · <date>` ("factory canary · date"), in that project for each UTC date. The request goes through the same analysis, plan, build, evaluation and publishing path as a person's request, under that project's limits and approval rules. It passes when it becomes a regular PR that passed its registered checks (including required external CI) within 6 hours. After the judgment, Milo closes that PR without merging it and deletes the work branch. When it fails or cannot start, the `canary-failing` alarm goes off. The canary does not write to the tracker, and your management screen's request list marks it as a canary. Canary work also counts in that project's metrics, so use a project dedicated to the canary ([operations.md](operations.md#factory-canary)).

The detailed metric and alarm tables are in [operations.md](operations.md) and the [platform/observability ADR](adr/platform/observability/0001-observability.md).

## Trust boundaries

Milo's rules come down to one sentence. **Repository files, tickets, generated code and model output are only evidence; none of them can approve anything.**

| What                                                              | Who decides                                                                                             |
| ----------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------- |
| The decision that starts code work                                | An administrator, or the person who started or was assigned the requirement                             |
| The business model (ontology)                                     | An administrator or a designated domain expert                                                          |
| Baselines, profile candidates, tier criteria, the processing mode | A project administrator                                                                                 |
| Merging a PR                                                      | Reviewer approvals for the tier + required CI. In manual review and display only modes, a person merges |
| Merging and activating a factory improvement PR                   | A project administrator                                                                                 |
| The installation, users, the installation agent                   | The installation operator                                                                               |

What model output can never do:

- Approve its own ADR, policy or PR. This also holds for a completed candidate.
- Change permissions, approvals, review tiers or the merge policy through `MILO.md`. Keys that need adoption also apply only after an administrator activates the exact candidate.
- Reach credentials. Generated commands receive neither AWS credentials nor the model key.
- Hold up a round waiting for a person's input or approval. When Codex makes such a request, that turn ends as a failure.

Secrets are handled as follows.

- Provider tokens are kept only in the project's connections and encrypted with the installation's data key (Secrets Manager). CodeCommit uses a delegated role and an external ID instead of a long-lived key.
- Hooks and checks run without secrets, and CI failure text and trace messages are used only after the project's secrets are removed.
- Logs and external errors are recorded only as fixed categories; the provider's original text is not copied.
- Task output objects hold model call records from before secrets are removed, so an S3 lifecycle rule deletes every version within 7 days of creation.
- The installation agent's password is only in its dedicated secret, and Milo's execution roles cannot read it.

## Adopting Milo

### 0. Check that your repository is ready

- It needs harness guidance such as `AGENTS.md`. The repository must say what agents have to follow.
- It needs development checks that pass without a network or Docker (for example `pnpm test`). Without checks, the first change comes out only as a bootstrap Draft PR.
- The check commands must be written in `AGENTS.md` or `docs/development.md` for the baseline candidate to complete.
- An empty repository works too. The installation plugin asks for confirmation and creates a first commit that holds only `README.md`.

### 1. What you need

| Item                 | What is needed                                                                                                                                                              |
| -------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| AWS account          | Credentials that can run CDK bootstrap, deploy CloudFormation and create IAM roles                                                                                          |
| Operating Region     | A Region where AgentCore Runtime V2 and the working model are available (`MILO_REGION`, default `ap-northeast-1`). With CodeCommit, the repository's own Region is simplest |
| Installation machine | Bun 1.4.2 or later in version 1, Git, AWS CLI v2. Node.js, Docker and Rust are not needed                                                                                   |
| Local development    | In addition, the Rust release of `server/rust-toolchain.toml`, a C compiler and Docker Compose able to run ARM64 Linux images                                               |
| Providers            | A GitHub token or a CodeCommit delegated role, and a tracker token                                                                                                          |

### 2. Install

```sh
git clone https://github.com/haandol/milo.git && cd milo
bun install --frozen-lockfile
export MILO_REGION=ap-northeast-1
bun run cloud:deploy --operator you@example.com --alarm-email you@example.com
```

- If you will use CodeCommit, also pass `--source-roles arn:aws:iam::<account>:role/<role>`. The role does not have to exist yet; you create it in the next step.
- If you use Jira, pass the site address together with the existing addresses (`https://api.github.com,https://api.linear.app`) in `--provider-origins`. A list option replaces the deployed list as a whole.
- At the end, the command prints the installation address, the place of your management screen and the two roles the delegated role must trust (`ApiRoleArn`, `WorkerRoleArn`).
- The first operator's temporary password is in Parameter Store.

```sh
aws ssm get-parameter --region "$MILO_REGION" --name /milo/operator/initial-password \
  --with-decryption --query Parameter.Value --output text
```

To hand this to a coding agent, install the plugin in the target repository and run the installation skill. The skill first shows the list of external changes and makes only the ones you confirm, and it asks only for the names of the environment variables that hold tokens, not for token values ([installation.md](installation.md)).

```text
# Claude Code
/plugin marketplace add haandol/milo
/plugin install milo@milo
/milo:setup

# Codex
codex plugin marketplace add haandol/milo
codex plugin add milo@milo
```

### 3. Repository access and PR CI

- **GitHub**: enter a token in the connection. Register the names of the required checks that run on PRs as required external CI. Rerunning CI needs the Actions write permission.
- **CodeCommit**: create a delegated role in the repository's account, and put the two roles and the external ID in its trust policy. Copy the permission list from [step 4 of installation.md](installation.md#4-codecommit-delegated-role) as it is.
- **CodeCommit PR CI**: the registered CodeBuild project must build the PR head commit. Add an EventBridge rule that starts CodeBuild on the `pullRequestCreated` and `pullRequestSourceBranchUpdated` events ([step 5 of installation.md](installation.md#5-ci-that-builds-the-repositorys-prs)). If you register a CI that builds only `main`, PRs wait for CI forever.

### 4. Build your management screen and connect

Have your coding agent build a screen from [SPEC.md](../SPEC.md) and the [OpenAPI document](../contracts/http/openapi.yaml), and put it at the installation address ([SPEC.md section 6](../SPEC.md#6-where-the-screen-goes)). The steps below are done on it.

1. Log in with the operator email and the temporary password, set a new password and register an authenticator app (TOTP). After that, enter the authenticator app's code at every login.
2. Connect the repository in **Projects and baselines**. In the connection entry, check that the reading, publishing, CI, reviewer and merge capabilities are confirmed.
3. Add members and give them roles. In production, create the user in Cognito (self sign-up is off) and give the role after that person has logged in once. Register reviewers.
4. Review and adopt the baseline candidate that Milo created. If you leave the ontology on (the default), you must also adopt the business model before ticket reviews start.
5. Create a tracker connection under "Ticket and notification connections" in **Projects and baselines**. Linear needs a team key and an API key; Jira a project key, an account email and an API token; GitHub Issues a repository and a token. You do not need to register a webhook on the tracker side.

### 5. The first `MILO.md`

Commit it to the root of the repository's base branch. Below is a minimal example; a longer example with comments is in [examples/MILO.md](examples/MILO.md).

```md
---
checks:
  - name: unit
    command: [pnpm, test]
    kind: test
  - name: types
    command: [pnpm, typecheck]
    kind: type
tracker:
  active_states: [Todo, In Progress]
  terminal_states: [Done, Cancelled]
  required_labels: [milo]
polling:
  interval_ms: 60000
agent:
  max_concurrent_agents: 4
  max_turns: 20
hooks:
  after_create: pnpm install --frozen-lockfile
---

{{ issue.identifier }}: {{ issue.title }}

{{ issue.description }}
```

- The `checks` commands must pass without an external network (a loopback server that the check starts is fine). `timeoutMs` sets a time limit of 1 second to 60 minutes per check (default 15 minutes). The `after_create` hook installs dependencies.
- `kind` is what the check verifies (`type`, `lint`, `test`, `architecture`, `build`, `other`); when omitted it is `other`. It does not change how the check runs. Whether there are both a static check (`type` or `lint`) and a `test` is shown as the project's verification strength in **Projects and baselines** and in the PR tier evidence. If even one check declares a kind, the verification evidence perspective of a PR is not low while a static check or a test is missing; if no check declares a kind, it is only shown.
- State names and labels must actually exist in the tracker. The comparison ignores case and surrounding spaces.
- About a minute after the commit, a profile candidate appears in **Projects and baselines**; activate it. Operating settings such as polling and concurrency take effect without activation.
- Keys that were ignored or adjusted appear in what **Projects and baselines** observed in the definition.

### 6. The first ticket

1. Write one small change as a ticket. In the body, state the business intent ("why") and the goal ("what must be true for it to be done"). An observable success condition makes it better.
2. Add the required label (`milo`) and put the ticket in an active state (Todo).
3. At the next query (every 60 seconds by default) it becomes a request and the ticket review starts. The ticket gets a Milo status comment and a review section and, once it passes, the `milo-ticket-reviewed` label.
4. If the ticket needs more information, edit its body to answer the questions in the comment.
5. If it is classified as a new feature, review and approve the decision in **Requests and ADR decisions**.

### 7. Watch progress

- **Runs and PRs**: the run's current step (plan, build, evaluation), check results, remaining limits, preview screens, the PR and remote results.
- **Factory dashboard**: the workflow canvas and metrics. If the headline metrics are unconfirmed, turn on OTLP metric ingestion and PromQL queries in CloudWatch in the operating Region.
- The ticket: the status comment is updated at every step, and the status moves forward according to `tracker.states`.

### 8. PR review and merge

At first, the processing mode is manual review. Milo creates PRs and shows the tier only in Milo, and a person merges in the provider.

1. Read the PR body and the diff in the provider, and look at the tier's evidence and the check and scenario evidence in **Runs and PRs**.
2. Review and merge by the provider's rules. After the merge, the ticket moves to its done state.
3. When you are used to it, create and activate tier criteria in **Automation policies** and change the processing mode to display only or apply. Without active criteria, every PR is high (2 reviewers). Turning on apply mode with CodeCommit needs at least one active reviewer.

> [!WARNING]
> If merging into the base branch starts a deployment, check before you change to apply that it is acceptable for a low-tier PR (0 approvals) to be deployed.

### 9. How to tell it is working

| What to check                                         | When it is healthy                                                                                          |
| ----------------------------------------------------- | ----------------------------------------------------------------------------------------------------------- |
| The installation command                              | It prints the installation address and finishes without failure, including the Code Runtime readiness check |
| Connection capabilities in **Projects and baselines** | Reading, publishing, CI, reviewers and merging show as confirmed                                            |
| The observed definition in **Projects and baselines** | There is no definition error, and you activated the profile candidate made from your `MILO.md`              |
| The ticket                                            | It has a status comment, a review section and the `milo-ticket-reviewed` label                              |
| The run in **Runs and PRs**                           | It moves through plan → build → evaluation and the registered checks pass                                   |
| The provider                                          | A PR that is not a Draft is open, and the required CI runs on its head                                      |
| Alarms                                                | You approved the SNS confirmation email and the alarms are normal (`OK`)                                    |
| The canary (if on)                                    | That day's factory canary request is judged as passed and its PR is closed                                  |

### Common problems

| Symptom                                                             | Cause and action                                                                                                                                                                                                                                                                                        |
| ------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| A ticket does not become a request                                  | Check the required labels and the active state, check for a comment from the ticket review asking for more information, and check that the Jira site is in `--provider-origins`                                                                                                                         |
| The review keeps asking for more information                        | The body lacks an intent and a goal. Answers on your management screen are rejected; edit the ticket body                                                                                                                                                                                               |
| A ticket is stuck waiting for its ticket review                     | The ontology is on but there is no adopted business model. Adopt a model or turn the ontology off in **Projects and baselines**, and the review starts without any edit to the ticket                                                                                                                   |
| PRs come out only as Drafts                                         | Without registered checks, they are bootstrap Drafts. An exhausted limit or the same failure 3 times also gives a Draft                                                                                                                                                                                 |
| A PR keeps waiting for CI                                           | Check that CodeBuild builds the PR head commit. Milo does not start the first build itself                                                                                                                                                                                                              |
| The CodeCommit connection fails because assuming the role is denied | Check that the role ARN is in `--source-roles` and that the two roles and the external ID in the trust policy are correct                                                                                                                                                                               |
| A connection capability is unconfirmed                              | A permission is missing from the delegated role; outside the operating Region, add the CodeCommit and CodeBuild addresses to `--provider-origins`                                                                                                                                                       |
| GitHub automatic merge does not work                                | With a token whose scopes cannot be confirmed by a query, the write capability is unconfirmed and automatic merge is not allowed                                                                                                                                                                        |
| Publishing rejected · commit limit exceeded                         | CodeCommit allows up to 100 files per commit and 6 MB per file. Split the request                                                                                                                                                                                                                       |
| A hook cannot download packages                                     | A hook's network goes through the proxy. A tool that does not follow `HTTP(S)_PROXY` cannot use the network                                                                                                                                                                                             |
| No profile candidate appears                                        | See the reason in what **Projects and baselines** observed in the definition. A format error, an unknown template variable or filter, or a definition that contains a secret creates no candidate. A definition that changed only operating settings also takes effect immediately, without a candidate |
| Dashboard metrics are unconfirmed                                   | Turn on OTLP metric ingestion and PromQL queries in CloudWatch in the operating Region                                                                                                                                                                                                                  |
| An update stops before it starts                                    | A rollback trigger alarm is already in alarm. Fix the cause, or for an unrelated fix deploy with `--no-rollback-triggers`                                                                                                                                                                               |
| Local `bun run test:runtime` reports `tool_unavailable`             | The host blocks user namespaces or mounts. Follow the `MILO_LOCAL_SANDBOX=unconfined` instructions in [development.md](development.md)                                                                                                                                                                  |

### Updating and removing

- **Update**: run `bun run cloud:deploy` again with the same `--namespace`. The command does not remember the namespace. Options you do not give keep their deployed values, and only changed images are built. If a core alarm goes off within 10 minutes of the update, Platform returns to the previous deployment.
- **Remove**: `bun run cloud:destroy --namespace <name>` deletes only the stacks and leaves retained data such as the canonical table, S3, secrets, ECR and the user pool. `--delete-data`, confirmed by typing the namespace again, also deletes the retained data. To install again with the same namespace, first delete the data with `--delete-data`.
- Removal does not delete the connected repositories, PRs and tickets, the delegated role and PR CI in the repository's account, or the Region's shared observability resources ([installation.md](installation.md#removal)).

## Local development and verification

To change Milo itself or run it locally, follow these steps. The detailed conditions are in [development.md](development.md).

```sh
bun install --frozen-lockfile
bun run tools:prepare
bun run setup        # creates .env and .milo/; existing values are not overwritten
bun run local:up     # DynamoDB Local, the object store, the development Code Runtime
bun run dev          # API (4310), local Worker
# or bun run local:app alone runs every component of the two lines above in containers (docs/local.md)
bun run verify       # all formatting, lint, type, contract, server, infrastructure and isolation checks
```

- The API is at `http://127.0.0.1:4310`. To run a management screen with it, see [SPEC.md section 6](../SPEC.md#6-where-the-screen-goes); its sign-in takes the token in `.milo/admin-token`. Real work needs `MILO_MODEL` in `.env` and `.milo/model-secret.json`.
- To call only the model on Amazon Bedrock and run everything else locally, run `bun run local:bedrock --model <inference profile> --region <region>` after `bun run setup`. The local stand-in for each AWS component, the permissions needed, connecting a test repository and what cannot be verified locally are in [Running end to end in local Docker](local.md).
- To narrow the scope, use `bunx vitest run <test-file>`, `bun run server:verify` for the server, `bun run test:runtime` for the real isolation and `bun run test:flow` for a ticket's whole way.
- CI for the Milo repository is the `MiloCi` stack, separate from an installation. Deploy it with `bun run ci:deploy --repository <CodeCommit repository name>`, and CodeBuild runs `bun run verify` on every push and PR ([development.md](development.md#milo-ci)).
- Passing with local stand-ins, checking in real containers and acceptance with real providers are different kinds of evidence.

## Where the code is

| Component                                     | Location                                                                                                                                             |
| --------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------- |
| API (Lambda and local HTTP modes)             | `server/crates/api`; per feature the crates of its rules, services and operations ([server layout](architecture.md#server-layout))                   |
| Dispatcher pass and conductor step            | `server/crates/dispatcher`, `server/crates/conductor-step`, `server/crates/control`, `server/crates/control-loop`                                    |
| Local Worker                                  | `server/crates/worker`                                                                                                                               |
| Code Runtime                                  | `server/crates/rt-*`                                                                                                                                 |
| Provider connections (source, tracker, event) | `server/crates/connectors`, `server/crates/forge`, `server/crates/codecommit`, `server/crates/git`, `server/crates/events`, `server/crates/trackers` |
| Canonical store (DynamoDB)                    | `server/crates/store`, `server/crates/table`                                                                                                         |
| Shared record types and contracts             | `packages/core`, `packages/runner`, `contracts/`                                                                                                     |
| Management screen specification               | `SPEC.md`, `contracts/http/openapi.yaml`                                                                                                             |
| AWS installation (CDK)                        | `packages/infra`                                                                                                                                     |
| Installation plugin                           | `plugins/milo`                                                                                                                                       |

## Further reading

- [installation.md](installation.md): installation values, the CodeCommit delegated role, PR CI, your management screen, connections, the first ticket
- [configuration.md](configuration.md): all `MILO.md` keys, templates, hooks, language tools, tracker adapters
- [operations.md](operations.md): authentication, provider connections, PR landing, the factory loop, recovery, telemetry, alarms
- [local.md](local.md): call only Bedrock on AWS and run everything else end to end in local Docker (`bun run local:app`)
- [development.md](development.md): running locally, verification commands, Milo CI
- [architecture.md](architecture.md): architecture and trust boundaries
- [ADR index](adr/.mapping.json): all implementation contracts
