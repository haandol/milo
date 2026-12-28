---
name: setup
description: Set the current repository up as a Milo software factory in the operator's AWS account — install or update Milo from this plugin's commit, prepare CodeCommit delegation and pull request CI or GitHub required checks, draft MILO.md from repository evidence, connect the project and tracker as Milo's installation agent, and hand the verified definition over as a reviewed initialization PR. Use when the operator asks to install, set up, onboard or connect Milo for this repository, or to finish the setup after the initialization PR was merged.
---

# Set this repository up as a Milo factory

You act for the operator in their own session, with their AWS credentials, in the target repository. Milo
verifies everything that matters itself; your job is to make the external changes the operator confirms, in
order, and to report honestly what happened and what is left to people.

## Rules that never bend

- Show the plan of external changes and get the operator's explicit confirmation in this session before any
  `--apply`. Apply only with the digest of the plan you showed (`--confirmed <digest>`). If the operator declines,
  change nothing.
- Never delete a resource, never roll anything back, never write the repository's default branch, never merge
  the initialization PR (a person merges it at the provider), and never change a connection's judged
  capabilities. The one exception to the default branch rule is `first-commit`: a repository without any
  commit gets one first commit holding only `README.md`, after the operator confirms it.
- Never print, echo, write or pass on the command line a secret: tracker and GitHub tokens, the external ID, the
  agent password, its TOTP secret or code, or any token. Ask the operator only for the **names** of environment variables that hold their
  tokens; the helper reads the values itself.
- Business decisions stay with people: request decisions, code work, the ontology, automation policies, the
  review mode, reviewers and review tiers. Do not attempt them.
- When a step fails, stop: run no later step. Report what was changed, the failure category and the remaining
  work from `report`. A rerun starts again from preflight and reuses what exists.

## The helper

Run every step with [Bun](https://bun.sh) 1.4.2 or later from the plugin directory, which is two levels above this
file (`${CLAUDE_PLUGIN_ROOT}` in Claude Code). Keep both flags: without them Bun loads the target repository's
`.env` and runs what its `bunfig.toml` names. When Bun is missing, tell the operator and install nothing yourself:

```bash
bun --no-env-file --config=/dev/null "<plugin root>/scripts/milo-setup.mjs" <command> [options]
```

Each command prints one JSON result: `plan` (`changes`, `digest`, or `blocked`), `changed`, `reused`,
`remaining`, `failure` (a category and a message, never provider text) and `result`. A command exits non-zero
when it failed. Pass the same repository options to every command (`--repo` defaults to the current directory,
`--remote` to `origin` or else the clone's only GitHub or CodeCommit remote, `--region` to `MILO_REGION` or the
AWS CLI region, `--namespace` to `milo`).

## What to ask the operator first

Ask once, together, and reuse the answers on every command:

1. The operating region (`--region`), if not already chosen, and the installation's namespace (`--namespace`)
   when the account holds more than one Milo installation or should get another one (default `milo`).
2. Their email (`--operator`): the first operator of a new installation and the person the skill makes the
   project's administrator once they have signed in. Optionally an alarm email (`--alarm-email`).
3. For a GitHub repository: the environment variable that holds a GitHub token for Milo's source connection
   (`--source-token-env`).
4. The tracker, if any: `--tracker linear|jira|github`, its scope (`--tracker-scope`: a Linear team key, a Jira
   project key, or `owner/name`), for Jira the site (`--tracker-origin https://<site>`) and the variable holding
   the account email (`--tracker-user-env`), and the variable holding the token (`--tracker-token-env`).
   Optionally the label tickets must carry (`--label`, default `milo`; it must exist in the tracker).
5. Whether a person already connected this repository to Milo. If so, stop: the skill does not
   create a second project.
6. For a CodeCommit repository whose pull requests nothing builds yet, the build environment its buildspec
   needs (see [Pull request CI environment](#pull-request-ci-environment)).

## Steps

1. **Preflight.** `preflight` (starts a new session). Show the tools, AWS account and region, the repository's
   provider and default branch, whether `MILO.md` and a buildspec exist, and the installation found. Resolve
   missing tools before going on. If preflight fails with `remote_ambiguous`, the clone has no `origin` and
   mirrors the repository to several providers: show `details.remotes` and ask which one is the repository of
   record, where pull requests, CI and merges happen; pass it as `--remote` on every command. Never pick one
   yourself. If preflight fails with `repository_empty`, the repository has no commit
   yet: ask for the base branch (default `main`), run `first-commit --plan [--branch <name>]`, show its one
   change (a first commit holding only `README.md`), and only after the operator confirms run
   `first-commit --apply --confirmed <digest>` with the same options. For GitHub it needs `--source-token-env`.
   Then run preflight again. `repository_not_empty` means the repository has a commit: never write it.
2. **Plan.** Run, in this order, `install --plan`, `pr-ci --plan`, `source-role --plan` (CodeCommit only),
   `draft`, `hook --plan`, and `milo setup --plan`. Show one combined list of every external change (with each command's
   digest), the draft with each item's evidence and every candidate it left out with the reason. If
   `install` is blocked by `installation_commit_differs`, show both commits and ask whether to update; only if
   the operator agrees, plan again with `--allow-update`.
3. **Confirm.** Ask the operator to confirm the whole list. No confirmation, no change.
4. **Apply** only the confirmed plans, each with its own digest, in order:
   `install --apply --confirmed <d1>`, then `install --wait` until it is no longer running (it takes many
   minutes; call it again while `wait_install` remains), then `pr-ci --apply --confirmed <d2>`,
   `source-role --apply --confirmed <d3>`, `milo setup --apply --confirmed <d4>`, `hook --apply --confirmed <d5>`. If an apply answers
   `plan_changed`, the world moved since the plan: plan that step again and ask again.
5. **Wait for the baseline.** `milo wait` until `wait_baseline` is no longer remaining. Milo verifies the draft
   in its own isolation; a failed, timed-out or limit-stopped baseline ends the session (report it).
6. **Show the verification.** From the result, show every check as passed or excluded with its reason
   (tool missing, network or external service needed, failed, timed out), the preparation steps and the
   unconfirmed capabilities.
7. **Publish.** `milo publish --plan`, show it with the verification again, get confirmation, then
   `milo publish --apply --confirmed <d>`. This opens the manual-review initialization PR (or adopts a
   candidate that changes nothing).
8. **Report.** `report`, and present its changes, remaining work and installation address. Make clear that a
   person merges the initialization PR and that the skill must be run again after the merge. Say also that
   Milo ships no management screen: people judge on one their agent builds from `SPEC.md` and
   `contracts/http/openapi.yaml` of the Milo repository, and until then that work waits.
9. **After the merge** (a rerun): preflight, then the plans of step 2 (they should change nothing), then
   `milo finish --plan`; show it with the verification, confirm, `milo finish --apply --confirmed <d>`. It
   makes the operator an administrator if they have signed in, adopts the baseline, and activates exactly the
   profile candidate Milo made from the merged `MILO.md`. Then `report`.

## Pull request CI environment

When `pr-ci --plan` would create the CodeBuild project, it builds the repository's buildspec on the
environment given with these options (unset on the first run: x86_64, the Amazon Linux standard image, small,
not privileged, no variables, CodeBuild's default timeout):

- `--ci-arch x86_64|arm64`, `--ci-image <public image>` (the default image follows the architecture),
  `--ci-compute small|medium|large|xlarge|2xlarge`, `--ci-privileged enabled|disabled` (Docker in the build),
  `--ci-env NAME=VALUE` (repeat it; a given list replaces the whole list), `--ci-timeout <minutes>`.

Read what the buildspec and the scripts it calls require (an architecture check, Docker, variables they test,
how long they run). If another CodeBuild project already builds this repository, for example on pushes to the
default branch, read its environment (`aws codebuild batch-get-projects`) as evidence and propose the same
values; show them and let the operator decide. Never attach pull request builds to that project or change it:
its success may start a deployment. Variables are plain text in the project; never pass a secret, and the
helper refuses values shaped like one. A private ECR image is refused. On a rerun the options change only the
project the skill created, and unset options keep its current values.

## Checking definitions before a push

`hook` installs a pre-push hook in this clone's git directory only (no tracked file, no git setting). It refuses
a push whose `MILO.md` or `.milo/factory/MILO.md`, changed in commits the remote does not have, is not a valid
factory definition, with the parser Milo observes it with. When the clone already has another pre-push hook or
a `core.hooksPath`, it installs nothing and says so in `remaining`; relay it. Whenever you change either
definition, check it before committing or pushing, without any credential:

```bash
bun --no-env-file --config=/dev/null "<plugin root>/scripts/definitions/check.mjs" check            # the working tree's files
bun --no-env-file --config=/dev/null "<plugin root>/scripts/definitions/check.mjs" check --commit HEAD
```

It exits 1 when a file is invalid and prints each file's problems and the keys Milo ignores or adjusts. Whether
a valid definition applies at once or becomes a profile candidate, and problems that depend on the project, are
decided by Milo when it reads the merged file.

## Reading the results

- `blocked` plans cannot be applied; their category says why (`installation_commit_differs`,
  `project_owned_by_person`, `source_role_mismatch`, `baseline_verification_failed`,
  `repository_not_empty`, `source_token_missing`, …).
- `remaining` items are the work left to people or to a rerun; relay them as they are.
- `milo_source_unresolved` or `milo_source_mismatch` from `install`: the helper found no clean Milo checkout
  whose `plugins/milo` is exactly this plugin. Ask the operator for one at the plugin's commit (for example the
  marketplace clone) and pass it with `--milo-source <path>`; never install another commit instead.
- Without a buildspec a CodeCommit project has no required CI and stays in manual review; a GitHub repository
  without checks on recent pull requests gets no required CI. Say so.
- `ci_environment_not_changed`: pull requests are already built by a project the skill did not create, so the
  `--ci-*` options were not applied. Relay it; that project's owner changes it.
- Draft `leftOut` items of kind `hook` that name a lockfile below the root: the draft installs only the root's
  dependencies. Show each with its suggested install. The draft Milo verifies is not edited by hand; a check
  that needs it is excluded by the baseline, and the operator adds the install to `MILO.md` after the
  initialization PR is merged (a profile candidate an administrator activates), or commits their own `MILO.md`
  before the skill runs, which the baseline then verifies as it is.
