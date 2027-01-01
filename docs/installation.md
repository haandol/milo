# Building a factory on AWS

This guide covers the steps to install Milo in one AWS account and connect a repository and a tracker, until the first ticket becomes a PR. The same steps apply to an account that other systems already use. The detailed contract of each step is in the linked documents. To bring in a repository that is already in production, first check its remotes, PR CI, link to deployment and offline checks with [Turning your repository into a factory](get-started.md).

## Installing with an agent

You can hand steps 3 to 6 to a coding agent in the target repository. This repository is a plugin marketplace where Claude Code and Codex use the same installation skill ([contract](adr/projects/onboarding/0001-onboarding.md)). The operator's machine and credentials of step 1 are still needed.

```text
# Claude Code
/plugin marketplace add haandol/milo
/plugin install milo@milo

# Codex
codex plugin marketplace add haandol/milo
codex plugin add milo@milo
```

You can also give the path of a Milo clone instead of `haandol/milo`. If you keep Milo in a subdirectory of a monorepo with other projects, give that subdirectory as the marketplace (for example `/plugin marketplace add ~/git/monorepo/milo`). The installation skill walks up from the plugin and uses the directory that contains `plugins/milo` as the Milo checkout. It builds the installation only from that directory's files, so it also checks only that directory for uncommitted changes. Uncommitted changes in other projects of the same repository do not block an installation or update, and a commit that changed only other projects is read as the same release with nothing to rebuild. The same holds when you run `bun run cloud:deploy` directly.

In the target repository, ask the agent to prepare this repository as a Milo factory, or run the installation skill (`/milo:setup` in Claude Code).

- Repository: it connects the clone's `origin` remote. Without `origin`, it uses the only remote that points to GitHub or CodeCommit; for a clone mirrored to several providers, it asks the operator which remote is the one where PRs, CI and merges happen (`--remote`).
- What it asks: the operating Region; the operator's email (the first operator of a new installation and the project administrator); the names of the environment variables that hold the GitHub token and the tracker token; the tracker and its scope (Linear team key, Jira project key and site, GitHub `owner/name`); the label to require on tickets (default `milo`, which must exist in the tracker); and whether a person has already connected this repository to Milo. Do not put token values in the conversation.
- What it does: it first shows the list of external changes (installation or update, delegated role, PR CI trigger, Milo project and connections, draft, baseline) and makes only the ones you confirm. It installs only from the Milo commit the plugin belongs to; if an installation of another commit exists, it shows both commits and updates only after confirmation. To `--source-roles` and `--provider-origins` it passes the full list: the deployed list plus the values needed. For a CodeCommit repository it creates the delegated role of step 4 and, when there is a buildspec, the PR head build project and EventBridge trigger of step 5, and reuses them if they already exist. For a GitHub repository it registers as required external CI the check names that were reported as completed (including skipped) on all recent PRs that have checks and that actually ran on at least one of those PRs. Like GitHub's protection rules, Milo treats checks skipped as unrelated to the change (`skipped`) and neutral checks (`neutral`) as passed. From the evidence on the base branch it creates a `MILO.md` draft (language tools, a dependency installation hook, check candidates, the tracker's real states and labels) and hands it over as the [installation agent](#installation-agent). It shows which checks the baseline passed or excluded in the isolated environment and, after confirmation, opens the initialization PR under manual review.
- Definition check before a push: after confirmation, it puts a pre-push hook and the plugin's checker only in this clone's git directory. A push that changes `MILO.md` or `.milo/factory/MILO.md` in commits the remote does not have is rejected if the definition at its tip commit is invalid. If there is another pre-push hook or a `core.hooksPath`, it does not install the hook and reports it as remaining work. Without the hook, `bun --no-env-file --config=/dev/null <plugin>/scripts/definitions/check.mjs check` also checks both files of the working tree without credentials.
- Empty repository: for a repository without a single commit, it shows a change that creates a first commit holding only `README.md` (`# <repository name>`) on the base branch (default `main`, changed with `--branch`), and makes it only after confirmation. For CodeCommit it uses `codecommit:PutFile` with the operator's AWS credentials, and for GitHub the contents API with the token from the GitHub token variable. It does not make this change in a repository that has any commit.
- What it does not do: delete or revert resources, write to the base branch beyond the first commit of an empty repository, merge the initialization PR, print secrets, or make people's decisions such as request decisions, reviewers, policies and the processing mode. If one step fails, it does not run the later steps, and reports the changes already made, the failure category and the remaining work.
- Afterwards: a person merges the initialization PR in the provider and runs the skill again. The skill adopts the baseline and activates only the profile candidate made from the merged `MILO.md`; if the operator has signed in to Milo once, it makes that person a project administrator. The final report lists what was changed, what is left for people and the installation address.

## 1. Prepare

- Operator's machine: [Bun](https://bun.sh) 1.4.2 or later in version 1, Git, AWS CLI v2. Node.js is not needed. Docker is not needed because an ARM64 CodeBuild in the installation account builds the images.
- Credentials: a principal in the installation account that has the [permissions of the deploying principal](#permissions-of-the-deploying-principal).
- Operating Region: choose a Region where AgentCore Runtime V2 and the working model (`MILO_MODEL`, default `global.openai.gpt-6.1-sol`) are available with `MILO_REGION` (default `ap-northeast-1`). If the repository is in CodeCommit, the repository's own Region is simplest, because the CodeCommit and CodeBuild addresses of the operating Region are always allowed. Give the same `MILO_REGION` as at installation for updates and removal ([Updating](#updating)). The installation skill picks the Region from `--region`, then `MILO_REGION`, then the AWS CLI default Region, and passes that value to the command as `MILO_REGION`. But `bun run cloud:deploy` and `bun run cloud:destroy` run directly use `ap-northeast-1` when `MILO_REGION` is missing, whatever the AWS CLI settings are. So when you directly update an installation made by the skill, also give its Region as `MILO_REGION`.
- Working model: choose one that the image's pinned Codex bundles (`codex debug models --bundled` lists them by the part after `.openai.`). Code Runtime then gives Codex that model's own instructions and patch tool, with one agent and a context window of at most 272,000 tokens. Another OpenAI model also runs, but with Codex's generic metadata and without the patch tool. Every run uses this one model and its stage decides the reasoning effort (medium or high), so the model must support both.
- Target repository: harness guidance such as `AGENTS.md`, and development checks that pass without a network or Docker. The checks run in Milo's runtime image (Node.js and pnpm for the repository's own commands, Bun, Git, Chromium, Codex CLI, mise) ([Installation settings and operations](operations.md#settings-and-authentication)).

### Permissions of the deploying principal

These are the permissions the principal that runs `bun run cloud:deploy` needs. They are the calls that the command and the CDK CLI actually make.

- CDK bootstrap: if the operating Region or `us-east-1` has no `CDKToolkit` stack, or only one whose creation failed, the command runs `cdk bootstrap`. This needs permission to create the bootstrap stack (a CloudFormation stack, IAM roles and policies, an S3 bucket, an ECR repository, an SSM parameter).
- CDK deployment: `cdk deploy` assumes the bootstrap roles (`cdk-<qualifier>-deploy-role-…`, `cdk-<qualifier>-file-publishing-role-…`; default qualifier `hnb659fds`) with `sts:AssumeRole` to create change sets and upload assets. CloudFormation creates the stack resources, including the installation's IAM roles, with the bootstrap's execution role. If the principal cannot assume the bootstrap roles, CDK proceeds with the principal's own credentials, which then need correspondingly broad permissions.
- AWS APIs that the command calls directly with the principal's credentials:

| Service                      | Actions                                                                                                        | Target and use                                                                                                                                                                                                                                                                                                                                  |
| ---------------------------- | -------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| STS                          | `sts:GetCallerIdentity`                                                                                        | Identifying the installation account                                                                                                                                                                                                                                                                                                            |
| DynamoDB, AgentCore, Bedrock | `dynamodb:ListTables`, `bedrock-agentcore:ListAgentRuntimes`, `bedrock:GetInferenceProfile`                    | Checking the operating Region. A denied call counts as a service that could not be confirmed, and the command stops without creating anything.                                                                                                                                                                                                  |
| Lambda                       | `lambda:GetAccountSettings`                                                                                    | Only for a new installation: checking that there is room for the dispatcher's reserved concurrency of 1. On a denied call or too little room, the command stops without creating anything.                                                                                                                                                      |
| CloudFormation               | `cloudformation:DescribeStacks`, `GetTemplate`, `DescribeChangeSet`, `ExecuteChangeSet`, `DescribeStackEvents` | The namespace's Foundation and Platform (operating Region) and Edge (`us-east-1`) stacks, and `CDKToolkit`. If a change set cannot be read, the command stops without executing it. The events are read only when a rollback ended between two reads of the stack; if they cannot be read then, it is reported without CloudFormation's reason. |
| DynamoDB (adoption)          | `dynamodb:DescribeTable`, `dynamodb:DescribeContinuousBackups`                                                 | Checking the account, Region, status, keys, deletion protection and point-in-time recovery of the table to adopt with `--canonical-table`. Called only when this option is given.                                                                                                                                                               |
| CloudWatch                   | `cloudwatch:DescribeAlarms`                                                                                    | Platform's rollback trigger alarms                                                                                                                                                                                                                                                                                                              |
| S3                           | `s3:ListBucket`, `s3:PutObject`, `s3:DeleteObject`, `s3:GetObject`                                             | The Foundation output `BuildSourceBucket`. The command syncs the build input to `releases/<commit>/` and reads the SHA-256 of the Lambda zips with `head-object`.                                                                                                                                                                               |
| ECR                          | `ecr:DescribeImages`                                                                                           | The installation's image repositories `<namespace>/worker` and `<namespace>/runtime`. The command reads which images are already published for the commit and builds only the others.                                                                                                                                                           |
| CodeBuild                    | `codebuild:StartBuild`, `codebuild:BatchGetBuilds`                                                             | Image and zip builds of the Foundation output `ImageBuilderProject`                                                                                                                                                                                                                                                                             |
| AgentCore Runtime            | `bedrock-agentcore:InvokeAgentRuntime`                                                                         | The readiness check of Code Runtime (Platform output `CodeRuntimeArn`)                                                                                                                                                                                                                                                                          |

The command does not call SSM directly. The `aws ssm get-parameter --with-decryption` of step 3, which reads the first operator's temporary password, needs `ssm:GetParameter` on that parameter. The permissions for removal are in [Removal](#removal).

### Service quotas to check before production

The command does not check or raise service quotas. Before production, check the values of the operating Region in the Service Quotas console or with `aws service-quotas list-service-quotas --service-code <service code> --region <operating region>`, and request an increase if they are too low.

- AWS Lambda concurrency (`Concurrent executions`): the dispatcher uses a reserved concurrency of 1 so that only one pass runs at a time. Lambda rejects a reservation that would take the account's unreserved concurrency below its minimum, so in a new account with a low concurrency limit (for example 10) this reservation can be rejected and the Platform deployment can fail. Check `AccountLimit.ConcurrentExecutions` and `UnreservedConcurrentExecutions` of `aws lambda get-account-settings --region <operating region>`. For a new installation, the command reads these values before creating anything; if the concurrency left after the reservation is below Lambda's minimum (100, or the whole limit when the limit is lower than that), it tells you to raise the quota and stops. The API and conductor step functions share the unreserved rest with the other functions of the account.
- Tokens-per-minute and requests-per-minute quotas of the Amazon Bedrock working model: find them by the name of the working model (inference profile) under Amazon Bedrock in Service Quotas. Code Runtime calls the model in every run, so the call volume with `--concurrency` runs at once must fit in the quota. Bedrock rejects calls over it.
- Amazon Bedrock AgentCore Runtime concurrent sessions: `--concurrency` (`Concurrency`) is both the installation-wide concurrent work the dispatcher accepts and the number of Runtime sessions that carry it. The quota must be larger than this value plus the other AgentCore usage of the same account and Region. The readiness check of each deployment also uses one session.

### Log retention

The installation's Lambda log groups (`/aws/lambda/<namespace>-management-api`, `-dispatcher`, `-conductor-step`) and the Code Runtime log group are retained for 30 days (one month) (`LOG_RETENTION` in `packages/infra/src/compute.ts`). Logs of the image builder also stay in an installation-owned log group retained for 30 days. Logs that an earlier release left in groups without retention, which CodeBuild and Lambda created themselves (such as `/aws/codebuild/<namespace>-image-builder`), are still there; delete them yourself if you do not need them. The image repositories (`<namespace>/worker`, `<namespace>/runtime`) keep only the 20 most recently pushed images. The deployed image and the image a rollback returns to are among them, and when you redeploy an earlier commit whose image has expired, the command builds that image again. The `run.cost` lines of [Run cost estimates](operations.md#run-cost-estimates) are also in these Lambda logs, so a Logs Insights cost query reaches back only 30 days. To keep costs longer, save the query results elsewhere within that time.

## 2. Installation values

The operating Region and the model come from the environment variables of step 1, and the other installation-specific values from options of `bun run cloud:deploy`. Without `MILO_MODEL`, an update keeps the model that the deployed Code Runtime uses; only a first installation uses the default model. The command prints the model it will use, and when `MILO_MODEL` differs from the deployed model it prints both models before deploying. An option you do not give keeps the value of the previous deployment, and on a first installation uses the default. Giving a list value replaces the whole deployed list. So when you add Jira to `--provider-origins`, also write the GitHub and Linear addresses you will keep using.

| Option                                   | Default                                         | When to use it                                                                                                                                                                                                                                                                                                        |
| ---------------------------------------- | ----------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `--namespace <name>`                     | `milo`                                          | To have several installations in one account ([Multiple installations](#multiple-installations)). Give the installation's name for updates and removal too.                                                                                                                                                           |
| `--operator <email>`                     | None                                            | First installation. Creates the first operator.                                                                                                                                                                                                                                                                       |
| `--alarm-email <email>`                  | None                                            | To receive operational alarms by email. Confirm the subscription in the SNS confirmation email.                                                                                                                                                                                                                       |
| `--source-roles <role ARN,...>`          | None (no role can be assumed)                   | The full list of delegated roles for CodeCommit connections ([step 4](#4-codecommit-delegated-role)).                                                                                                                                                                                                                 |
| `--provider-origins <https address,...>` | `https://api.github.com,https://api.linear.app` | Jira sites, CloudWatch alarm connections (`https://monitoring.<region>.amazonaws.com`), CodeCommit and CodeBuild addresses outside the operating Region.                                                                                                                                                              |
| `--concurrency <1-50>`                   | 10                                              | The number of concurrent runs in the whole installation.                                                                                                                                                                                                                                                              |
| `--daily-token-limit <integer>`          | 400,000,000                                     | The token ceiling of the whole installation over the last 24 hours (1 to 1,000,000,000,000). When it is reached, no new work is assigned, and running work finishes only the step in progress and returns to retry wait ([Daily token ceiling](operations.md#daily-token-ceiling)).                                   |
| `--session-storage enabled\|disabled`    | `disabled`                                      | To cache the workspace of the same request between rounds. Turn it on only when the operating Region supports AgentCore session storage.                                                                                                                                                                              |
| `--agent enabled\|disabled`              | `disabled`                                      | To have a coding agent in a repository handle installation and connection. Creates the installation agent ([Installation agent](#installation-agent)).                                                                                                                                                                |
| `--dispatch enabled\|disabled`           | `enabled`                                       | To pause the whole installation (`disabled`) or start it again (`enabled`). Running work is not stopped ([Pausing the whole installation](#pausing-the-whole-installation)).                                                                                                                                          |
| `--canary-project <project ID>`          | None (off)                                      | To turn on the factory canary. Once a day it sends that project a fixed request, checks whether it becomes a PR that passed its checks, and closes the PR without merging it. An empty value (`--canary-project ""`) turns it off ([Factory canary](operations.md#factory-canary)).                                   |
| `--input-token-price <USD>`              | None                                            | To estimate run costs. The unit price of 1 million input tokens. An amount is estimated only when all four unit prices are given; if any is missing, only the tokens and active time are recorded, as "no unit price". An empty value clears the unit price ([Run cost estimates](operations.md#run-cost-estimates)). |
| `--cached-input-token-price <USD>`       | None                                            | The unit price of 1 million cached input tokens.                                                                                                                                                                                                                                                                      |
| `--output-token-price <USD>`             | None                                            | The unit price of 1 million output tokens.                                                                                                                                                                                                                                                                            |
| `--runtime-hour-price <USD>`             | None                                            | The unit price of 1 hour of Code Runtime active time.                                                                                                                                                                                                                                                                 |
| `--no-rollback-triggers`                 | None (rollback triggers attached)               | To deploy a fix unrelated to an alarm that is in alarm. Only that deployment runs without rollback triggers; the option is not remembered ([Deployment rollback triggers](operations.md#deployment-rollback-triggers)).                                                                                               |
| `--space <name>`                         | The namespace (`milo`)                          | To name the CloudWatch Omni space the installation creates. A space the account already has in the Region is used instead, whatever its name.                                                                                                                                                                         |
| `--backup-retention-days <days>`         | 35                                              | How many days back the canonical table can be restored to any point in time of (1 to 35) ([Backup and restore](operations.md#backup-and-restore)).                                                                                                                                                                    |
| `--canonical-table <name>`               | None (the table the installation created)       | To adopt a new DynamoDB table, restored from the canonical table, as the installation's canonical state. Given once, later deployments keep it ([Restore](operations.md#restore)).                                                                                                                                    |

For a CodeCommit repository outside the operating Region, put `https://codecommit.<region>.amazonaws.com` and `https://codebuild.<region>.amazonaws.com` in `--provider-origins`. There is no option that removes all delegated roles. To stop using a role, remove the Milo roles from its trust policy, and it can no longer be assumed.

## 3. Install

```sh
git clone https://github.com/haandol/milo.git && cd milo
bun install --frozen-lockfile
export MILO_REGION=ap-northeast-1
bun run cloud:deploy --operator admin@example.com --alarm-email ops@example.com \
  --source-roles arn:aws:iam::123456789012:role/milo-source
```

Before creating anything, the command reads whether the installation of that namespace exists in the operating Region and prints whether this is an update or a new installation. For a new installation, it prominently prints the `--namespace` and `MILO_REGION` to give for every update. It checks with read calls that DynamoDB, AgentCore Runtime and the working model's inference profile are available in the operating Region. If any one cannot be confirmed, it shows its name and stops without creating anything. The role in `--source-roles` does not have to exist yet: the command only creates the permission to assume that ARN, and you create the role in step 4. At the end, the command prints the installation address, the place of your management screen and the two roles the delegated role must trust (Foundation outputs `ApiRoleArn` and `WorkerRoleArn`). What the installation does and when it stops are in the [README](../README.md#deploy-to-aws).

The first operator's temporary password is in Parameter Store in the operating Region at `/<namespace>/operator/initial-password` and is valid for 7 days. At the first login, set a new password (at least 14 characters, with at least one uppercase letter, lowercase letter, digit and symbol each) and register an authenticator app (TOTP) with the QR code that managed login shows. After that, enter the authenticator app's code at every login. SMS and email codes are not used.

```sh
aws ssm get-parameter --region "$MILO_REGION" --name /milo/operator/initial-password \
  --with-decryption --query Parameter.Value --output text
```

### Multiple installations

`--namespace` (2 to 30 lowercase letters, digits and hyphens; starts with a letter, does not end with a hyphen and has no consecutive hyphens; default `milo`) is the installation's name. Stack names use the namespace in PascalCase. The default `milo` keeps `MiloFoundation`, `MiloPlatform` and `MiloEdge` (`us-east-1`), and `team-a` gives `TeamAFoundation`, `TeamAPlatform` and `TeamAEdge`. A part that starts with a digit keeps its hyphen (`prod-2` gives `Prod-2Foundation`). Every fixed name, such as functions, log groups, ECR repositories, secrets, Parameter Store paths, the schedule group, alarms, Code Runtime and the Cognito domain prefix, also starts with the namespace, so installations with different namespaces are deployed and updated separately in the same account and Region. Installations share the Region's shared observability resources (Transaction Search, `aws/spans`, the Omni domain) and the CDK bootstrap.

The command does not remember the namespace. Give the installation's `--namespace` for updates and removal too. Without it, the command updates the default `milo` installation. The name of the Edge stack in `us-east-1` does not contain the Region, so use a different namespace also when you add an installation in another Region of the same account. `--stack-name MiloFoundation` and `MiloPlatform` in this document are the names of the default namespace; for another namespace, replace them with its stack names.

### Installation agent

When you install with `--agent enabled`, the command creates an installation agent user, which is not a person, in the installation's Cognito user pool without an invitation email, and a dedicated authentication client that only that user uses. This client allows only administrator password authentication, called with the installation account's AWS credentials, and token refresh; it has no login page, OAuth flow or callback address. Because the user pool requires MFA, the command also registers TOTP for the agent user. The agent's random password and TOTP secret are kept together only in one agent-specific secret in Secrets Manager in the operating Region, and the skill uses the two for administrator authentication and the TOTP check. Because they are in the same secret, the agent's TOTP is not a separate second factor. Only principals in this account with IAM permission to read that secret can get the password; the roles of Milo's API, control steps, Code Runtime and image builder cannot read it. At the end, the command prints the dedicated client ID, the agent user name and the ARN of that secret, but not the password or the TOTP secret. The IAM principal of an operator who uses the skill needs `secretsmanager:GetSecretValue` on that secret and `cognito-idp:AdminInitiateAuth` and `cognito-idp:AdminRespondToAuthChallenge` on the user pool.

The agent calls the same API as people, with the ID token it received in the `x-milo-agent-token` header. With this token, Milo accepts only the installation actions (a project with repository and tracker connections, required external CI, the factory definition draft, creating the baseline candidate and publishing and adopting its reviewed initialization PR, activating the profile of the merged definition, making a person who has logged in an administrator) and the queries they need. A person merges the initialization PR in the provider; there is no path in Milo by which the agent can merge. Request decision confirmation, code work, ontology adoption, the automation policy, the processing mode, reviewers and review tiers belong to people. The agent user cannot sign in as a person. Running again with `--agent disabled` deletes the user, the client and the secret.

The dashboard's headline metrics are computed with CloudWatch PromQL queries. Turn on OTLP metric ingestion and PromQL queries in CloudWatch in the operating Region. Neither CDK nor the installation command does this; without it, work still proceeds and only the metrics show as unconfirmed ([telemetry](operations.md#factory-dashboard-and-telemetry)).

## 4. CodeCommit delegated role

For a GitHub repository, skip this step and enter a token on your management screen ([Provider connections](operations.md#provider-connections)).

A CodeCommit connection does not accept long-lived access keys. Create one role in the account that has the repository, and let only the roles of Milo's API and control steps assume it, with an external ID. Run the commands below with the credentials of the repository's account. The names are examples.

```sh
REPO_REGION=ap-northeast-1
REPO_ACCOUNT=123456789012
REPO=orders
CI_PROJECT=orders-pr-ci        # the CodeBuild project to register as required external CI
ROLE=milo-source               # the name given to --source-roles
EXTERNAL_ID=$(openssl rand -hex 16)   # enter the same value as the external ID of the connection

PRINCIPALS=$(aws cloudformation describe-stacks --region "$MILO_REGION" --stack-name MiloFoundation \
  --query "Stacks[0].Outputs[?OutputKey=='ApiRoleArn' || OutputKey=='WorkerRoleArn'].OutputValue" \
  --output json)
REPO_ARN="arn:aws:codecommit:$REPO_REGION:$REPO_ACCOUNT:$REPO"
CI_ARN="arn:aws:codebuild:$REPO_REGION:$REPO_ACCOUNT:project/$CI_PROJECT"

cat > trust.json <<EOF
{
  "Version": "2012-10-17",
  "Statement": [{
    "Effect": "Allow",
    "Principal": { "AWS": $PRINCIPALS },
    "Action": "sts:AssumeRole",
    "Condition": { "StringEquals": { "sts:ExternalId": "$EXTERNAL_ID" } }
  }]
}
EOF

cat > permissions.json <<EOF
{
  "Version": "2012-10-17",
  "Statement": [
    {
      "Sid": "OnlyMiloWorkBranches",
      "Effect": "Deny",
      "Resource": "$REPO_ARN",
      "Action": [
        "codecommit:GitPush", "codecommit:CreateBranch", "codecommit:DeleteBranch",
        "codecommit:CreateCommit", "codecommit:PutFile", "codecommit:DeleteFile",
        "codecommit:MergeBranchesByFastForward", "codecommit:MergeBranchesBySquash",
        "codecommit:MergeBranchesByThreeWay"
      ],
      "Condition": { "StringNotLikeIfExists": { "codecommit:References": "refs/heads/milo/*" } }
    },
    {
      "Sid": "Repository",
      "Effect": "Allow",
      "Resource": "$REPO_ARN",
      "Action": [
        "codecommit:GetRepository", "codecommit:GetBranch", "codecommit:GetCommit",
        "codecommit:GetFolder", "codecommit:GetFile", "codecommit:GetBlob",
        "codecommit:GetDifferences", "codecommit:GetMergeConflicts",
        "codecommit:ListPullRequests", "codecommit:GetPullRequest",
        "codecommit:CreateBranch", "codecommit:CreateCommit", "codecommit:CreatePullRequest",
        "codecommit:UpdatePullRequestTitle", "codecommit:UpdatePullRequestDescription",
        "codecommit:CreateUnreferencedMergeCommit", "codecommit:MergeBranchesByFastForward",
        "codecommit:GetCommentsForPullRequest", "codecommit:PostCommentForPullRequest",
        "codecommit:UpdateComment",
        "codecommit:CreatePullRequestApprovalRule", "codecommit:UpdatePullRequestApprovalRuleContent",
        "codecommit:DeletePullRequestApprovalRule", "codecommit:GetPullRequestApprovalStates",
        "codecommit:EvaluatePullRequestApprovalRules",
        "codecommit:MergePullRequestByFastForward",
        "codecommit:UpdatePullRequestStatus", "codecommit:DeleteBranch"
      ]
    },
    {
      "Sid": "RequiredCi",
      "Effect": "Allow",
      "Resource": "$CI_ARN",
      "Action": ["codebuild:ListBuildsForProject", "codebuild:BatchGetBuilds", "codebuild:StartBuild"]
    },
    {
      "Sid": "Reviewers",
      "Effect": "Allow",
      "Resource": [
        "arn:aws:iam::$REPO_ACCOUNT:user/*",
        "arn:aws:iam::$REPO_ACCOUNT:role/aws-reserved/sso.amazonaws.com/*"
      ],
      "Action": ["iam:GetUser", "iam:GetRole", "iam:SimulatePrincipalPolicy"]
    }
  ]
}
EOF

aws iam create-role --role-name "$ROLE" --assume-role-policy-document file://trust.json
aws iam put-role-policy --role-name "$ROLE" --policy-name milo-source --policy-document file://permissions.json
```

- The provider rejects the action of a missing permission. If a permission needed for a capability the connection confirms (reading, publishing, CI queries, requesting reviewers and checking approvals, merging) is missing, that capability stays unconfirmed. For example, without `MergePullRequestByFastForward`, merging is left to people. `UpdatePullRequestStatus` and `DeleteBranch` are used only when the factory canary, after its judgment, closes its own PR without merging it and deletes the work branch. Without them, the canary's cleanup stays unfinished and is retried. What each permission is for is in the [infrastructure integration contract](../packages/infra/docs/integration.md#product-identity-and-approved-bootstrap).
- `OnlyMiloWorkBranches` is an explicit deny that keeps this role from directly changing branches other than Milo's work branches (names starting with `milo/`). Requests to commit to the base branch or to merge into, create or delete another branch, and requests that do not name the branch to change, are denied, even if another allow policy is attached to the role. So the base branch changes only by merging a PR (`MergePullRequestByFastForward`). Because the condition has no `Null` check, this role cannot do any Git push (Milo does not use Git push). A role that the installation skill created gets this statement when you run the skill again; for a role made by hand, replace its policy with this example.
- `Reviewers` is used to register IAM users and IAM Identity Center roles of the same account as reviewers.
- To connect more repositories, add the repository and its CI project to this role's `Resource`, or create a role per repository and update with `bun run cloud:deploy --source-roles <full list of roles>`.

## 5. CI that builds the repository's PRs

The required external CI of a CodeCommit project is a successful result of the registered CodeBuild project building the PR head commit. Without a build of the head, Milo leaves the PR waiting for CI and does not start the first build itself. It rebuilds only a failed head, once. So if you register a CI that builds only `main`, the PR keeps waiting for CI.

Have the commit built when a PR is opened or its branch changes. For example, create an EventBridge rule with the pattern below, make the CodeBuild project its target, and pass `{"sourceVersion": <$.detail.sourceCommit>}` with an input transformer. Give the target a role that has only `codebuild:StartBuild` on that project.

```json
{
  "source": ["aws.codecommit"],
  "detail-type": ["CodeCommit Pull Request State Change"],
  "resources": ["arn:aws:codecommit:<region>:<account>:<repository>"],
  "detail": { "event": ["pullRequestCreated", "pullRequestSourceBranchUpdated"] }
}
```

Keep the project that builds PRs separate from the base branch CI. In a repository where a successful build of the base branch starts a deployment, if you attach PR builds to that project or register it as required external CI, a commit can be deployed when a PR head is built or when Milo rebuilds a failed head. The installation skill does not attach PR builds to another project; it creates its own (`milo-pr-<repository>`). If the buildspec needs a particular build environment (ARM64, Docker, environment variables, a long run time), give that environment to the skill with `--ci-arch`, `--ci-image`, `--ci-compute`, `--ci-privileged`, `--ci-env` and `--ci-timeout` ([installation skill](../plugins/milo/skills/setup/SKILL.md#pull-request-ci-environment)). Without them, it creates the project with the x86_64 Amazon Linux standard image, small, and privileged off.

For a GitHub repository, register the names of the required checks that run on PRs.

## 6. Build your management screen and connect

Milo ships no management screen. Have your coding agent build one from [SPEC.md](../SPEC.md) and the [OpenAPI document](../contracts/http/openapi.yaml), in the form and with the parts you want. Section 1 of SPEC.md lists the rules every screen keeps, and section 6 gives the commands that put the built files at the installation address. The command prints both values those commands need: the bucket (`WebBucket`) and the distribution (`DistributionId`). Until you have a screen, only the API answers at the address, and everything that needs a person's judgment waits. "Your management screen" below is the one you built, and an area named in bold is the part of SPEC.md with that name.

Log in with the operator email and the temporary password, set a new password and register an authenticator app, then proceed in order. Sign-in works before you have a screen: open `<installation address>/api/auth/login`; the page after it stays empty.

1. Connect the repository in the **Projects and baselines** area. For CodeCommit, enter the Region endpoint (`https://codecommit.<region>.amazonaws.com`), the repository name, the base branch, the role ARN and external ID of step 4, and the CodeBuild project name of step 5 as the required external CI. In the connection entry, check that the reading, publishing, CI, reviewer and merge capabilities are confirmed.
2. Add members. Self sign-up is off in the user pool, so when the operator creates a user, Cognito sends an invitation email with a temporary password. That user also sets a new password and registers an authenticator app at the first login. For a user who lost the authenticator app, the operator deletes the registration with `aws cognito-idp admin-delete-software-token --user-pool-id "$POOL" --username <email>`, and the user registers again at the next login. After the user has logged in once, an administrator gives the project role. Then register reviewers. A CodeCommit reviewer is an IAM user ARN or an IAM Identity Center session ARN of the same account.

   ```sh
   POOL=$(aws cloudformation describe-stacks --region "$MILO_REGION" --stack-name MiloPlatform \
     --query "Stacks[0].Outputs[?OutputKey=='CognitoUserPoolId'].OutputValue" --output text)
   aws cognito-idp admin-create-user --region "$MILO_REGION" --user-pool-id "$POOL" \
     --username member@example.com \
     --user-attributes Name=email,Value=member@example.com Name=email_verified,Value=true
   ```

3. Review and adopt the baseline candidate that Milo created.
4. Commit [`MILO.md`](examples/MILO.md) to the root of the repository's base branch. A profile candidate appears within a minute; activate it. Operating settings (polling, concurrency, Codex timeouts) take effect without activation ([Configuration reference](configuration.md)).
5. Create a ticket connection under "Ticket and notification connections" in **Projects and baselines**. Linear needs a team key and an API key; Jira a project key, an account email and an API token (with the site address in `--provider-origins`); GitHub Issues a repository and a token ([Tracker adapters](configuration.md#tracker-adapters)).

The processing mode in the **Automation policies** area starts as manual review. In this mode, Milo creates PRs, shows the tier only in Milo and does not merge. To leave approvals by tier and merging to Milo, change it to apply. If merging into the base branch starts a deployment, check before you change to apply that low-tier PRs (0 approvals) may be deployed too.

## 7. The first ticket

1. Add the `tracker.required_labels` of `MILO.md` to the ticket and put it in a state of `tracker.active_states`.
2. Write a business intent and a goal in the ticket body. The ticket review (the analysis of that ticket) does not invent them, so without them the ticket stays as needing more information and work does not start. Answer by editing the ticket body ([Ticket review](configuration.md#ticket-review)).
3. When the analysis ends, confirm the decision in **Requests and ADR decisions**. After that, a PR opens through plan, build and evaluation; follow the progress in **Runs and PRs** and the **Factory dashboard**.

## Updating

Run the same command again with the same `--namespace` and the same `MILO_REGION`. Giving another Region creates a new installation in that Region. If that Region has no stack of the namespace, the command prints that this is a new installation. If it uses the default Region because `MILO_REGION` is missing, and only the Edge stack (`us-east-1`) of that namespace exists, it takes the installation to be in another Region and stops without creating anything. It builds only the changed images, and options you do not give keep their deployed values. The working model also stays the deployed one when `MILO_MODEL` is not given. If the model cannot be read from the deployed Platform, the command asks for `MILO_MODEL` and stops. Before deploying Platform, the command prints the values that will apply to the parameters the options set (`SourceRoleArns`, `ProviderOrigins`, `Concurrency`, `WorkspaceSessionStorage`, `InstallationAgent`, `CanaryProject`, `DispatchEnabled` and the unit prices). If it cannot read a change set (missing permissions, or throttling that retries did not clear), it does not treat it as no change, but stops without executing it.

On an update, four core alarms are attached as rollback triggers. The command prints those alarms and the monitoring time (10 minutes); if one of them alarms within 10 minutes of the update, Platform returns to the previous deployment and the command reports the rollback and that alarm. An update therefore takes that much longer. If one of those alarms is already in alarm, the command shows its name and stops without changing Platform. To deploy a fix unrelated to that alarm, deploy without rollback triggers with `--no-rollback-triggers` ([Deployment rollback triggers](operations.md#deployment-rollback-triggers)).

An update from a release whose API function is not named `<namespace>-management-api` replaces that function, its Function URL and the alarm of API errors, once:

- The management API is unavailable for the minutes that CloudFront takes to move to the new URL, because the distribution may call the new function only after CloudFormation has updated the distribution. Runs in progress do not use this function and go on.
- The new alarm of API errors does not exist before the update, so only the other three core alarms are its rollback triggers.
- The log group of the replaced function stays. CloudFormation does not create a log group that exists, so to deploy the earlier release again after this update, first [delete that log group](operations.md#stopping-recovery-and-retention), and before you then update to this release again, delete `/aws/lambda/<namespace>-management-api`. CloudFormation's own rollback during the update needs neither.

### Pausing the whole installation

```sh
bun run cloud:deploy --namespace team-a --dispatch disabled   # pause
bun run cloud:deploy --namespace team-a --dispatch enabled    # start again
```

`--dispatch disabled` changes the Platform parameter `DispatchEnabled` to `false`, which turns off the dispatcher schedule, the change notification rule and the conductor end rule. Dispatcher passes (those of the one-minute schedule and those started by change notifications) then do not run, so there are no project ticks and no new work is assigned, and the `dispatcher-silent` and `canary-failing` alarms also disappear. It is neither a drain nor an immediate stop. Conductor executions already in progress are not stopped and carry their runs step by step to the end, and your management screen and the API stay open. Because the end rule is off, the end of a conductor execution is not recorded and judged right away. Every deployment made while paused prints that the installation is paused and how to start it again. As with the other options, not giving it keeps the deployed value, so updating a paused installation leaves it paused. Deploying again with `--dispatch enabled` turns the three back on.

## Removal

```sh
export MILO_REGION=ap-northeast-1
bun run cloud:destroy --namespace team-a                 # deletes only the stacks and leaves the retained data
bun run cloud:destroy --namespace team-a --delete-data   # also deletes the retained data once you type the namespace again
```

The command deletes the namespace's stacks in the order Platform, Foundation (operating Region), Edge (`us-east-1`). Before deleting, it checks that each stack is a Milo installation stack with the fixed names of that namespace, and otherwise stops without deleting anything. Resources that the stacks retain, such as the canonical table, the artifact, web and build source S3 buckets, the encryption key secret, the ECR repositories, the Lambda log groups, Code Runtime, the Cognito user pool and the role the CloudWatch Omni space reads telemetry with, stay by default, and the command shows the physical IDs of the remaining resources at the end. Because resources with fixed names remain, to install again with the same namespace, first delete the data with `--delete-data`.

`--delete-data` proceeds only after you type the namespace again in the terminal. Non-interactively, also pass `--confirm <namespace>`; if the value differs, nothing is deleted. Once confirmed, it deletes the stacks and then only the retained resources those stacks recorded as their own. It turns off deletion protection of the canonical table and the user pool before deleting them (DynamoDB keeps a backup of its own of the deleted table for 35 days), deletes every version and delete marker of a bucket before the bucket, and deletes the secret without a recovery window. For stacks that are already deleted, it reads the retained resources from the record CloudFormation keeps for 90 days, so you can delete only the stacks and run `--delete-data` later. A resource whose deletion the credentials were denied is shown, after the rest is deleted, in the remaining list with the reason, and the command ends as a failure.

These are the permissions the principal that runs `bun run cloud:destroy` needs, all in the operating Region except Edge's in `us-east-1`. CloudFormation deletes the stacks' own resources with the role that deployed them, the CDK bootstrap's execution role.

| Service         | Actions                                                                                                                                      | Target and use                                                                                                                                                                                     |
| --------------- | -------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| CloudFormation  | `cloudformation:DescribeStacks`, `ListStacks`, `GetTemplate`, `ListStackResources`, `DeleteStack`                                            | The namespace's stacks, live and deleted in the last 90 days                                                                                                                                       |
| DynamoDB        | `dynamodb:DescribeTable`; with `--delete-data` `dynamodb:UpdateTable`, `DeleteTable`                                                         | The canonical table. As in every row below, the read finds what is left and only `--delete-data` needs the others.                                                                                 |
| S3              | `s3:GetBucketLocation`; with `--delete-data` `s3:ListBucketVersions`, `DeleteObject`, `DeleteObjectVersion`, `DeleteBucket`                  | The artifact, web and build source buckets                                                                                                                                                         |
| Secrets Manager | `secretsmanager:DescribeSecret`; with `--delete-data` `secretsmanager:DeleteSecret`                                                          | The encryption key secret                                                                                                                                                                          |
| ECR             | `ecr:DescribeRepositories`; with `--delete-data` `ecr:DeleteRepository`                                                                      | The image repositories                                                                                                                                                                             |
| Lambda          | `lambda:GetFunctionConfiguration`; with `--delete-data` `lambda:DeleteFunction`                                                              | The published versions of Milo's functions                                                                                                                                                         |
| CloudWatch Logs | `logs:DescribeLogGroups`; with `--delete-data` `logs:DeleteLogGroup`                                                                         | The log groups the stacks made                                                                                                                                                                     |
| AgentCore       | `bedrock-agentcore:GetAgentRuntime`; with `--delete-data` `bedrock-agentcore:DeleteAgentRuntime`                                             | Code Runtime                                                                                                                                                                                       |
| Cognito         | `cognito-idp:DescribeUserPool`; with `--delete-data` `cognito-idp:UpdateUserPool`, `DeleteUserPoolDomain`, `DeleteUserPool`                  | The user pool                                                                                                                                                                                      |
| IAM             | `iam:GetRole`; with `--delete-data` `iam:ListRolePolicies`, `DeleteRolePolicy`, `ListAttachedRolePolicies`, `DetachRolePolicy`, `DeleteRole` | The retained roles. This release retains only the one the Omni space uses, which always stays and needs only `iam:GetRole`; the other actions are for a role a stack of an older release retained. |

What removal does not delete:

- The repositories, branches, PRs and tickets of the connected services, and the delegated role and PR CI (CodeBuild project, EventBridge rule) in the repository's account. These are not stack resources; delete them yourself if you do not need them.
- The Region's shared observability resources (Transaction Search, `aws/spans`, the Omni domain), the Omni space, the Foundation data access role that space reads with, and the CDK bootstrap (`CDKToolkit`).
- The stacks and resources of installations with other namespaces.
- What the stacks did not record: log groups that AWS services created at run time (Code Runtime and CodeBuild logs) and the Parameter Store value of the first operator's temporary password.

A stack that an interrupted installation left before its first change set ran (`REVIEW_IN_PROGRESS`) holds no resources. The command names it, leaves it as it is and removes the rest; the next `bun run cloud:deploy` continues it.

If one stack cannot be deleted, the command leaves the stacks after it and the retained data, and ends as a failure. Fix the cause and run the same command again to delete the remaining stacks and data.

When you update an older installation that used a Lambda@Edge signing function and API Gateway, the signing function `<namespace>-origin-signer` (`us-east-1`) that left the Edge stack, with its versions and role, stays in the account. Delete it yourself after the few hours CloudFront takes to withdraw the replicas. The image repository `<namespace>/api` and the log group `/aws/lambda/<namespace>-api` of an API that ran from a container image also stay. The removal command does not list them.

An update that replaced the API's function ([Updating](#updating)) leaves that function's log group, which the removal command does not list either ([Stopping, recovery and retention](operations.md#stopping-recovery-and-retention)).

## Troubleshooting

| Symptom                                                                    | What to check                                                                                                                                                                       |
| -------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| The CodeCommit connection is not saved because assuming the role is denied | Whether the role ARN is in `--source-roles`, and whether the two roles and the external ID in the trust policy are correct. If you just created the role, try again after a moment. |
| A capability of the connection is unconfirmed                              | The permissions of step 4; outside the operating Region, the CodeCommit and CodeBuild addresses in `--provider-origins`.                                                            |
| A PR keeps waiting for CI                                                  | Whether the registered CodeBuild project has a build of that PR's head commit (step 5).                                                                                             |
| A ticket does not become a request                                         | The required labels and active state, a comment from the ticket review asking for more information, and whether the tracker address is in `--provider-origins`.                     |
| Dashboard metrics are unconfirmed                                          | OTLP metric ingestion and PromQL queries in the operating Region.                                                                                                                   |
