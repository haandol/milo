# Turning a CodeCommit monorepo into a Milo factory

This document is an example generalized from bringing one real production repository into Milo as a factory. The repository name has been changed to `orders`. The general procedure is in [Turning your repository into a factory](../../get-started.md); this document shows what was checked and what was decided when applying that procedure to one repository. The Regions, names and versions here are the values of this example, not Milo's defaults.

The evidence is the result of reading one `main` commit of that repository. Judgments that have not yet been run in Milo's isolated environment are marked **to be confirmed**.

## 1. Facts of the repository that affect adoption

| Item                | State of the repository                                                                                                                                                                                   | Effect on adoption                                                                                                                                                   |
| ------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Original repository | `orders` in CodeCommit `us-east-1` is the original, and a private GitHub repository is a mirror. The clone has only the `codecommit` and `github` remotes, no `origin`.                                   | The installation skill asks which remote to connect (`remote_ambiguous`). Choose `codecommit`, where PRs, CI and merges happen.                                      |
| Base branch         | `main`. People mostly commit directly to `main`, and the PR process is only in `CONTRIBUTING.md`.                                                                                                         | Milo only creates PRs and does not write to `main` directly.                                                                                                         |
| CI                  | CodeBuild `orders-ci` builds only pushes to `main` (`packages/infra/src/stacks/ci-stack.ts`). It uses ARM64 LARGE, privileged, a Playwright image and its own environment variables.                      | No CI builds PR heads, so Milo PRs keep waiting for CI. A build for PRs is needed.                                                                                   |
| Deployment          | When an `orders-ci` build succeeds, whatever the commit, `orders-deploy` deploys that commit to dev (the `VerificationSucceeded` rule in `deploy-stack.ts`).                                              | Attaching PR builds to `orders-ci`, or registering `orders-ci` as required CI, deploys PR heads to dev. Merging into `main` is also a dev deployment.                |
| buildspec           | `scripts/ci/prepare.sh` requires ARM64, root, `ORDERS_CI_DISPOSABLE=1`, `CODEBUILD_RESOLVED_SOURCE_VERSION` and that HEAD equals that commit, and starts its own Docker engine and PostgreSQL.            | In the default PR CI environment (x86_64, small, privileged off) it fails every time. It needs the same environment as `orders-ci`.                                  |
| Tools               | `.node-version` is `24` and `packageManager` is `pnpm@11.21.0`. `packages/ops` is a uv 0.9 and Python 3.13 project, and the code-agent tests use Codex CLI 0.150.1, bwrap and a builder sealed by root.   | The draft declares `tools.node: "24"`. uv and Python have no version file and are not declared. The pnpm of the Milo image is 11.25.                                 |
| Verification        | `pnpm verify` (about 7 minutes on 8 vCPU) needs Docker, PostgreSQL, `pnpm audit` (network) and the root builder. The root `lint`, `typecheck`, `build` and `test` also run `@orders/ops` (uv) through Nx. | The root scripts as they are can hardly pass as Milo checks (no network, Docker or secrets).                                                                         |
| History dependence  | `scripts/history-check.mjs` (part of the test suite) reads `refs/heads/main` and the full history.                                                                                                        | Milo's check workspace is a single commit without history, so this check cannot be a Milo check. In PR CI it can also fail on a detached HEAD (**to be confirmed**). |
| Harness             | Several `AGENTS.md` files, the ADRs of `docs/adr` (adr-writer index `.mapping.json`) and `docs/harness/*`.                                                                                                | The baseline candidate can use the existing guidance and ADRs as evidence.                                                                                           |
| Tracker             | There is no tracker for work on the repository itself (Linear appears only as a product feature).                                                                                                         | Choose a new one. This case uses Linear. CodeCommit has no issue API.                                                                                                |
| Size                | 3,008 tracked files; no file over 2 MiB, no LFS, no submodules.                                                                                                                                           | There is no problem with snapshot limits. The analysis splits requests over the CodeCommit commit limit (100 files, 6 MB).                                           |

## 2. Decisions

### 2.1 The remote to connect: `codecommit`

The GitHub mirror has neither CI nor a PR process, and deployment starts from CodeCommit `main`. Give `--remote codecommit` to every command of the installation skill. Milo's GitHub connection is not used.

### 2.2 Where to install

The repository is in `us-east-1`, so there are two options.

- **Add the project to an existing installation**: if the installation is in another Region, add `https://codecommit.us-east-1.amazonaws.com` and `https://codebuild.us-east-1.amazonaws.com` to `--provider-origins`. A list option replaces the deployed list as a whole, so also give the addresses in use now (`https://api.github.com,https://api.linear.app` and so on). The installation skill passes the deployed list with the needed addresses added.
- **Install new in `us-east-1`**: the CodeCommit and CodeBuild addresses of the operating Region are always allowed, so no address has to be added. If the same account already has an installation, give a different `--namespace`.

### 2.3 PR CI: a separate project with the same environment as `orders-ci`

Do not touch `orders-ci`. The installation skill creates the `milo-pr-orders` project and the PR trigger, and is given the values of `orders-ci` as they are for the build environment.

```sh
--ci-arch arm64 \
--ci-image mcr.microsoft.com/playwright:v1.62.1-noble \
--ci-compute large \
--ci-privileged enabled \
--ci-timeout 60 \
--ci-env ORDERS_CI_DISPOSABLE=1 --ci-env CI=true \
--ci-env PLAYWRIGHT_BROWSERS_PATH=/ms-playwright \
--ci-env CODE_AGENT_BUILDER_ROOT=/orders-builder \
--ci-env NX_DAEMON=false --ci-env NX_SKIP_REMOTE_CACHE=true \
--ci-env NX_CACHE_DIRECTORY=/tmp/orders-ci/nx-cache \
--ci-env NX_WORKSPACE_DATA_DIRECTORY=/tmp/orders-ci/nx-data
```

Differences from `orders-ci`:

- The project the skill creates has no S3 cache, so it downloads everything from scratch each time. The build takes longer than `orders-ci` (**to be confirmed**).
- There is no concurrent build limit, so several PRs build at the same time. You can set a limit in the CodeBuild console after looking at the build cost.
- The build role can only read the repository and write logs. The packages and images that `prepare.sh` downloads (apt, PyPI, npm, public ECR) need no credentials, so this should be enough (**to be confirmed**).
- A PR build starts from the PR head commit, so there may be no local `main` branch. `history-check` then fails. Check it in the build of the first Milo PR and, if it fails, fix `prepare.sh` in the repository so that it fetches `main` (**to be confirmed**).

The required external CI is `milo-pr-orders`. The skill registers it.

### 2.4 Processing mode: start with manual review

Merging into `main` is a dev deployment. At first, Milo only creates PRs in manual review mode and does not merge. A person merges in CodeCommit. In apply mode, a low-tier PR is merged with 0 approvals and deployed to dev, so change the mode only after creating tier criteria and checking the effect on deployment.

The number of reviewers also determines the mode. Without active tier criteria, every PR is high (2 approvals besides the requester). With only one person committing, as in this repository, PRs in display only and apply modes stop at "not enough reviewers", so run in manual review mode until there is one more reviewer. In manual review mode, a person merges directly in CodeCommit, so it works regardless of the number of reviewers. To set minimum approvals, use a CodeCommit approval rule template ([production repository checklist](../../production.md#3-protections-on-the-repository-side)).

### 2.5 Milo checks: put offline check scripts in place first

The installation skill's draft finds check candidates by the script names in `package.json`. Run on this repository now, it gives 12 candidates: `build`, `test`, `lint`, `typecheck`, `format`, `verify`, `verify:full`, `test:tenant-browser`, `test:tenant-browser:built`, `test:evaluation-contracts`, `test:tenant-disposal-runtime` and `test:tenant-disposal-runtime:built`. `test:database` (Docker) and `format:fix` (changes files) are left out. The baseline runs each candidate in the isolated environment and registers only those that pass. These judgments come from reading the code.

- Candidate expected to pass: `format` (it only runs the Prettier check)
- Candidates expected to fail:
  - `lint`, `typecheck`, `build`: `@orders/ops` requires uv and Python 3.13.
  - `test`, `verify`, `verify:full`: they need Docker, PostgreSQL, a network, the root builder and history.
  - `test:tenant-*`: they need Docker and PostgreSQL.

Left like this, there would be almost no registered checks and Milo PRs would come out with weak evidence. So before running the installation skill, put check scripts that run without a network or Docker in the repository. The draft finds scripts named `check:*` as candidates. Below is a proposal; the baseline result decides whether they actually pass (**to be confirmed**).

```json
{
  "scripts": {
    "check:lint": "NX_DAEMON=false NX_TUI=false nx run-many -t lint --exclude=@orders/ops",
    "check:typecheck": "NX_DAEMON=false NX_TUI=false nx run-many -t typecheck --exclude=@orders/ops",
    "check:unit": "NX_DAEMON=false NX_TUI=false nx run-many -t test --exclude=@orders/ops,@orders/api,@orders/code-agent",
    "check:scripts": "node --test scripts/ci/ci.test.mjs scripts/ci/dependency-setup.test.mjs scripts/job-schedule.test.mjs scripts/test-workspace.test.mjs"
  }
}
```

- This change also becomes a dev deployment when it goes into `main`. Submit it as a PR, as usual.
- The required external CI (`milo-pr-orders`, the whole `pnpm verify`) covers the verification of `@orders/ops`, `@orders/api` and `@orders/code-agent`. Milo checks are a fast first signal, and a merge requires both.
- To run `@orders/ops` in Milo checks too, declare `uv` and `python` (`"3.13"`) in the definition's `tools` and add `uv sync --frozen --directory packages/ops` to `after_create`. The draft finds this lockfile and shows it, with its install command, as a "candidate left out of the draft". The draft itself cannot be edited, so after the initialization PR is merged, edit `MILO.md` and activate it as a profile candidate.

**Declare the kinds of checks by hand.** The draft writes a check's `kind` only when the whole script body starts with a single tool (`tsc` or `vue-tsc`; `eslint`, `oxlint` or `biome lint`; `vitest`, `jest`, `mocha` or `node --test`). In the proposal above, only `check:scripts` becomes `test`, and `check:lint`, `check:typecheck` and `check:unit`, which run through `nx run-many`, have no kind (read as `other`). The project then counts as having declared kinds and is judged to lack a static check, so the verification evidence perspective of every Milo PR cannot be low. Conversely, if no check has a kind, the verification strength is only shown, and that perspective can be low even when `format` is the only registered check. So after the initialization PR is merged, write `kind: lint` for `check:lint`, `kind: type` for `check:typecheck` and `kind: test` for `check:unit` and `check:scripts` in the `checks` of `MILO.md`, and activate it as a profile candidate ([Configuration reference](../../configuration.md)).

### 2.6 Time of the dependency installation hook

The draft's `after_create` is `pnpm install --frozen-lockfile`. From an empty store, this repository's installation took 64 seconds even without a proxy ([measurements](#appendix-measurements)). It does not finish within Symphony's default of 60 seconds. So for a draft with a dependency installation hook, the installation skill sets `hooks.timeout_ms` to the maximum of its range, `600000` (10 minutes). The same time limit also applies to the mise installation of Node.js 24 declared in `tools`.

Because `packageManager` is `pnpm@11.21.0`, pnpm 11 downloaded and used that version in the measurement too (`Done in 1m using pnpm v11.21.0`). The hook has a network and can download it. But whether the check step, which has no network, finds the downloaded version again has not been confirmed in the Milo image (**to be confirmed**). If it does not, the baseline excludes every check that runs with pnpm, and that failure appears in the exclusion reasons. In that case, the simplest way is to set the repository's `packageManager` to the pnpm version of the Milo image.

### 2.7 Tracker: Linear

Choose one Linear team for work on this repository and create the `milo` label. Give the installation skill `--tracker linear --tracker-scope <team key> --tracker-token-env <variable name>`. The draft fills in `active_states` and `terminal_states` with that team's real states.

## 3. Steps

1. **Prepare the repository (one PR)**: add the `check:*` scripts of 2.5. If you write the commands in one line of the verification guidance in `AGENTS.md`, the draft marks them as harness evidence.
2. **Install the Milo plugin**: in the repository clone, install the Milo plugin in Claude Code or Codex ([Installing with an agent](../../installation.md#installing-with-an-agent)).
3. **Run the installation skill**: run `/milo:setup` and answer the values it asks for.
   - Remote: `codecommit`
   - Region and namespace: 2.2
   - Operator email
   - Tracker: 2.7
   - PR CI environment: 2.3
4. **Confirm the list of external changes**: check that the list the skill shows has the following.
   - Installation or update
   - The delegated role `milo-source-orders`
   - The `milo-pr-orders` project (arm64, large, privileged), the build and start roles, the EventBridge rule
   - The Milo project and connections
   - The pre-push hook

   If `orders-ci` or `orders-deploy` is in the list, do not confirm.

5. **Check the baseline result**: look at which checks passed or were excluded, and why. If an exclusion reason differs from what 2.5 and 2.6 expect, fix that reason first.
6. **Merge the initialization PR**: a person merges the manual review initialization PR in CodeCommit. A dev deployment happens with it.
7. **Run the skill again**: after the merge, run the skill again to adopt the baseline and activate the profile of the merged definition.
8. **Reviewers and members**: decide the reviewers (IAM users or Identity Center sessions of the same account) and members on your management screen.
9. **First ticket**: write one small change as a Linear ticket. Write the intent and the goal in the body and add the `milo` label. On the first Milo PR, check that `milo-pr-orders` builds the PR head and that `history-check` passes.

## 4. Remaining risks

- PR CI is slower than `orders-ci` and several can run at once (no cache, no limit).
- The whole `pnpm verify` is required CI, so every PR starts Docker and PostgreSQL. Milo rebuilds a failed head once.
- Milo checks have no `@orders/api` or `@orders/code-agent` tests, so regressions there show only in required CI. If the same failure repeats, a CI fix round opens ([PR landing](../../operations.md#pr-landing-apply-mode)).
- Checks that depend on history or the `main` branch cannot be moved to Milo checks.

## Appendix: measurements

Method: on the EC2 instance (ARM64) where this document was written, a new clone of that commit was made in `/tmp`, and `pnpm install --frozen-lockfile` was run once with an empty pnpm store and cache. It did not go through Milo's filtering proxy and isolation, so it can take longer inside Milo.

| Item                                  | Result                                                                     |
| ------------------------------------- | -------------------------------------------------------------------------- |
| Installation time from an empty store | 64 seconds (exit code 0). Some npm registry requests took 11 to 15 seconds |
| pnpm used                             | v11.21.0 (downloaded because of `packageManager`)                          |
| Install scripts                       | esbuild, nx and protobufjs postinstall, `nuxt prepare` of `packages/web`   |
