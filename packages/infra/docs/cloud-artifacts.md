# Local cloud artifacts and adapter integration

**Purpose.** Build reviewable local artifacts and explain the completed Lambda bindings without implying publication, deployment or live AWS acceptance.

**Context.** The parent owns root manifests, lockfile, build bindings and local compose/config. These routines never execute AWS commands. Actual AWS evidence must be collected separately by an authorized operator.

## Handler and environment bindings

Every `/api` path reaches the Go API (`server/cmd/api`), a Lambda zip. The control image's entries are its Go commands `/opt/milo/bin/dispatcher` (the dispatcher pass, `<namespace>-dispatcher`) and `/opt/milo/bin/conductor-step` (one conductor step, `<namespace>-conductor-step`), each a function's image command; neither holds a round, which runs in the Code Runtime and outlives any step.

| Recipient     | Implemented binding                                                                                                                           | Reason                                                                                               |
| ------------- | --------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------- |
| API           | `MILO_PUBLIC_URL_PARAMETER = /<namespace>/console/public-url`; `MILO_COGNITO_CLIENT_ID_PARAMETER = /<namespace>/console/client-id`            | Read the console's address and sign-in client, which are declared after the API's Function URL       |
| Control steps | `MILO_REVISION = WorkerSourceCommit`; `MILO_CONDUCTOR_STATE_MACHINE_ARN = <namespace>-conductor`; `MILO_RUNTIME_ARN_PARAMETER`; `HOME = /tmp` | Start and list only this installation's conductors; find the Code Runtime from its deployment record |
| Invoker roles | The state machine role invokes only the conductor-step alias; the schedule role invokes only the dispatcher alias                             | Neither can reach data, the Code Runtime or another function                                         |

CDK supplies the API and control-step bindings shown above. Missing or mismatched expected values still fail closed. The parent integrated the root build, lockfile and local configuration. CDK separately exposes API-only `OperatorSubjects` and API/control `ProviderOrigins`; their behavior and defaults are in [the integration contract](integration.md).

## Build and package locally

Every Go executable of a release comes from one Go build: `scripts/cloud/build-go.mjs` builds the commands of the requested components from the verified context in one `go build` (the Go release of `server/go.mod` with `GOTOOLCHAIN=local`, `CGO_ENABLED=0`, linux/arm64, `-trimpath -buildvcs=false -tags lambda.norpc -ldflags '-s -buildid='`; `GO_SETTINGS` and `GO_BUILD_FLAGS` are defined there only) after `go mod verify`, into a new directory with a manifest binding each executable's SHA-256 to the context's commit and tree. A command is the same bytes whichever other components the build includes and whatever the build cache holds. `build-zip.mjs` packs a zip's command from that directory, and both Dockerfiles copy theirs from it as the BuildKit named context `milo-executables`; nothing compiles in an image. `server/Control.Dockerfile` makes the control image (`worker`): `dispatcher` and `conductor-step` on `public.ecr.aws/lambda/provided:al2023` pinned by digest, with Git for trusted repository operations and no Node.js. It has no entrypoint, so each function's image command is its Go executable. Its probe needs no Node.js: it reads `/opt/milo/revision`, runs `git --version`, and starts each command under the base image's Lambda runtime interface emulator and invokes it once, where it must answer a `ControlStepFailure` function error (it started, served the Runtime API and failed closed without an installation). Neither image includes a Docker daemon/socket or user environment files.

Set `MILO_RELEASE_REVISION` to the reviewed source commit. Context creation requires that exact clean checkout; an uncommitted worktree cannot masquerade as a source-commit release. Only allowlisted tracked source/build inputs are copied, with a byte hash inventory; `.env`, `user.env`, credential directories, caches and symlinks are excluded/rejected. Existing output directories are not overwritten.

```sh
node scripts/cloud/context.mjs --out scripts/cloud/.local/context --revision "$MILO_RELEASE_REVISION"
node scripts/cloud/build-go.mjs --context scripts/cloud/.local/context --revision "$MILO_RELEASE_REVISION" --components 'worker runtime go-api schema' --out scripts/cloud/.local/executables
node scripts/cloud/build-image.mjs --context scripts/cloud/.local/context --executables scripts/cloud/.local/executables --component worker --revision "$MILO_RELEASE_REVISION" --proof scripts/cloud/.local/worker-image.json
for zip in go-api schema; do
  node scripts/cloud/build-zip.mjs --context scripts/cloud/.local/context --executables scripts/cloud/.local/executables --component "$zip" --revision "$MILO_RELEASE_REVISION" --out "scripts/cloud/.local/$zip.zip" --proof "scripts/cloud/.local/$zip-zip.json"
done
node scripts/cloud/tools-context.mjs --checkout "$MILO_TOOLS_CHECKOUT" --out scripts/cloud/.local/tools --lock scripts/cloud/.local/context/tools.lock.json
node scripts/cloud/build-image.mjs --context scripts/cloud/.local/context --executables scripts/cloud/.local/executables --component runtime --revision "$MILO_RELEASE_REVISION" --tools scripts/cloud/.local/tools --proof scripts/cloud/.local/runtime-image.json
```

The image builder requires a local Unix-socket Docker daemon and already cached ARM64 base images: the digest-pinned references each Dockerfile's `FROM` names (`BASES` in `packages/infra/src/toolchains.ts`, which a test keeps equal to them), for example `docker pull --platform linux/arm64 <reference>`. There is no pull/push operation or deployment fallback; a missing base fails before the build. Every image builds with the default local BuildKit builder, which uses the daemon's own images, with `--provenance=false --sbom=false` so the result is one image manifest, never the image index Lambda refuses. Runtime also takes the named `milo-tools` context and builds the Dockerfile's `runtime` target, which holds `runtime` and `runtime-worker` only; its `development` target adds `runtime-development` and `runtime-verify` for Compose and `pnpm test:runtime`. Each image proof lists the SHA-256 of the executables it holds. Its Dockerfile remains owned by the Runtime implementation.

`MILO_TOOLS_CHECKOUT` must be an existing clean local checkout at the exact repository, commit and tag in `tools.lock.json`. No clone, checkout or fetch is performed. The tools context exports only the reviewed adr-writer/ontology-writer files and LICENSE; its proof binds the lockfile hash and every copied file. Runtime image inspection checks the baked revision, the Go executables, tool versions/license and installed Codex command, and records the tool commit/lock digest in its local image proof. The probe is a local package check, not proof of AgentCore sandbox acceptance.

The build context holds only what the executables, images and zips are built from: the Go module (`go.mod`, `go.sum`, the non-test sources and the documents they embed), `server/Control.Dockerfile`, the Code Runtime's `packages/runner/AgentCore.Dockerfile` and `assets/`, `tools.lock.json` and the build scripts. No workspace manifest, lockfile, TypeScript package or console source enters it. Build steps can install pinned public package/system dependencies inside the build context; they do not use AWS deployment credentials. Local image proofs deliberately leave registry publication and AWS verification unset.

## Synthesis and explicit operator evidence

Docker's classic image store reports a configuration digest as its local image ID; the containerd image store can report the image manifest digest. Release verification binds the inspected ID to the published configuration or manifest digest, and separately checks the exact registry digest and immutable source tag. Neither format permits an unrelated image ID.

Synthesis produces template hashes, retained-resource intent, local image proofs when supplied, and explicit `not-run` / `not-performed` remote states. It records whether the requested commit matches the actual clean checkout. A template hash does not identify an existing deployed resource.

```sh
node scripts/cloud/synth-manifest.mjs --out scripts/cloud/.local/review --revision "$MILO_RELEASE_REVISION" --configuration "$MILO_CONFIGURATION_REVISION"
node scripts/cloud/verify-release.mjs --expected scripts/cloud/.local/expected.json --commands true
node scripts/cloud/verify-release.mjs --expected scripts/cloud/.local/expected.json --evidence scripts/cloud/.local/evidence.json
```

`--commands true` prints argument arrays for explicit read-only operator commands, without executing them. Expectations identify the reviewed image source commits, local config/image digests, published manifest digests, numbered aliases/endpoints, the public entry, selected Bedrock profile/resources, execution roles and existing-versus-new retained data. The matching evidence uses the AWS response shapes exercised in `scripts/cloud/cloud.test.mjs`: image tag lookup and image manifest, immutable repository settings of the control and Code Runtime images (`expected.images.worker`, `expected.images.runtime`), the Go API's alias, function and policy (`expected.goApi`: alias, version, `sourceCommit` and the zip's `codeSha256`, which the version's `CodeSha256` must equal), the schema initialization's alias and function (`expected.schema`, the same four values; both must be arm64 zips on `provided.al2023`), the dispatcher's and the conductor step's aliases and functions (`expected.dispatcher`, `expected.conductorStep`: alias and version; each must be an arm64 image function at the control image's digest with `MILO_REVISION` its source commit and its own Go command as image command, with no entrypoint), Runtime endpoint/configuration, the public entry (`expected.ingress`: the `distributionId` and the Edge stack's `webAclArn`): the Go API alias's Function URL (`AWS_IAM`, `RESPONSE_STREAM`), its invocation policy (only `cloudfront.amazonaws.com` for that distribution, `lambda:InvokeFunctionUrl` and `lambda:InvokeFunction` through the URL), the distribution's configuration (the web ACL, `/api` and `/api/*` reaching the URL's origin with no edge function, that origin signed through an access control), the access control itself, read by the ID those answers give — listed once they are collected — and the CloudFront web ACL with its blocking managed rules, the dispatcher schedule read by its name and group (`schedule.name` `dispatch`, `schedule.group` the namespace), the change announcement rule and its targets, the rules naming the dispatcher alias as their target (none: only the schedule starts it), the rules naming the conductor-step alias with the default bus's rules (the announcement and the conductor-end rule, which must match only the conductor state machine's execution ends) and the conductor-end rule's targets, read by the name that list gives it — listed by `--commands true --evidence <collected.json>` once the first commands' answers are collected, the trace segment destination, the `aws/spans` log group and the region's CloudWatch Omni spaces (named by `observability.spaceName`), and complete role-policy observations, including the control steps' role (`controlSteps`), whose Runtime and record access must name only the Code Runtime and its record.

Preserve raw captured results beside the normalized evidence. Collect every inline policy and the attached-policy list for the actual execution roles; do not omit a policy to pass a check. For retained data, record before/after physical identifiers and the stack template's Retain setting, distinguishing existing data from new resources. Verification rejects digest/version/configuration/policy mismatches and reports only that supplied evidence matches. It cannot authenticate edited JSON files or prove live login, traffic, sandbox behavior or application budgets.

## Local checks and readiness limits

```sh
(cd server && go test ./internal/control/... ./cmd/...)
pnpm exec vitest run tests/lambda.test.ts
pnpm exec vitest run scripts/cloud/cloud.test.mjs
```

The cloud script tests run in root `pnpm test`. The native Lambda tests exercise the real local stream/decorator boundary, including complete responses above 6 MiB, exact bytes, cookies, duplicate-header rejection and failed-stream handling. The Go control-step tests (`server/internal/control`) use a stand-in for the state machine service and never call AWS.

No image publication, deployment or traffic switch is included. If the reviewed commit, required parent entrypoints, local base images, tool evidence or environment/IAM bindings are missing, that step is not ready; earlier local checks do not replace it.

The IAM-only `SchemaMigrationAliasArn` runs the idempotent schema initializer: `server/cmd/schema`, released as the `schema` zip (`lambda/schema/<SchemaSourceCommit>.zip`, pinned by `SchemaCodeSha256`) on `provided.al2023` arm64 with the API's role. It applies `server/internal/store/schema.sql`, which the store embeds, creating what is missing without deleting or resetting data, and answers `{"ready":true,"store":"dsql"}`; a failure is a function error that names only its category. The installation command invokes it after each Platform deployment and before accepting HTTP or control-step readiness. It has no public route and performs no legacy-data import. Locally, `pnpm database migrate` runs the same command against the local PostgreSQL.
