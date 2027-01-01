# Decision log

## 2027-01-01 — A second emulator check runs the installation commands

- **Current ADR**: [managed-platform](./0001-managed-platform.md)
- **Change type**: requirement rule change
- **What**: One check on the AWS emulator, of the connections between the installed services → a second one that runs the commands of installation, update, rollback, removal and the development CI with the permissions the installation guide lists. Either counts as the deployment when a decision record is judged. The statement that the emulator requires no second factor at sign-in is gone: it does.
- **Why**: The user decided to test the AWS infrastructure only on the emulator for now, without a deployment, and that it must be ready to be deployed as it is. The connection check does not run the commands an operator runs, so it could not show that they install, update, roll back and remove.

## 2026-12-28 — Serve only the user's own screen

- **Current ADR**: [managed-platform](./0001-managed-platform.md)
- **Change type**: requirement rule change
- **What**: the installation serves the console Milo built → it serves the static files the user puts there, which Milo never writes.
- **Why**: The user decided that Milo ships no management screen and that each user has one built from the API's document and specification.

## 2026-12-28 — The connection check decides the criteria of a deployed installation

- **Current ADR**: [managed-platform](./0001-managed-platform.md)
- **Change type**: requirement rule change
- **What**: Criteria that observe a deployed installation, met only by a deployment to AWS → met by the connection check on the AWS emulator, and by local tests for what the emulator does not do.
- **Why**: The user decided that the emulator check counts as the deployment when a decision record is judged. It repeats on every change without an AWS account or its cost.

## 2026-12-26 — The stage decides the reasoning effort

- **Current ADR**: [managed platform](./0001-managed-platform.md)
- **Change type**: requirement rule change
- **What**: High effort in every stage, unrecorded → high effort for the stages that steer or gate later work, medium effort for the stages whose answer the runner or a person checks before it takes effect. The operating model stays one inference profile.
- **Why**: The user decided that the factory must run efficiently and at the lowest cost. Tension metric: tokens per ended request also fall by giving up on hard requests, so the share of ended requests that were merged is watched with them.

## 2026-12-25 — The canonical state is a DynamoDB table with point-in-time recovery

- **Current ADR**: [managed-platform](./0001-managed-platform.md)
- **Change type**: core architecture change
- **What**: Production canonical state in Aurora DSQL and local in PostgreSQL → one DynamoDB table in both. A schema migration Lambda and an installation step that initializes the schema → no schema step. A daily AWS Backup to a vault dedicated to the installation, retention of at least 1 day → point-in-time recovery of the table, retention from 1 to 35 days (default 35). Restoring to a new cluster and adopting it by identifier → restoring to a new table and adopting it by name, with deletion protection and point-in-time recovery required. A commit larger than one database transaction, which the store left to the engine's limits → an atomic commit of any size through a recorded pending commit. The installation command's emulator option, which completed an installation without the services the emulator lacked → a separate check of the connections between the deployed services before a deployment, which adjusts its own copy of the templates.
- **Why**: The user decided it. Milo uses the canonical store by key and serializes every write itself, so SQL had no use, and local AWS emulators run DynamoDB but not DSQL. Nothing was deployed yet, so there is no data to move.
- **What is now void**: the backup vault, plan and role; the schema function and its deployment parameters; the local PostgreSQL service.

## 2026-12-09 — A stop not judged within the grace period gets 30 seconds from the first judgment

- **Current ADR**: [managed-platform](./0001-managed-platform.md)
- **Change type**: requirement rule change
- **What**: 30 seconds from the next tick's judgment only when both the stop notification and the conductor-ended notification are lost → 30 seconds from the pass that first judged the stop in every case where no pass judged it before the grace period ended (notifications lost or delayed). The same clauses in execution/operations and execution/change are the same.
- **Why**: The TLA+ model of the run state machine showed that the literal sentence was stricter than the code, and the user chose the lenient side (what the code does now). Keeping 30 seconds from the stop time even when a single notification arrives late would require the scheduled pass to stay awake for the whole grace period, which conflicts with the same ADR's decision not to stay awake while idle.

## 2026-12-08 — Remove the edge signing function and the API gateway; one tick per scheduled invocation

- **Current ADR**: [managed-platform](./0001-managed-platform.md)
- **Change type**: core architecture change
- **What**: CloudFront → `us-east-1` Lambda@Edge signing → IAM-authenticated regional API gateway (web firewall) → API Lambda → CloudFront (web firewall, `us-east-1`) → Origin Access Control → IAM-authenticated API Lambda Function URL. For a request with a body, the caller sends the body's SHA-256. The exception to the Region boundary: Lambda@Edge → the web firewall for CloudFront. What starts periodic actions: schedules and provider notifications → schedules only. Ticks for polling intervals shorter than 1 minute repeated inside a scheduled invocation → polling intervals are at least 1 minute, so a scheduled invocation does only the ticks that are due and ends.
- **Why**: The only callers are the admin console and the installation agent, so the signing function and the API gateway needed too many deployment Regions, stacks and code for what they did, and removing provider webhooks (the same day's decision in requests/intake) also removed the reason to compute the body hash on the caller's behalf. Raising the polling minimum to 60 seconds (the same day's decision in projects/profile) means a scheduled invocation no longer has to stay awake for the full minute.

## 2026-12-08 — Mandatory MFA for console users and a stronger password policy

- **Current ADR**: [managed platform](./0001-managed-platform.md)
- **Change type**: requirement rule change
- **What**: No MFA on the user pool, the Cognito default password policy (at least 8 characters, four character types) → MFA mandatory for every user (the only second factor is authenticator app TOTP, no device remembering), passwords of at least 14 characters that each require an uppercase letter, a lowercase letter, a number and a symbol, temporary passwords valid for 7 days. Managed login handles TOTP registration and verification, and existing users register at their next sign-in. The user pool is changed in place, not replaced.
- **Why**: Chosen by the operator before going into production. Before Milo handles repositories where a merge is a deployment, this keeps the leak of one console account's password from leading to the approval and merge of a production change. SMS and email factors need per-account sending setup, and email is already the password reset path, so only TOTP is allowed.
- **What is now void**: the premise that a password alone obtains a console session.

## 2026-12-08 — Lenient reads and strict writes of the canonical state, daily backup and restore to a new cluster

- **Current ADR**: [managed-platform](./0001-managed-platform.md)
- **Change type**: requirement added
- **What**: Every read of a canonical record judged it strictly against the current contract and rejected the record for a single unknown field, writes were checked differently on each path, and there was no backup or restore path for the canonical state → reads ignore unknown fields and judge the rest against the current contract, and every write is checked strictly against the current contract. When a record with unknown fields is modified and written, those fields are dropped from the new revision. A new required field arrives over two releases, one that first writes it as an optional field and one that makes it required, and compatibility reaches only the immediately previous release. AWS Backup backs up the canonical cluster daily to a vault dedicated to the installation, and the retention period is an installation value (default 35 days, a deployment option). Restore means restoring to a new cluster and then adopting it by giving its identifier to the installation command, and Milo does not delete the previous cluster.
- **Why**: The operator decided this in order to use Milo on production repositories. If the immediately previous release, to which the automatic rollback of a platform update returns, cannot read the canonical state because of a field the next release added (for example a run's estimated cost), the rollback makes the outage worse. The canonical state can also be lost to a wrong write or an operating mistake, so daily recovery points and a path that moves the installation to one of them are needed. Preserving unknown fields on a modifying write does not fit strict write checks, so they are dropped.

## 2026-12-07 — Roll back a platform update automatically on core alarms

- **Current ADR**: [managed-platform](./0001-managed-platform.md)
- **Change type**: requirement added
- **What**: A platform update failed only when the stack update failed, and reverting it meant deploying the previous commit again → the installation command attaches the core alarms (API errors, dispatcher and conductor step errors, conductor execution failures) to the platform change set as CloudFormation rollback triggers and monitors for 10 minutes. If any of them alarms in that time, the stack returns to the previous deployment and the command reports a rollback. If an alarm is already in the ALARM state, the command stops without starting the deployment. When the operator gives `--no-rollback-triggers`, it deploys without rollback triggers and does not stop even while alarms are in ALARM, and it prints that fact and the alarms that were in ALARM. Schema initialization runs as soon as the update deploys the new schema function.
- **Why**: The user decided that when a Milo alarm goes off right after a platform deployment, CloudFormation rolls the stack back automatically. The user set the monitoring time to 10 minutes, the two periods those alarms (two of three 5-minute periods) need to alarm, and the installation command takes that much longer. The user decided to keep an option that deploys without rollback triggers so that a fix can be deployed even while an unrelated alarm is on.

## 2026-12-05 — Deploy Lambdas as reviewed ARM64 zips

- **Current ADR**: [managed-platform](./0001-managed-platform.md)
- **Change type**: requirement rule change
- **What**: The deployment configuration pins reviewed ARM64 images and Lambda aliases → the work runtime is a reviewed ARM64 image, and for Lambdas an alias pins the function version published from the zip that the ARM64 builder inside the installation account made from that commit, and the alias's code digest equals the digest of that zip.
- **Why**: While moving the servers to Go, the user decided to deploy the Lambdas as arm64 zips on the OS-only runtime ([platform/server-language](../server-language/0001-server-language.md)). That ADR decided that the change unit that introduces zip deployment also amends this release contract.

## 2026-12-04 — Multiple installations separated by namespace, and a removal command

- **Current ADR**: [managed-platform](./0001-managed-platform.md)
- **Change type**: requirement rule change
- **What**: One installation with fixed names per account and Region, no removal path → the installation command takes a namespace so that several installations can coexist, and the removal command deletes one installation's stacks and keeps retained data by default. A confirmed data deletion deletes only that installation's retained data.
- **Why**: The user decided to allow dev and prod or per-team installations in one account, and to make an installation removable without deleting the data of connected services.

## 2026-12-01 — adr-writer and ontology-writer 0.18.10 in the execution image

- **Current ADR**: [managed-platform](./0001-managed-platform.md)
- **Change type**: requirement value change
- **What**: adr-writer and ontology-writer in the work Runtime image 0.11.0 → 0.18.10.
- **Why**: The user decided to raise the versions in Milo's execution image to 0.18.10 together with the installed plugins. Baseline import and ontology work produce candidates with the latest rules (dependency boundaries, metric intent).

## 2026-12-01 — Remove model calls from the control steps

- **Current ADR**: [managed-platform](./0001-managed-platform.md)
- **Change type**: replacing the adopted alternative
- **What**: The control steps call the ticket review model set by the installation (default GPT-6 Luna) directly → ticket review also runs in a work session with the work model, and the control steps and the API do not call a model.
- **Why**: Ticket review became an analysis run that reads the repository.

## 2026-11-29 — The control steps do ticket review with a separate ticket review model

- **Current ADR**: [managed platform](./0001-managed-platform.md)
- **Change type**: requirement rule change
- **What**: The operating model is one profile set by the installation → the installation sets one work model and one ticket review model (default GPT-6 Luna) separately. The control steps may call only the ticket review profile and the work Runtime only the work profile, and the two models do not substitute for each other.
- **Why**: The user decided that unreviewed tickets are reviewed with GPT-6 Luna. The review is a single structured response without tools, so the control step calls it without a work session.

## 2026-11-29 — The work session answers with observed facts and the control step judges a stall

- **Current ADR**: [managed platform](./0001-managed-platform.md)
- **Change type**: architecture
- **What**: The stall is judged inside the work session → the work session answers with its status, active time and the time a running model process has produced no output, and the control step that the per-run state machine advances judges the stall and issues the instruction. The dispatcher hands a run that lost its conductor to a new conductor, which continues the same judgment.
- **Why**: The user decided that the agent runtime concentrates on the work and that a state machine outside the loop handles observation and stopping. An additional state machine only for monitoring would give the same run state two writers that advance it, so the judgment was gathered in the per-run state machine that already follows the work.

## 2026-11-27 — Install with one command and build images inside the account

- **Current ADR**: [managed platform](./0001-managed-platform.md)
- **Change type**: requirement rule change
- **What**: The operator deploys the stacks, images, schema, operator and web by hand in turn, and builds the images in the operator's ARM64 Docker → one command completes installation and update, and the ARM64 builder inside the installation account builds the images from a clean commit. The first operator is created without an invitation email, and the temporary password is put in a Parameter Store SecureString. Only changed components are updated, and a change set that replaces or deletes a retained data resource stops. Local development and checks use local Docker, and the same installation command can also be run and checked against a local AWS emulator (MiniStack). Steps for services the emulator lacks are reported as skipped steps.
- **Why**: The user required Milo to be a harness that deploys as easily as Symphony, chose one command and an in-account ARM builder, and said that local testing must be possible with Docker and an AWS emulator such as MiniStack. Tension metric: the abuse in which automatic execution without review loses data is prevented by blocking the replacement and deletion of retained data.
- **What is now void**: the operator's manual step-by-step release and the requirement for a local ARM64 build.

## 2026-11-27 — A model the installation sets; delete the migration-only contracts and the rationale from another system

- **Current ADR**: [managed platform](./0001-managed-platform.md)
- **Change type**: requirement value change
- **What**: The operating model is GPT-6.1 Sol only → it is one Bedrock OpenAI inference profile set by the installation (default GPT-6.1 Sol), and the model permission is limited to that profile and its underlying model. Delete the 4 rows of preservation conditions for the Seoul→Tokyo Region migration with their alternative and consequence sentences, the row on the import path for local SQLite data, and the rationale that was based on a reference implementation.
- **Why**: The user defined Milo as a harness that goes into any account and chose to receive the model as an installation parameter. The migration is the history of one installation, and there are no users yet, so there is no data to preserve. The release verification that checks that data to be retained was not replaced in a release is a safeguard unrelated to the migration, so it stays.
- **What is now void**: the fixed model, the preservation conditions of the Region migration, and the local SQLite import.

## 2026-11-27 — A harness that goes into any account

- **Current ADR**: [managed platform](./0001-managed-platform.md)
- **Change type**: requirement rule change
- **What**: Operating resources are in Tokyo → they are in the one operating Region set by the installation (a Region where AgentCore Runtime V2 and the operating model are available), and the current installation is in Tokyo. Account, repository, tracker, team and Region values come only from parameters and connections; a shared resource that is unique in the account or Region is created when missing and used as is when present; and no per-installation resource made by hand in advance is assumed.
- **Why**: The user defined Milo as a cloud-native implementation of OpenAI Symphony that is not tied to a particular system: a harness that, once deployed and connected, sets up an AWS-native factory.
- **What is now void**: the condition that the operating Region is fixed to Tokyo.

## 2026-11-26 — Orchestration on polling-interval ticks and when a stop with lost notifications is judged

- **Current ADR**: [managed-platform](./0001-managed-platform.md)
- **Change type**: requirement rule change
- **What**: Rereading running tickets every 10 seconds, repeated inside a scheduled invocation → on every tick of the project's polling interval, reconcile and then assign. The 30-second guarantee after a stop or deadline is the same even when all notifications are lost → when all of those notifications are lost, within 30 seconds of the next tick's judgment.
- **Why**: The user chose a structure in which one tick does both reconciliation and assignment, as in Symphony, so that even as the amount of work grows, provider and canonical reads grow only with the number of ticks. Keeping the 30 seconds even when all notifications are lost would have required orchestration to stay awake between ticks.
- **What is now void**: the reading that 30 seconds from the stop time is guaranteed even for a stop whose notifications are all lost.

## 2026-11-26 — Rereading a run whose termination is unconfirmed, and administrator settlement

- **Current ADR**: [managed-platform](./0001-managed-platform.md)
- **Change type**: requirement rule change
- **What**: A run whose termination is unconfirmed is treated as still being followed and keeps holding its execution slot → it is read again, and if it cannot be settled in the end, only an administrator's settlement releases the slot.
- **Why**: The implementation review reproduced a counterexample in which the AWS path never reread a run with unknown termination and permanently held an installation slot and a write reservation, and the user chose rereading and administrator settlement.
- **What is now void**: indefinite holding by a run with unknown termination.

## 2026-11-25 — How long waits and long steps proceed

- **Current ADR**: [runtime](./0001-managed-platform.md)
- **Change type**: architecture change
- **What**: The run's state machine advances the external CI wait, the user approval wait and the merge → a dispatcher step checks the canonical state and advances them. Steps that exceed the Lambda limit run in a separate AgentCore session → every step ends within the limit, and long work is divided over several steps through progress state in the canonical state.
- **Why**: The user adopted the current implementation after the implementation review. It keeps no state machine resume tokens for waits that last days, and it keeps a single execution path for the orchestration identity.

## 2026-11-24 — Event and state machine orchestration without a resident Worker

- **Current ADR**: [runtime](./0001-managed-platform.md)
- **Change type**: architecture change
- **What**: A 1-minute EventBridge wake-up and a resident AgentCore Worker holding a renewable lease → Lambda control steps, a Step Functions Standard state machine per run, and EventBridge Scheduler and notifications. A new session per task → the fix rounds of the same request reuse the session.
- **Why**: The user specified removing the resident orchestrator and the dependency on a local machine. A resident Worker waits for a round in memory, so a Worker restart or deployment stops the round in progress.

## 2026-11-23 — Public internet access for workspace hooks

- **Current ADR**: [runtime](./0001-managed-platform.md)
- **Change type**: requirement rule change
- **What**: Generated code has no network → only adopted hooks reach the public internet, through a filtering proxy; loopback, link-local and private addresses and AWS credentials are blocked.
- **Why**: The user decided to allow the network to hooks for preparation such as installing dependencies.

## 2026-11-23 — Update the Worker and the work Runtime at the same time

- **Current ADR**: [runtime](./0001-managed-platform.md)
- **Change type**: requirement rule change
- **What**: The Worker update waits for the work Runtime update to complete → both Runtimes are updated at the same time. At startup, the Worker reads the work Runtime identifier recorded by the deployment, and the invocation permission stays on the exact work Runtime.
- **Why**: The user required a further reduction of the deployment time. This removes the order in which the Worker update (about 3 minutes) followed the work Runtime update (about 4 minutes) in a full release.

## 2026-11-23 — Use the AgentCore default endpoint

- **Current ADR**: [runtime](./0001-managed-platform.md)
- **Change type**: requirement rule change
- **What**: A separate endpoint pinned to the reviewed AgentCore version → the AgentCore default endpoint. The default endpoint points to the latest version made by the reviewed deployment, and the caller checks the image revision on every call.
- **Why**: The user required a shorter deployment time. In measurements, the default endpoint switched to the new version the moment the Runtime became ready, and switching the pinned endpoint added about 3.5 minutes per Runtime.

## 2026-11-23 — Raise the execution limits

- **Current ADR**: [runtime](./0001-managed-platform.md)
- **Change type**: requirement value change
- **What**: 2 per installation, 1 write to the same repository, 30 active minutes, 3 rounds → concurrent runs set by the operator (default 10), 1 write to the same logical change, 240 active minutes, 20 rounds.
- **Why**: The execution limits were raised together with execution/change and operations.

## 2026-11-13 — Source provider role delegation

The user required an AWS CodeCommit connection. The [current decision](0001-managed-platform.md) gives permission to assume the reviewed target roles only to the API and the authoritative Worker, gives no such permission when there is no target, and gives the model Runtime no source provider permissions.

## 2026-11-06 — Full move to Tokyo and Runtime V2

The user approved the use of Runtime V2 and the move of the whole production environment to Tokyo. The [current decision](0001-managed-platform.md) places regional resources in Tokyo, uses global CloudFront and the mandatory `us-east-1` Lambda@Edge, and preserves work isolation, the single performer and existing data, permissions and cumulative usage after a snapshot restore.

## 2026-11-03 — Remove the dedicated VPC

The user approved removing Milo's dedicated VPC. The [current decision](0001-managed-platform.md) places Lambda and AgentCore in the AWS-managed network and keeps Cognito, IAM, private S3, TLS and generated code isolation. The egress port filter of security groups and the additional restrictions of VPC endpoint policies go away.

## 2026-11-03 — Bedrock model and authentication

The user specified an AWS deployment and the use of Bedrock GPT-6.1 Sol. The [current decision](0001-managed-platform.md) replaces the implementation that used an OpenAI API key for production authentication with an AWS execution identity, and keeps generated code separated from credentials.
