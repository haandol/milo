# Running end to end in local Docker (only Bedrock on AWS)

This guide describes how to run Milo in Docker on your machine through every stage after the tracker. The scope is intake of a Linear issue (the real SaaS, read with an API key, no webhook) or a request you enter directly → analysis → plan, build and evaluation in the Code Runtime → a PR in a real GitHub test repository → CI wait, review and merge. The only thing it actually uses on AWS is Amazon Bedrock, which serves the work model, called with a copy of your AWS credentials. If you use the model provider's key (`.milo/model-secret.json`), it does not use AWS either.

There are two ways to run it; do not use them at the same time. Both use the single controller lease of the canonical store, and the same execution service.

- **A. All containers** — `bun run local:app`. Every component, including the API and the Worker, is a Compose service. The host needs only Docker, the repository tools for building (Bun, Rust) and credentials. Use this when an operator actually tries Milo out.
- **B. Development mode** — `bun run local:up` + `bun run dev`. Only DynamoDB Local, the object store and the execution service are containers; the API and the Worker are host processes. Code changes apply right away.

> Do not connect a local Milo to a repository or team in production use. A local installation also creates work branches, commits and PRs in the real repository, merges in apply mode, and writes comments, states and labels to Linear issues. Use only a test repository that you can discard or recreate and a dedicated Linear team (or a dedicated label).

## AWS components and local stand-ins

| Production installation (AWS)                                                                                                      | A. `bun run local:app` (Compose services)                                                           | B. `bun run local:up` + `bun run dev`                                               |
| ---------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------- |
| Your screen (CloudFront, S3)                                                                                                       | `console`: the files of `.milo/web` and forwarding of `/api` and `/health`, `http://127.0.0.1:4311` | The development server of your screen, `http://127.0.0.1:4311`                      |
| API Lambda (`api`)                                                                                                                 | `api`: local HTTP mode of the same API. Opened only on the container loopback and not published     | Local HTTP mode of the same API, `http://127.0.0.1:4310` (the port is `MILO_PORT`)  |
| Dispatcher Lambda, the 1-minute EventBridge Scheduler schedule, the per-run Step Functions conductor and the conductor step Lambda | `worker`: the local Worker (`worker`), one process                                                  | The same local Worker, one process                                                  |
| Canonical table and bucket of the Foundation stack                                                                                 | `local-setup` (one-off)                                                                             | `local:up` runs `bun run local:setup` on the host                                   |
| Canonical store, DynamoDB                                                                                                          | `dynamodb` (DynamoDB Local, `127.0.0.1:8006`). For development and tests only                       | Same                                                                                |
| Artifact S3 bucket                                                                                                                 | `objects` (Versity S3 Gateway, `127.0.0.1:9006`)                                                    | Same                                                                                |
| Data key (Secrets Manager)                                                                                                         | `.milo/data-key` (`bun run setup`)                                                                  | Same                                                                                |
| Cognito login                                                                                                                      | The token in `.milo/admin-token`                                                                    | Same                                                                                |
| Code Runtime on AgentCore Runtime (microVM)                                                                                        | `runtime`: the development execution service `milo-agentcore:local` (`127.0.0.1:8086`)              | Same                                                                                |
| Bedrock calls signed with the Code Runtime role                                                                                    | **Real Bedrock.** Signed with a copy of your credentials (`.milo/runtime-aws.env`)                  | Same                                                                                |
| CloudWatch metrics, alarms, OTLP traces                                                                                            | Not exported. Telemetry is off unless it is a production installation                               | Same                                                                                |
| GitHub and CodeCommit repositories, tracker                                                                                        | **Real providers.** A GitHub test repository and a Linear team (optional)                           | **Real providers.** A GitHub or CodeCommit test repository and a tracker (optional) |

The execution service image is the `development` target, which adds the development assembly to the production Code Runtime image (the `runtime` target of `packages/runner/AgentCore.Dockerfile`). Model calls are made by the same Bedrock backend as in production (`server/crates/rt-gateway`). Only the supervisor process of the execution service receives the model credentials; work processes do not. The control services of method A (`local-setup`, `api`, `console`, `worker`) all run in the local control image `milo-control:local` (the `local` target of `server/Control.Dockerfile`). It puts the server's executables on the same digest-pinned `provided:al2023` base and the same git as the production control image, and does not contain Node.js.

## Prepare

You need the tools of [Running locally in development.md](development.md#running-locally) (Bun 1.4.2, the Rust release of `server/rust-toolchain.toml`, a C compiler, Git, and Docker Compose v2 that can run ARM64 Linux images). The host must be ARM64; `bun run local --app` checks this before building and stops otherwise. To use Bedrock you also need AWS CLI v2 and AWS credentials (SSO, a role session or an access key) that reach a region where the work model is available. SigV4 signing and the Linear query cursor use the time, so keep the host clock synchronized.

```sh
bun install --frozen-lockfile
bun run tools:prepare
bun run setup                       # Creates .env and .milo/. Does not overwrite existing values
bun run local:bedrock --model global.openai.gpt-6.1-sol --region <region>   # When you use Bedrock
bun run local:app                       # A. All components in containers. Writes the credentials copy
```

For method B, run `bun run local:up` (DynamoDB Local, object store, execution service) and `bun run dev` (the API, the local Worker) instead of the last line. `bun run local:bedrock --up` goes on to run `bun run local:up` when every check passes.

If you use the model provider's key, then instead of `bun run local:bedrock` set `MILO_MODEL` in `.env` and `model` in `.milo/model-secret.json` to the same value and fill in `apiKey`. On a host where AppArmor blocks bubblewrap, put `MILO_LOCAL_SANDBOX=unconfined` in `.env` ([development.md](development.md#running-locally)). For a first trial, set `MILO_DAILY_TOKEN_LIMIT` in `.env` (default 400,000,000) low as a cost ceiling.

### `bun run local:bedrock`

| Option              | Default                                                                                                        | Meaning                                                                                             |
| ------------------- | -------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------- |
| `--model <profile>` | `MILO_MODEL` in `.env` if it is an inference profile of an OpenAI model, otherwise `global.openai.gpt-6.1-sol` | The work model. Accepts only Bedrock inference profiles of OpenAI models (`<scope>.openai.<model>`) |
| `--region <region>` | `MILO_MODEL_REGION` in `.env`, or the AWS CLI's region (`aws configure get region`) when that is empty         | The region where the model is called. Written to `MILO_MODEL_REGION` only when you give it          |
| `--dry-run`         | Off                                                                                                            | Shows only the checks and what would change, and does not write `.env`                              |
| `--up`              | Off                                                                                                            | Runs `bun run local:up` (method B) when every check passes                                          |

The command checks the following. It makes only read calls to AWS and does not change host settings or AWS resources.

- Whether `.env` exists (if not, `bun run setup`), whether the directories of the tools pinned by `tools.lock.json` exist (if not, `bun run tools:prepare`), and whether Rust is the release of `server/rust-toolchain.toml`. `local:up` and `local:app` build the executables.
- Whether the Docker engine is reachable and Docker Compose v2 is present. It warns when the engine is not ARM64. The execution service image is `linux/arm64`, and Milo does not support x86 emulation for builds and verification.
- Host conditions that block the isolation check. It warns when Docker uses AppArmor but `MILO_LOCAL_SANDBOX` in `.env` is not `unconfined`, and when the Linux kernel blocks unprivileged user namespaces (`kernel.apparmor_restrict_unprivileged_userns=1`, `kernel.unprivileged_userns_clone=0`, `user.max_user_namespaces=0`), and states the remedy in [development.md](development.md#running-locally) (the kernel setting and `MILO_LOCAL_SANDBOX=unconfined`; `bun run local` then adds `compose.unconfined.yaml`). On a host that is not Linux, the kernel of the Docker VM decides, so it does not read these. The actual verdict is `bun run test:runtime` after `local:up` or `local:app`, and the readiness of the Code Runtime on your management screen.
- Whether the credentials are valid (`aws sts get-caller-identity`) and their principal.
- Whether `local:up` and `local:app` can copy the credentials (`aws configure export-credentials`) and when they expire. It does not print secret values.
- Whether the model has the form of an inference profile of an OpenAI model and is active in that region (`aws bedrock get-inference-profile`). It is the same check as the deployment command's region preflight (`scripts/cloud/deploy/checks.mjs`), and the readiness check of the execution service also uses the same API to see whether the profile is active.

If any check fails, it ends with exit code 1 without changing `.env`. Warnings do not block. When all checks pass, it changes only `MILO_MODEL_PROVIDER=bedrock-runtime`, `MILO_MODEL` and, if you gave `--region`, `MILO_MODEL_REGION` in `.env`, in place or appended at the end when absent, and shows the previous and new value of each changed key. It does not touch other settings or the secrets and tokens in `.milo/`. In Bedrock mode the key in `.milo/model-secret.json` is not used.

The command does not check the permission to call the model (`bedrock:InvokeModel`). Only an actual model call confirms it, so if the permission is missing, the model call of the first work item fails.

### Permissions the local credentials need

The execution service sends requests to `https://bedrock-runtime.<region>.amazonaws.com/openai/v1/responses` (Bedrock's Responses API) signed with SigV4 (`bedrock`), and reads the profile with `GetInferenceProfile` in its readiness check. Give the principal of the local credentials the same statements as the production Code Runtime role (`packages/infra/src/bedrock.ts`). `<model>` is the name of the profile without its scope prefix (`global.`, `us.`, `apac.` and so on).

```json
{
  "Version": "2012-10-17",
  "Statement": [
    {
      "Effect": "Allow",
      "Action": ["bedrock:InvokeModel", "bedrock:InvokeModelWithResponseStream"],
      "Resource": [
        "arn:aws:bedrock:<region>:<account>:inference-profile/<profile>",
        "arn:aws:bedrock:::foundation-model/<model>",
        "arn:aws:bedrock:<region>::foundation-model/<model>",
        "arn:aws:bedrock:<region>:<account>:project/default"
      ]
    },
    {
      "Effect": "Allow",
      "Action": "bedrock:GetInferenceProfile",
      "Resource": "arn:aws:bedrock:<region>:<account>:inference-profile/<profile>"
    }
  ]
}
```

You do not need to allow `sts:GetCallerIdentity` separately. If you use a CodeCommit test repository, you also need permission to assume the delegated role below.

### Credential expiry

`local:up` and `local:app` copy the credentials at the time you run them once to `.milo/runtime-aws.env` (mode 0600). For credentials that expire, such as SSO or a role session, `bun run local:bedrock` shows the expiry time, and after it the execution service's model calls fail. After you renew the credentials (`aws sso login` and so on), run the command of the method you were using (`bun run local:app` or `bun run local:up`) again to write a new copy. The container is recreated, so run it when no round is in progress. The API and Worker of method B do not use this copy but the AWS credentials of the shell that ran `bun run dev` (the default credential chain, such as `AWS_PROFILE`). The API and Worker of method A are given no AWS credentials.

## Configuration of method A

`bun run local:app` is `bun run local --app up -d --build --wait`. `bun run local --app` turns on the Compose profile `app` and does the following before a command that can create images (`up`, `build`, `run`, `create`).

1. It checks that the host is ARM64 and that `data-key`, `runtime-token`, `admin-token` and `model-secret.json` in `.milo/` exist as regular files. It does not read their values. If one is missing, it points you to `bun run setup` and stops.
2. It builds the commands of the execution service and the control service into `.milo/executables`, with the settings of a release except that each executable is not optimized as a whole (the profile `local` of `server/Cargo.toml`). Only what changed since the last build is compiled again.
3. It creates `.milo/web` when it is missing. Put the built files of your management screen there ([SPEC.md section 6](../SPEC.md#6-where-the-screen-goes)); the `console` service reads the directory as it is, so a new build needs no restart. While it is empty, only the API answers.
4. It computes the digest of the built executables (the SHA-256 of names, sizes and bytes in name order, first 40 digits) as the revision of this build, and puts the same value in `MILO_REVISION` of the execution service image and `MILO_RUNTIME_REVISION` of the API and Worker.

| Service         | What it does                                                                                                            | Lifetime                                  |
| --------------- | ----------------------------------------------------------------------------------------------------------------------- | ----------------------------------------- |
| `dynamodb`      | Canonical store (DynamoDB Local)                                                                                        | Long-running                              |
| `dynamodb-test` | The test suites' own DynamoDB Local, in memory; Milo does not use it                                                    | Long-running                              |
| `objects`       | Artifacts (Versity S3 Gateway). Healthy when its health path answers 200                                                | Long-running                              |
| `runtime`       | Development execution service                                                                                           | Long-running                              |
| `local-setup`   | `/opt/milo/bin/local-setup`. Creates the canonical table and the versioned bucket when missing and does not delete data | One-off; `Exited (0)` is normal           |
| `api`           | The API. Opens only on the loopback `127.0.0.1:4310` of `console`'s network namespace                                   | Long-running; healthcheck with `/health`  |
| `console`       | `local-console serve`. Publishes the port, serves `.milo/web` and forwards API paths to the API on the loopback         | Long-running                              |
| `worker`        | The local Worker. Takes the controller lease of the canonical store and runs accepted work and dispatcher passes        | Long-running; 40-second termination grace |

- **Ports.** All are published on `127.0.0.1` only. They are `MILO_CONSOLE_PORT` of the `console` service (default 4311), and `MILO_DYNAMODB_PORT` (8006), `MILO_TEST_DYNAMODB_PORT` (8007, the tests' own in-memory server), `MILO_OBJECT_PORT` (9006) and `MILO_RUNTIME_PORT` (8086), which method B and the tests use. The API's 4310 is not published. The `console` service sends `/api` and `/health` to the API with Host, Cookie and Origin unchanged, so the browser sees only one origin.
- **Networks.** They are split into `control` (dynamodb, objects, local-setup, api and console, worker) and `execution` (runtime, objects, api and console, worker). The execution service cannot reach the canonical store. Neither is an internal network, because both must reach out to GitHub, Linear and Bedrock. The API opens only on the loopback in `console`'s network namespace, but that service's `0.0.0.0:4311` is open on both networks, so the supervisor process of the execution service can reach your screen and the whole API at `console:4311`. What blocks this is the API's authentication (a session or token), not the network layout; repository commands inside the sandbox cannot reach it, because they have no network or go through a proxy that rejects private addresses.
- **Restart.** All long-running services are `restart: unless-stopped`, so they come back together after a host reboot or a Docker daemon restart. If the canonical store is not ready yet, the API and Worker connect after restarting a few times. The long-lived `console` owns the network namespace and the API joins it, so the API stays attached behind the published port even when it restarts.
- **Hardening.** The execution service's `cap_drop: ALL`, the repository's seccomp profile, `read_only`, `no-new-privileges`, tmpfs and init are unchanged. The control services also run with `cap_drop: ALL`, `no-new-privileges`, `read_only` and init, and the git workspace and `HOME` are on the `/tmp` tmpfs (2GB). The Docker socket is not passed to any service. The control services and the execution service run with the uid and gid of the user who ran `bun run local`, to read the 0600 files in `.milo/`; the store and the object store run as the users of their images.
- **Secrets.** The control services get only `.milo/data-key` (all), `.milo/runtime-token` (api, worker) and `.milo/admin-token` (api), each mounted read-only under `/run/secrets/`. If a file is missing, Docker does not create a directory and the start fails. `model-secret.json` and `runtime-aws.env` go only to the execution service. You enter the GitHub token and the Linear API key on your management screen's connections, and they are sealed in the canonical store. `env_file` is not used.
- **Settings passed from `.env`.** Only when `.env` has a value do the API and Worker receive `MILO_PROVIDER_ORIGINS`, `MILO_CONCURRENCY`, `MILO_DAILY_TOKEN_LIMIT`, `MILO_INPUT_TOKEN_PRICE`, `MILO_CACHED_INPUT_TOKEN_PRICE`, `MILO_OUTPUT_TOKEN_PRICE`, `MILO_RUNTIME_HOUR_PRICE` and `MILO_CANARY_PROJECT`; otherwise they use the code defaults. The addresses (`MILO_DYNAMODB_ENDPOINT`, `MILO_OBJECT_ENDPOINT`, `MILO_RUNTIME_URL`), `MILO_PUBLIC_URL` (fixed to the published address), `MILO_PORT`, and `MILO_ADR_WRITER_PATH` and `MILO_ONTOLOGY_WRITER_PATH` are not passed. Containers reach each other by service name (`dynamodb:8000`, `objects:9000`, `runtime:8080`), and host tools (`bun run operator`, `bun run local:setup`, `bun run server:verify`) reach the same services at the published addresses in `.env`. Only the execution service reads `MILO_MODEL` and `MILO_MODEL_PROVIDER`.
- **Data.** Both methods share the volumes `table-data` (the canonical records) and `object-data` (artifacts and the bodies of large records); back up or remove both together. Projects, connections and tokens carry over.

### Rebuilding and switching

- After you change code or renew credentials in method A, run **only `bun run local:app`, when no round is in progress**. Running it again recreates the images and containers.
- `bun run local build runtime` and `bun run local:up` recreate the execution service with the placeholder revision, and a command that recreates only some services, such as `bun run local --app build runtime`, changes only that service to a new revision. The revisions of the API and Worker and of the execution service then differ, and runs stop as not ready (safe, but stopped). Running `bun run local:app` again brings them back in line.
- `bun run test:runtime` and `bun run test:flow` build the execution service image from the working tree first and run in it. A running stack keeps the image it started with. They overwrite `.milo/executables` with only the execution service's commands, and the next `bun run local:app` fills it again.
- Switch between A and B only when no round is in progress, too. The execution service target (`local:runtime:8080` ↔ `local:127.0.0.1:8086`) and the revision change, so a run that was in progress takes the recovery path as a run of a different target. To go back to B, use `bun run local:down && bun run local:up && bun run dev`; to go to A, stop `bun run dev` and use `bun run local:app`.
- `bun run local:down` takes down the containers of both methods and keeps the data volumes. A machine that used the configuration from before the networks were split still has the unused `milo-local_default` network, so remove it once with `docker network rm milo-local_default`.

### Opening from a remote host (such as EC2)

Keep the published address at `127.0.0.1` and open it with SSH local forwarding from the machine that has the browser. The port on the browser side must also be **the same number**. As the Origin of a login request, the API accepts only `MILO_PUBLIC_URL` (`http://127.0.0.1:<MILO_CONSOLE_PORT>` in method A), `http://127.0.0.1:4311` and `http://localhost:4311`, so forwarding to a different local port makes login return 403. If you changed the port, open `127.0.0.1`, not `localhost`.

```sh
ssh -L 4311:127.0.0.1:4311 <host>   # Then open http://127.0.0.1:4311 in the browser
```

If another process is using 4311 on the host, change it with `MILO_CONSOLE_PORT=<port> bun run local:app` and forward the same number.

### Managing users and checking status

Create and disable users with `bun run operator create-user` and `disable-user` on the host. These commands write `users/<id>.token` in the data directory, but the container's `/run/secrets` is read-only. The host commands reach the same canonical store at the published address in `.env`. Inside a container, use only commands that read.

```sh
bun run local --app ps -a                                    # local-setup is Exited (0)
bun run local:logs                                           # api, worker, console (your screen) and runtime logs
bun run local --app exec api /opt/milo/bin/operator check    # Operator token record and number of users
bun run local --app exec api /opt/milo/bin/operator runtime-check
```

`operator runtime-check` calls the probe of the same execution service that the API assembles once, and prints the readiness of the execution service, Codex, the ADR writer, the ontology writer and the model configuration. If any one is not ready, the exit code is 1. It does not print the cause. The probe result is recorded, so the tool status and check time in the **Projects and baselines** area of your management screen are filled in. It does no model inference, but it does read model metadata (`GetInferenceProfile` for Bedrock, the provider's `models/<model>` for the key method).

## Connecting a test repository

Milo ships no management screen. Have your coding agent build one from [SPEC.md](../SPEC.md) and the [OpenAPI document](../contracts/http/openapi.yaml), and put the built files in `.milo/web`. Then open `http://127.0.0.1:4311`, log in with the token in `.milo/admin-token` and connect the repository in the **Projects and baselines** area. The steps after that (adopting the baseline candidate, committing `MILO.md` to the base branch, activating the profile candidate) are the same as [step 6 of installation.md](installation.md#6-build-your-management-screen-and-connect). There is no Cognito locally, so there is no step to invite users.

### GitHub

- The inputs are the provider GitHub, the API address `https://api.github.com`, the repository `owner/name`, the base branch and a token. Use a token that can access only the one test repository. The default `MILO_PROVIDER_ORIGINS` contains `https://api.github.com`.
- Milo confirms the write capability from the token's OAuth scopes (`X-OAuth-Scopes`). `repo` on a classic token (`public_repo` for a public repository) confirms it; with a token whose scopes cannot be confirmed by a lookup (fine-grained and so on), Milo creates PRs but the write capability stays unconfirmed, so it does not merge automatically ([Provider connections](operations.md#provider-connections)). Rerunning failed CI also needs Actions write permission.
- To register required external CI, register the names of checks that actually run on PRs of the test repository. If the repository has no PR checks, do not register any. If you do, the PR waits for CI until that check appears.
- After connecting, confirm read, publish, checks, review and merge under **Current source connection capabilities**.

### CodeCommit (method B only)

The API and Worker of method A have no AWS credentials, so use a CodeCommit connection only in method B.

A local installation uses the same CodeCommit adapter as production (`server/crates/codecommit`). It keeps no long-lived keys in the repository; it assumes the connection's delegated role and calls CodeCommit, CodeBuild and IAM with that session.

- **Whose credentials.** The API and Worker started by `bun run dev` call `sts:AssumeRole` with that shell's default AWS credential chain (session name `milo-source`, 15 minutes, the connection's external ID). In production, the API and control step roles do this. `.milo/runtime-aws.env` of the execution service is not used.
- **Delegated role.** Create the role in the test repository's account as in [step 4 of installation.md](installation.md#4-codecommit-delegated-role), but set the principal of the trust policy to the IAM principal of the local credentials (for a role session, the ARN of that role) instead of the `MiloFoundation` output. The local credentials must also be allowed `sts:AssumeRole` on that role. Locally there is no allowlist on Milo's side like `--source-roles`, so only the IAM trust policy and permissions decide which roles can be assumed. Keep the `OnlyMiloWorkBranches` deny statement as it is.
- **Allowed addresses.** A production installation always allows the CodeCommit and CodeBuild addresses of the operating region and the IAM address, but the `.env` that `bun run setup` creates has only the GitHub and Linear addresses. Add the addresses of the repository's region to `MILO_PROVIDER_ORIGINS` in `.env` and restart `bun run dev`.

  ```sh
  MILO_PROVIDER_ORIGINS=https://api.github.com,https://api.linear.app,https://codecommit.<region>.amazonaws.com,https://codebuild.<region>.amazonaws.com,https://iam.amazonaws.com
  ```

  Without the CodeCommit address, every call of that connection is rejected as invalid input. Without the CodeBuild address, CI lookup and rebuild stay unconfirmed; without the IAM address, reviewer confirmation does.

- In the connection, enter the regional endpoint (`https://codecommit.<region>.amazonaws.com`), the repository name, the base branch, the delegated role ARN and the external ID.
- **CI.** Required external CI for CodeCommit is the result of the registered CodeBuild project building the PR head commit. If the test repository has no [CI that builds PRs](installation.md#5-ci-that-builds-the-repositorys-prs), do not register required external CI. If you do, the PR waits for CI until that build appears.

## Connecting Linear

A tracker is optional. Without one, create requests on your management screen (next section). When you connect Linear, the Worker reads the changes to the team's issues with the API key at each polling interval of the project. It does not register webhooks or callbacks ([Provider connections](operations.md#provider-connections)).

1. **`MILO.md` and the profile first.** In `MILO.md` at the root of the base branch ([example](examples/MILO.md)), set `tracker.active_states` (for example `[Todo, In Progress]`), `tracker.terminal_states` and `tracker.required_labels: [milo]`, and write the names in `tracker.states` exactly like the Linear workflow state names. The minimum of `polling.interval_ms` is 60000. When a candidate appears under **Project profiles** within 1 minute, **activate it before connecting Linear**. The first query reads all of the team's issues from the beginning, and the default filter is "every accepted ticket", so if you connect without a filter, all of the team's open issues become subject to ticket review (model calls) ([Configuration](configuration.md#factory-definition-milomd)).
2. **Key.** Create a Linear Personal API key with Read and Write permission. If you restrict teams, include that team. Linear has no query for a key's permissions, so a read-only key also shows as confirmed, and its writes are rejected at the time of writing ([Linear adapter](configuration.md#linear)).
3. **Labels.** Create the `milo` label in the team in advance. If the key's user has no permission to manage the team's labels, create `milo-ticket-reviewed` in advance too.
4. **Connection.** In Projects and baselines, go to **Ticket and notification connections** → **Add an event connection** and enter the provider Linear, **the event API address `https://api.linear.app`** (change the form's default `https://api.github.com` yourself), the team key as the scope (for example `ENG`) and the API key as the token (without `Bearer`). The filter (strings in the title and body) is optional.
5. **Write-back.** Milo writes a status comment, status transitions, a ticket review section at the end of the description and the `milo-ticket-reviewed` label to Linear. If you do not want this, press the button that turns off **Ticket status write-back** on the connection, or set `tracker.writeBack: false` in `MILO.md`.

## From request to PR

1. **Request.** Put a Linear issue in an active state and attach the `milo` label. Write the business intent and goal in the body. Press **Read now** on the connection or wait for the next poll (the polling interval). Without a tracker, write the title and content under **New request** in the **Requests and ADR decisions** area.
2. **Ticket review.** The work model reads the repository and organizes the intent, goal and success conditions. When it passes, Linear gets a status comment, a section at the end of the description and the `milo-ticket-reviewed` label. If it needs more, edit the issue body.
3. **Decision.** Review the analysis result and confirm the decision in Requests and ADR decisions.
4. **Plan, build, evaluation.** The Code Runtime runs rounds, and a PR opens when it finishes. See the stage, checks, limits and PR in the **Runs and PRs** area. If you activated `preview` and `uiTest` in `MILO.md`, then a UI test report is attached to the evaluation and a report line appears in the PR body ([UI tests](configuration.md#ui-tests-uitest)). Use test values that are not secret-shaped (`sk-`, `ghp_` and so on) for account values, and the app must start on loopback without a network.
5. **CI wait, review, merge.** The processing mode is manual review at first, so Milo creates the PR and shows its tier but does not merge. To test through the merge, set [protections on the repository side](production.md#3-protections-on-the-repository-side) in the test repository as in production, have a classic `repo` token and registered GitHub reviewers or [Single-operator mode](operations.md#single-operator-mode), and then change the **Automation policies** area to apply. If CI fails, Milo reruns the failed job once per head and then runs a CI fix round.

The local Worker runs a tick every second, and runs dispatcher passes one after another without overlap. It rereads open PRs every 10 seconds at most, and polls the tracker at the project's polling interval (default and minimum 60 seconds).

## Troubleshooting

| Symptom                                                                                                       | Cause and action                                                                                                                                                                                                                                                                                                                        |
| ------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `worker` keeps restarting with exit code 1                                                                    | A controller lease conflict. `bun run dev` on the host (the method B Worker) is running against the same canonical store. Use only one                                                                                                                                                                                                  |
| `api` and `worker` fail to start with `milo_api_start_failed` and `Worker startup failed.`                    | The canonical store does not answer, a value in `.env` is wrong, or a file in `.milo/` cannot be read. Check `bun run local ps`, correct the value, run `bun run setup` when a file is missing, and start again                                                                                                                         |
| `operator runtime-check` prints `Runtime: false`, and your management screen shows the Code Runtime not ready | The revisions of the execution service and of the API and Worker differ (Rebuilding and switching), also after `docker compose --profile app up` run directly, which gives the API and Worker the placeholder revision. Run `bun run local:app` again. If they are the same, check the isolation conditions with `bun run test:runtime` |
| `Model configured: false`                                                                                     | For Bedrock, check `MILO_MODEL_PROVIDER` and `MILO_MODEL` in `.env` and credential expiry; for the key method, check `model` and `apiKey` in `model-secret.json`                                                                                                                                                                        |
| Login returns 403                                                                                             | The port in the browser address differs from the published port (Opening from a remote host)                                                                                                                                                                                                                                            |
| `bun run local:app` stops, saying `.milo/...` is missing                                                      | Run `bun run setup`                                                                                                                                                                                                                                                                                                                     |
| Port 4311 does not respond and `api` is `healthy`                                                             | The `console` container restarted outside Compose, and the API remained in the previous network namespace. Bind them again with `bun run local --app up -d --force-recreate api`, or with `bun run local:app` after `bun run local:down`                                                                                                |

## What is not verified locally

A run that finishes locally shows Milo's flow, the Bedrock calls and the actual interaction with the connected providers. It does not verify the following.

- The wiring of Lambda, Step Functions and EventBridge Scheduler. The local Worker takes the place of the dispatcher and conductor in one process.
- Cognito login and MFA, and the CloudFront and WAF front.
- CloudWatch metrics, alarms and OTLP traces, and the top metrics of the dashboard. Local runs export no telemetry.
- DynamoDB's permissions, throughput and latency, and point-in-time recovery. The local canonical table is on DynamoDB Local, which has the same API, conditions and transaction limits.
- The AgentCore microVM and the production Code Runtime role. The local execution service is a Docker container and is subject to the host's Docker and kernel constraints.
- CodeBuild CI. It actually runs only when the test repository has PR CI.
- The IAM roles and policies of a production installation. Local calls use your credentials and the delegated role you created.

The wiring of the first two items, and of the installation's IAM roles, alarms and buckets, is what the connection test checks before a deployment. It is the other kind of local test: this document's run checks Milo's features with your Linear, GitHub and model, and the connection test checks the connections between the AWS services without any of them.

## Connection test on an AWS emulator

`bun run test:connections` starts [AWS Emulator](https://docs.aws.amazon.com/emulator/latest/userguide/) in a container, installs the synthesized stacks into it with the installation command's own deployment steps, and uses each connection as Milo does: CloudFront to the bucket of your management screen and to the API, the schedule to the dispatcher, change events and Step Functions to the conductor step, the roles to the table, the secret and the artifact bucket, and the alarms to their topic. Milo's executables, built from your working tree, run with the environment and the role credentials of the installed functions. It takes about two minutes, needs Docker, the AWS CLI and the tools of a build, and needs no AWS credentials: it takes the machine's profiles and credentials away from every AWS call it makes, so it cannot reach an account.

It fails and names the connection when one is broken, and removes everything it started. `bun run test:connections --keep` leaves the emulator running and prints the variables that point the AWS CLI at it.

The emulator does not do everything as AWS does. The test changes its own copy of the templates for that (`scripts/connections/template.mjs`), never the ones an installation deploys, and prints each change and each skipped step with its reason. A passing test does not prove behavior on AWS: in particular it does not build the images or run a Code Runtime session.

## Installation test on an AWS emulator

`bun run test:installation` runs the commands an operator runs, `cloud:deploy`, `cloud:destroy` and `ci:deploy`, as they are against AWS Emulator, so that a release can be deployed to AWS without a change. It does what the operator does, each scenario in an emulated account of its own:

| Scenario                        | What it runs and checks                                                                                                                                                                                                                                                                                                                                                                                                                                                                        |
| ------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `first installation`            | Installs into an account without CDK environments and without shared observability, with an operator, the installation agent and two source roles; every connection works; IAM allows each role what its code calls and refuses what the contract keeps from it; the agent signs in with its authenticator code; the same command again changes nothing; a change that would replace the canonical table is refused; options are kept; a restored table is adopted and stays the canonical one |
| `update`                        | Installs the release of `--from <commit>` (`HEAD` without it) and updates it to your working tree; the earlier release could still read the records after a rollback; the address, the data and the users stay, every function serves the new release and every connection works; an alarm in ALARM stops an update                                                                                                                                                                            |
| `rollback`                      | The same update, with an alarm during it: the command reports the rollback with CloudFormation's reason, and the functions, the parameters, the outputs and the data are those of before                                                                                                                                                                                                                                                                                                       |
| `two installations and removal` | Installs two namespaces, removes one, deletes its data after the confirmation and installs it again, with an interruption that the next command continues; what is kept and what is gone is read from the account; the other installation and the shared resources stay as they are                                                                                                                                                                                                            |
| `development CI`                | Deploys the CI twice; a pushed commit and a pull request each start a build                                                                                                                                                                                                                                                                                                                                                                                                                    |

`--only "<scenario>"` runs one of them, and `MILO_REGION` chooses the operating Region. The commands run as IAM users that have exactly the permissions the installation guide lists for [deploying](installation.md#permissions-of-the-deploying-principal) and for [removal](installation.md#removal); only a first installation in an empty account, which makes the CDK environments, the release an update starts from and the development CI run with every permission. The emulator refuses an action that is missing there. Before the seven calls that it answers to anyone or that the test answers in its place, the test asks the emulator's IAM and refuses them in the same way. It takes about fifteen minutes, needs what the connection test needs, and removes everything it started. Run it before you deploy a change of the stacks or of an installation command, with `--from` the commit you deployed last, which can be `136a363` or later.

It fails and names what did not hold. Besides the changes of the connection test it prints what it stands in for: the image and zip builds, the Code Runtime's readiness answer, the inference profile, the empty template of a stack that was never created, the ten minutes CloudFormation watches the alarms for, what runs after a rollback, the executables of the earlier release, and what the emulator leaves out of two events. What only AWS can show is the same as for the connection test.
