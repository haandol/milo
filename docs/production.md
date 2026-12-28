# Bringing Milo to a production repository

This document is a checklist that gathers in one place what to check before you attach a Milo factory to a production repository where merging leads straight to a deployment. The installation commands and connection steps are in [Building a factory on AWS](installation.md), the repository check in [Turning your repository into a factory](get-started.md), and the response during operation in [Installation settings and operations](operations.md).

Milo ships no management screen. "Your management screen" in this document is the one you had built from [SPEC.md](../SPEC.md) and the [OpenAPI document](../contracts/http/openapi.yaml), and an area named in bold is the part of SPEC.md with that name. Until you have a screen, call the operation SPEC.md names there.

## 1. Installation values

Deploy a production installation with the following values given explicitly. An option you do not give keeps the value of the previous deployment.

```sh
export MILO_REGION=<operating region>
bun run cloud:deploy --operator <administrator email> \
  --alarm-email <on-call email> \
  --concurrency <a value that fits the Bedrock quota> \
  --daily-token-limit <24-hour token ceiling of the whole installation> \
  --backup-retention-days <days to keep recovery points> \
  --input-token-price <USD> --cached-input-token-price <USD> \
  --output-token-price <USD> --runtime-hour-price <USD>
```

| Value                                                   | Why it is needed                                                                                                                                                                                                                    |
| ------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `MILO_REGION`                                           | Updates must use the same Region. If the same namespace exists in another Region, the command stops.                                                                                                                                |
| `--alarm-email`                                         | Alarms arrive by email only after the SNS subscription is confirmed. Approve the confirmation email.                                                                                                                                |
| `--concurrency`                                         | The number of concurrent tasks in the whole installation. First check the working model's tokens-per-minute quota and the AgentCore concurrent session quota ([quotas](installation.md#service-quotas-to-check-before-production)). |
| `--daily-token-limit`                                   | The 24-hour token ceiling of the whole installation. Above it, no new round is assigned. Set the token ceiling per request in the profile's `limits` ([Configuration reference](configuration.md)).                                 |
| `--backup-retention-days`                               | How many days back the canonical table can be restored to any point in time of (default 35 days, the most DynamoDB keeps). The restore procedure is in [Backup and restore](operations.md#backup-and-restore).                      |
| The four unit prices                                    | Without unit prices, run cost estimates are empty. The token ceiling works regardless of unit prices.                                                                                                                               |
| `--agent disabled` (after the installation is finished) | The installation agent can perform the same installation actions as an administrator. When installation and connection are finished, turn it off or remove that user's project membership.                                          |

The cost of a first production installation has not been measured yet, so start conservatively.

- Set `--daily-token-limit` lower than the default (400,000,000), and raise it after you see the usage of a few real requests.
- Give the four unit prices. The ceiling counts tokens, not money, so for the same number of tokens the amount differs greatly with the share of cached input and output.
- Set up a separate AWS Budgets alert on the Bedrock spend of the installation account. Milo's alarms look only at the number of tokens.

## 2. Account and providers

- **Decide which account to install into.** If the target repository's product already runs in that account, we recommend installing Milo in a separate account and connecting it with a CodeCommit delegated role (external ID) in the repository's account ([delegated role](installation.md#4-codecommit-delegated-role)). In the same account, Milo shares the following with the product.
  - The working model's Bedrock tokens-per-minute and requests-per-minute quotas and the AgentCore Runtime concurrent session quota. When Milo runs at its `--concurrency`, the product's model calls can be throttled. In the same account, set `--concurrency` within the quota minus the product's usage.
  - Secret protection. The data key that opens the canonical state's secrets is a Secrets Manager value encrypted with an AWS managed key, so a principal with broad Secrets Manager and DynamoDB permissions in the account can read tracker tokens and delegation details.
  - X-Ray Transaction Search (the next item).
- **Transaction Search can change an account setting.** If the X-Ray trace destination of the operating Region is not CloudWatch Logs, the Foundation deployment changes it to CloudWatch Logs for that whole account and Region (1% indexing) and adds the log resource policy `MiloTransactionSearch`. This also changes the trace storage and billing of other systems that already use X-Ray, and removing the installation does not revert it ([CloudWatch Omni](operations.md#cloudwatch-omni)). Check with the account owner first.
- Check the deploying principal's permissions and the service quotas in [Prepare](installation.md#1-prepare). A new account can have a low Lambda concurrency limit and reject the dispatcher's reserved concurrency. In such an account, the command for a new installation stops before creating anything, so raise the quota first.
- People log in with a password and an authenticator app (TOTP). They register TOTP at the first login.
- A CodeCommit delegated role created by the installation skill has a policy that denies writes to references outside the `milo/` work branches. For a role made by hand, add the deny statement of the [policy example](installation.md#4-codecommit-delegated-role) yourself.
- For a GitHub repository, use a token of a dedicated account that can access only the target repository. Automatic merge needs the `repo` scope, so the token of a person's account exposes every private repository that person can reach.
- For the tracker, also use a dedicated user's token. If you put a person's personal API key in a Linear connection, it opens write permission on the issues of every team that person can reach.

## 3. Protections on the repository side

- **Separate PR CI from deployment CI.** Do not attach PR builds to a CI project that starts a deployment ([PR CI](installation.md#5-ci-that-builds-the-repositorys-prs)).
- **Set a minimum number of approvals in the repository's protection rule.** Milo follows the larger of the approvals the tier requires and the approvals of the protection rule. With 1 or more approvals in the protection rule, one person also looks at low-tier PRs. For the same reason, this also closes the way around tier approvals when a person merges directly on GitHub.
- **On GitHub, Milo merges only when the protection rule's required approvals are at least the tier's required approvals.** This is because only the provider's protection rule can block an approval that is withdrawn after Milo counts the approvals and before the merge takes effect. With 0 in the protection rule, Milo automatically merges only low; with 1, up to medium; with 2, up to high. If the number is too small, Milo does not merge even with enough approvals, and shows the reason in the merge reasons. The protection rule applies to every PR of the branch, so with 1, low PRs also wait for 1 approval, and with 2, low and medium PRs also wait for 2 approvals. The protection rule also counts approvals from people who are not Milo's eligible reviewers. With such an approval present, the provider may fail to block an eligible reviewer's withdrawal, so narrow the repository's approval permission to the eligible reviewers. CodeCommit does not have this condition, because the approval rule that Milo puts on each PR enforces the tier.
- **On CodeCommit, set the minimum approvals with an approval rule template.** Among a PR's approval rules, Milo reads all rules that are not its own (`milo-review-tier`), including rules from templates, as the repository's protection rule. If there is a rule it cannot read (one that is not a single `Approvers` statement), it leaves the required approvals unconfirmed and does not merge. The delegated role's PR merge permission does not distinguish target branches, so this template is the actual mechanism that also restrains merges by people. A template attaches only to PRs created after it is associated. Create it in the repository's account as follows.

  ```sh
  aws codecommit create-approval-rule-template --region "$REPO_REGION" \
    --approval-rule-template-name "$REPO-min-approval" \
    --approval-rule-template-content '{"Version":"2018-11-08","DestinationReferences":["refs/heads/main"],"Statements":[{"Type":"Approvers","NumberOfApprovalsNeeded":1}]}'
  aws codecommit associate-approval-rule-template-with-repository --region "$REPO_REGION" \
    --approval-rule-template-name "$REPO-min-approval" --repository-name "$REPO"
  ```

  Write the connected base branch in `DestinationReferences`. To narrow who can approve, add `ApprovalPoolMembers` to the statement.

- **Do not register a CI that starts a deployment as required CI.** When required CI fails on CodeCommit, Milo rebuilds the registered CodeBuild project with the PR head commit (`codebuild:StartBuild`), and the delegated role gets this permission for every registered project. If you register the deployment CI, the PR head is deployed before the merge.
- **Turn on reviewer notifications.** On CodeCommit, when Milo requests a reviewer it leaves only an approval rule and a PR comment, and no email is sent. For reviewers to be notified, add a CodeCommit notification rule (PR created and updated events) to the repository.

## 4. People and roles

- **An administrator who is not a reviewer creates the tracker connection.** The requester of a request made from a ticket is the administrator who created that tracker connection. The requester's approval is not counted (except when single-operator mode below applies), so if an administrator who is a reviewer creates the connection, that person's approval is left out of every ticket PR.
- **Have enough reviewers.** Without active tier criteria, every PR is high (2 approvals). With fewer than 2 reviewers besides the requester, a PR stops at "not enough reviewers".
- **For a repository run by one person, turn on single-operator mode explicitly.** With only one person, nobody but the requester can review, so medium and high PRs wait at "not enough reviewers" without end and only low PRs, which need no approval, are merged. When an administrator turns it on in the **Projects and baselines** area of your management screen, under "Access and connections" → "Single-operator mode" (off by default), up to 1 approval that the requester leaves on the current PR head is counted while the requester is both the only human administrator and the only active reviewer of that project. The administrator who turned it on and the time are kept on that screen and in the audit record.
  - A medium PR can be merged with that one approval. On GitHub, this holds only when the protection rule requires exactly 1 approval (section 3). A high PR and a PR whose protection rule requires 2 or more cannot be satisfied by one person's approval and keep waiting; a person merges such PRs directly in the provider. Weakening changes and the other merge conditions are unchanged.
  - Only an approval that the provider account linked as reviewer left on the current head is counted. After a new commit, the person must approve again, and if that person added a commit directly to the head, the approval is not counted because it is their own code.
  - When another active reviewer or human administrator is added, the setting stays on but does not apply, and the PR in the **Runs and PRs** area of your management screen shows the reason. The installation agent does not count as a person even when it is an administrator member.
  - GitHub does not accept a PR author's own approval. The token account with which Milo creates PRs (the dedicated account of section 2) must differ from the person's own account linked as reviewer.
  - **Risk:** self-approval is self-review. In a repository where a merge is a deployment, the explicit approval of the single operator is the only human review of every medium merge, so read the change and the tier evidence yourself before approving. If the protection rule's minimum approvals (section 3) are 2 or more, Milo merges no PR through single-operator mode.
- **Decide who confirms decisions.** An administrator confirms the decisions of ticket requests. A waiting decision is announced only in the ticket comment, so decide in advance who will confirm it.

## 5. Raise the processing mode in stages

1. Start with **manual review** (the default). Milo creates PRs, shows the tier only on your management screen and does not merge.
2. After watching for a few weeks whether the tiers match people's judgment, raise it to **display only**, which publishes the tier and its evidence on the PR.
3. Raise it to **apply** only with tier criteria activated and minimum approvals set in the protection rule. A low tier in apply mode merges with 0 approvals, so in a repository where a merge is a deployment, set the minimum approvals of section 3 first. To merge medium or high automatically on GitHub, the protection rule's required approvals must be at least those of the tier.
4. In a repository run by one person, raise it to apply, merge a few medium PRs yourself, and then turn on single-operator mode (section 4). Single-operator mode is turned on and off separately from the processing mode, and is used for merges only in apply mode. When you turn it off, the requester's approval is no longer counted from the next count on.

## 6. Limits to know before you start

| Limit                                                                                                                                                                                                                                                     | What to do                                                                                                                                                                                          |
| --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| If required CI does not build the head, a PR waits without a time limit.                                                                                                                                                                                  | Check for waiting CI in the merge reasons in the **Runs and PRs** area of your management screen, and see whether PR CI builds the PR head.                                                         |
| Evaluation probes run without the installed dependencies. A code path that uses third-party packages cannot be executed by a probe.                                                                                                                       | Such a scenario ends without execution evidence and cannot get a low tier. Have the registered checks (which use the dependencies) and required CI verify that path.                                |
| When a person changes the harness and decision documents or the factory definitions (`AGENTS.md` in any directory; everything under `.codex/`, `.agents/`, `docs/adr/` and `.milo/`; `MILO.md` and so on), the baseline waits for administrator adoption. | Meanwhile, analysis, decisions and merges stop, and the ticket comment shows the waiting reason. Adopt the new baseline candidate in the **Projects and baselines** area of your management screen. |
| A CodeCommit commit allows up to 100 files and 6 MB per file.                                                                                                                                                                                             | The analysis splits large requests. Keep generated files out of commits.                                                                                                                            |
| Canonical compatibility covers only the immediately preceding release, and a rollback to a release without tolerant reads is not protected.                                                                                                               | Right after updating to the release that first includes tolerant reads, watch the rollback trigger alarms, and if a problem occurs, deploy a fix instead of rolling back.                           |

## 7. In operation

- **Pausing**: stop assignment for the whole installation with `bun run cloud:deploy --dispatch disabled`. Work already running goes on to the end ([Pausing the whole installation](installation.md#pausing-the-whole-installation)). To pause only one project, pause that project on your management screen.
- **Responding to alarms**: see what to check first for each alarm in [First response for each alarm](operations.md#first-response-for-each-alarm).
- **Outcome needs confirmation**: when a publish, integration, CI fix or merge with an uncertain outcome is not settled by a query, an administrator checks the provider and then settles it in the **Runs and PRs** area of your management screen.
- **Restoring**: follow [Backup and restore](operations.md#backup-and-restore).

## 8. Not yet confirmed with real providers

These have already been confirmed in a test installation: that switching Cognito MFA to required does not replace the existing user pool, and the installation agent's TOTP registration; that the delegated role denies `CreateCommit`, `CreateBranch` and `MergeBranchesByFastForward` on `main` and allows writes to `milo/` branches and PR merges; and that `--dispatch disabled` stops assignment.

The following have been confirmed only with local contract tests. Check them once in a test repository before you attach a production repository.

- The TOTP registration flow of the first operator and existing users, and the installation agent's TOTP login.
- Whether the delegated role denies `DeleteBranch` on branches outside `milo/` and Git HTTPS push.
- Point-in-time recovery of the canonical table, and an adoption deployment with `--canonical-table` after restoring into a new table.
- The form of the response when Bedrock actually throttles, and the gateway's retries.
- A cross-account delegated role connection (external ID) when the repository is in another account, and reading that account's PR CI and approval rules.
