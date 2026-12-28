# Architecture and Trust Boundaries

The Lambda API (the Go API, which serves every `/api` path) accepts authenticated user intent. Nothing resident coordinates the work: a dispatcher Lambda pass, started every minute by EventBridge Scheduler, ticks each project at its polling interval: a tick first judges stops for running work, then claims durable work and reconciles pull requests. Re-reading the tickets with work and polling the providers go on beside the ticks, per connection at the project's interval, so a slow tracker never delays a tick. A change the API announces or the end of a conductor execution runs a tick of its own at once through the conductor-step Lambda, so it never waits for the scheduled pass. Each claimed run is advanced step by step by its own Step Functions execution (its conductor). A separate AgentCore task session runs Codex and repository checks. Only the API and the control steps can change canonical state. Repository contents and model output are evidence, never authority: a review's claim that a defect predates the change lowers nothing until the control service finds every quote it cites unchanged in the base commit and the head, and a check's declared kind changes neither how the check runs nor how its result is judged.

```mermaid
flowchart LR
  User[Your management screen] --> Edge[CloudFront, WAF and Cognito]
  Edge -->|OAC-signed Function URL| API[Lambda API]
  API --> State[(DynamoDB)]
  API -->|change announced| Bus[EventBridge]
  Schedule[EventBridge Scheduler] --> Dispatch[Dispatcher Lambda]
  Bus --> Dispatch
  Dispatch --> State
  Dispatch -->|claim records conductor| Conductor[Step Functions: one run]
  Conductor -.->|execution ended| Bus
  Conductor --> Step[Conductor step Lambda]
  Step --> State
  Step --> Task[AgentCore task session]
  Step --> Objects[(Private S3)]
  Task -->|one job grants| Objects
  Step --> Source[Source provider and existing CI]
```

## Canonical state and control ownership

`StateStore` separates services from persistence. It keeps documents by key in one DynamoDB table; local development and the tests run the same store on DynamoDB Local. A conditional installation epoch serializes cross-record admission, approvals, revisions and audit changes: a transaction reads the epoch first and commits only when no other transaction advanced it, else it runs again. A transaction larger than one DynamoDB transaction is recorded whole before the epoch decides it, and the next transaction finishes one a stopped process left. Expected revisions reject stale edits. A dispatcher tick holds a renewable controller lease only while its own steps run, so ticks never overlap; the work a tick starts beside itself (control jobs, factory-definition reads, ticket write-back) goes on under a separate background lease that one process holds at a time, and no tick waits for it. Each run records its current conductor; every canonical transaction a conductor step causes checks inside the transaction that the step's conductor is still the run's, so a superseded conductor's late step neither starts work nor records an outcome. Change announcements follow durable writes and can be duplicated or lost; the scheduled pass recovers the work independently. The API announces only a successful request that wrote the work list a tick reads (requests, runs, pull requests, operations, projects, event connections, control jobs, factory definitions), waiting only briefly for the event bus, since a Lambda function is frozen once it answers; signing in or out and reads announce nothing.

Large immutable bodies are stored in private S3 and referenced by digest and size. State remains available only through current authenticated API checks. Input grants pin an S3 object version. Output grants permit one job key, and the controller verifies identity, digest, size and actual termination before accepting results.

## Execution and recovery

The dispatcher's claim enforces the operator-set installation concurrency, lower project and per-ticket-state limits from the factory definition, and one writer per logical change. Waiting work starts in ticket priority order. A request shares one active-time and round allowance, its first round included; within a round Codex continues one thread up to a turn limit. Infrastructure failures retry with a bounded backoff without consuming rounds. The values are in [configuration](configuration.md) and the ADRs. Queue and Runtime startup waits, user review and external CI waits do not reset or consume active usage. A conductor step follows its run's work for a bounded time and then ends without cancelling it; the state machine waits (or until a retry is due) and the next step follows the same execution again, recorded on the run before it was sent, so a round is never started or accepted twice. The step also judges stalls: the Runtime reports how long its running model process has been quiet and never times a stall itself; once that reaches the run's pinned stall time the step tells the Runtime to stop that process as stalled, and status reads that fail for the whole stall time stop the work as stalled. Rounds are not tied to any step's lifetime: a lost conductor is replaced by one that continues where the run stands, and an execution no step follows any more is ended by the dispatcher. Finite administrator limits remain explicit; a task above AgentCore's 8-hour service capacity is rejected before execution, never silently shortened.

Each task receives fixed input and a unique session. The trusted supervisor owns model credentials and signed object grants. Bubblewrap/user namespaces, a pinned Codex permission profile, protected Git metadata and checks that each get a network namespace with only their own loopback isolate generated commands from credentials, control data and other work. Adopted workspace hooks, and the installation of the language tools an adopted profile declares, run in the same isolation and reach public addresses only through a filtering proxy; loopback, link-local and private addresses and every credential stay unreachable. Installed tools stay outside the workspace, read-only for every later process. Readiness executes both real isolation paths before resolving a model key. There is no daemon, Docker socket or direct-execution fallback inside AgentCore.

Cancellation, deadline or a superseded conductor closes admission and attempts cleanup within a bounded time; a cancellation recorded between steps is seen by the next step, within the wait. Tickets with work are re-read at their project's polling interval; Milo receives no provider webhooks. A stop whose every notice is lost is judged at the next tick, and the cleanup time runs from that judgement. A ticket re-read that finds the ticket terminal cancels its work; one that finds it outside the active states, without a required label, or no longer returned (deleted or not visible) holds its request, so the running round's next step stops it, and a later re-read that finds the ticket active again resumes the same work within its allowance. Unconfirmed termination retains an unknown outcome and blocks unsafe follow-up. Dispatch receipts survive restart; uncertain remote writes are read back, never blindly resent. A completed candidate cannot approve its own ADR, policy or PR.

## Identity and external boundaries

Milo ships no management screen. The API is the whole management interface, and a screen a user builds from [SPEC.md](../SPEC.md) and the [OpenAPI document](../contracts/http/openapi.yaml) is an untrusted client of it: the API checks the member, role, expected revision and rules of every request, whatever the screen shows.

Cognito authorization code login uses PKCE, one-use state and nonce, verified issuer/client claims, and opaque secure sessions. Current Milo memberships decide project authority; Cognito groups cannot grant it. CloudFront, with its web ACL, signs each API request to the API's IAM-authenticated Function URL through Origin Access Control, replacing any viewer Authorization, and only that distribution may invoke it. A caller states the body's SHA-256, which the signature covers. The streaming Lambda adapter verifies the complete body hash, removes the signed transport and every internal header but the installation agent's token, and refuses headers that could be read two ways; the session cookie or that token is the application credential.

Source read, publication, CI and conditional merge remain distinct capabilities. Every mutation records intent before transmission and checks current authority immediately before sending. The model Runtime has no canonical table, general bucket, source-mutation, state machine, schedule or event permission. The control-plane roles and model secrets have separate IAM roles and encryption boundaries.

## Server layout

The package and Go module layout is in [AGENTS.md](../AGENTS.md). Inside `server/internal/api` the code is split by feature:

- `features/<feature>/domain/`: the feature's pure rules (definition parsing, claim order and concurrency limits, loop metrics, review facts). They depend only on the contracts, `internal/domain`, other domain rules and hashing.
- `features/<feature>/handler/`: the feature's services, which read state through the ports, apply its rules and write the result (`Runs`, `Automation`, `Delivery`, …), and `features/<feature>/routes/`, which parse input and call services.
- `platform/`: what features share — the ports (`StateStore`, `EventPort`, the runner), `Context` (ports, clock and authority checks), hashing and the adapters: S3 (`storage/`), Step Functions, AgentCore, SSM and EventBridge (`runtime/`) and CloudWatch (`telemetry/`). The canonical store is `internal/store` (DynamoDB), Cognito sign-in `auth/`, and the providers `internal/connectors`.
- `services/` composes the services, `application/` and `routes/` the HTTP application, `config/` and `persistence/` choose adapters, and `internal/control` holds the dispatcher pass and the conductor step over all services.

CDK synthesis, local images, mock-provider tests and local kernel probes are distinct evidence. They do not prove a deployed AgentCore endpoint or actual provider acceptance. Use the deployment review and integration contract under `packages/infra/docs/` before a separately authorized rollout.
