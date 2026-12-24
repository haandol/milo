# Milo

[![License: Apache 2.0](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](LICENSE)

**Milo turns tickets into reviewed pull requests, on your own AWS account.**

Add a label to a ticket. Milo analyzes it, asks a person to confirm the decision, writes the code in an isolated sandbox, tests it, and opens a pull request. Your team manages the work instead of watching coding agents.

Milo is a self-hosted software factory based on [OpenAI Symphony](https://github.com/openai/symphony). It runs [Codex](https://developers.openai.com/codex/) with models on Amazon Bedrock.

> [!WARNING]
> Milo is at an early stage. Try it on a test repository first, and read [Bringing Milo to a production repository](docs/production.md) before you connect a real one.

## Features

- **Works with your tools.** Tickets from GitHub Issues, Jira Cloud, Linear or CloudWatch alarms; pull requests on GitHub or AWS CodeCommit.
- **People decide.** New features and contract changes wait until a person confirms them. Milo merges only if you turn that on.
- **Independent evaluation.** A second agent that has not seen the code tests the change against the ticket's scenarios.
- **Review effort by risk.** Each pull request gets a low, medium or high tier, which needs 0, 1 or 2 human approvals.
- **Isolated runs.** Generated code runs in a microVM without credentials, and the checks run without external network access.
- **Hard limits.** Every request has a time and round budget. A run that stalls or keeps failing is stopped.

## How it works

This is Milo with Linear as the tracker. Jira Cloud, GitHub Issues and CloudWatch alarms take the same place.

```mermaid
flowchart TB
  Linear["<b>Linear</b><br/>issue labeled milo"]
  GitHub["<b>GitHub</b><br/>pull request and CI"]
  Team["<b>Your team</b><br/>in the web console"]

  subgraph AWS["Your AWS account"]
    subgraph Control["Control plane"]
      direction LR
      Dispatcher["<b>Dispatcher</b><br/>Lambda<br/>every minute"] -->|"starts"| Conductor["<b>Conductor</b><br/>Step Functions<br/>one per run"]
    end
    API["<b>Console and API</b><br/>CloudFront, Lambda"]

    subgraph Runtime["Code Runtime: Codex in an isolated AgentCore microVM per task"]
      direction LR
      Analyze --> Plan --> Build --> Evaluate
      Evaluate -->|"fails"| Build
    end
    State[("<b>State</b><br/>Aurora DSQL, S3")]
    Bedrock["<b>Amazon Bedrock</b><br/>OpenAI model"]
  end

  Linear <-->|"1 · poll issues<br/>5 · comment, state"| Control
  GitHub <-->|"4 · pull request,<br/>CI, merge"| Control
  Team -->|"3 · confirm<br/>the decision"| API
  Control -->|"2 · run each task"| Runtime
  Control <--> State
  API <--> State
  Runtime -->|"model calls"| Bedrock
```

1. **Pick up.** Milo polls Linear for issues in an active state with the required label, here `milo`. There is no webhook to set up.
2. **Analyze.** An agent reads the repository and turns the issue into scenarios to satisfy. If something is missing, Milo asks in a comment and you edit the issue.
3. **Confirm.** A person confirms the decision for a new feature or a contract change in the web console, in English or Korean. A bug fix goes straight on.
4. **Build and review.** Agents plan, build and evaluate until the checks and scenarios pass. Milo then opens a pull request, gives it a review tier and follows its CI. Your team merges it, or Milo does if you turned that on.
5. **Report back.** Milo keeps one status comment on the issue and moves its state, up to done after the merge.

Generated code never reaches credentials, and only the control plane writes to Linear and GitHub. There are no servers to keep running. [How Milo works](docs/how-milo-works.md) explains each step, and [Architecture](docs/architecture.md) the trust boundaries.

## Quick start

Try Milo on your machine. You need an ARM64 host (such as an Apple silicon Mac) with Docker Compose, Node.js 26.14+, pnpm 11, the Go version in [`server/go.mod`](server/go.mod), and AWS credentials that can call an OpenAI model on Amazon Bedrock.

```sh
git clone https://github.com/haandol/milo.git && cd milo
pnpm install --frozen-lockfile
pnpm tools:prepare
pnpm run setup
pnpm local:bedrock --region <region>
pnpm local:app
```

Open <http://127.0.0.1:4311> and sign in with the token in `.milo/admin-token`. Model calls are billed to your AWS account. To connect a test repository and create your first pull request, follow the [local guide](docs/local.md#connecting-a-test-repository).

## Deploy to AWS

```sh
aws configure   # credentials of the account to install into
pnpm cloud:deploy --operator admin@example.com
```

The same command updates an installation, and `pnpm cloud:destroy` removes it but keeps its data. The installation creates billed AWS resources. See the [installation guide](docs/installation.md) for permissions, options and connecting your repository.

## Configuration

Put a `MILO.md` in the root of your repository. It tells Milo which checks to run, which tickets to pick up and how to describe the work to the agent:

```md
---
checks:
  - name: unit
    command: [pnpm, test]
    kind: test
tracker:
  active_states: [Todo, In Progress]
  terminal_states: [Done, Cancelled]
  required_labels: [milo]
hooks:
  after_create: pnpm install --frozen-lockfile
---

{{ issue.identifier }}: {{ issue.title }}

{{ issue.description }}
```

Changes to checks, hooks and limits apply only after an administrator activates them in the console. See the [configuration reference](docs/configuration.md) and a [full example](docs/examples/MILO.md).

## Documentation

| To                            | Read                                                                                                                                 |
| ----------------------------- | ------------------------------------------------------------------------------------------------------------------------------------ |
| Understand Milo               | [How Milo works](docs/how-milo-works.md) · [Architecture](docs/architecture.md) · [Compared with Symphony](docs/symphony.md)         |
| Prepare your repository       | [Repository checklist](docs/get-started.md) · [Production repositories](docs/production.md)                                          |
| Install and operate           | [Local](docs/local.md) · [AWS](docs/installation.md) · [Operations](docs/operations.md) · [Infrastructure](packages/infra/README.md) |
| Let a coding agent install it | [Installation plugin](docs/installation.md#installing-with-an-agent)                                                                 |
| Develop Milo                  | [Development](docs/development.md) · [Extensions](docs/extensions.md) · [Decision records](docs/adr/README.md)                       |

## Contributing

Issues and pull requests are welcome; start with the [contributing guide](CONTRIBUTING.md). Please report vulnerabilities privately, as the [security policy](SECURITY.md) describes.

## License

[Apache License 2.0](LICENSE)
