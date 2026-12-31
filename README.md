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
- **Your own management screen.** Milo ships an API and no screen. Your coding agent builds the one you want from [`SPEC.md`](SPEC.md) and the [OpenAPI document](contracts/http/openapi.yaml).
- **Independent evaluation.** A second agent that has not seen the code tests the change against the ticket's scenarios.
- **Review effort by risk.** Each pull request gets a low, medium or high tier, which needs 0, 1 or 2 human approvals.
- **Isolated runs.** Generated code runs in a microVM without credentials, and the checks run without external network access.
- **Hard limits.** Every request has a time and round budget. A run that stalls or keeps failing is stopped.

## How it works

The numbers in the diagram match the steps below. It shows Linear as the tracker; Jira Cloud, GitHub Issues and CloudWatch alarms take the same place.

![Milo architecture. The control plane in your AWS account polls Linear, runs each task in the Code Runtime, opens pull requests on GitHub and reports back to Linear. Your team confirms decisions through the management API.](docs/images/architecture.svg)

1. **Pick up.** Milo polls Linear for issues in an active state with the required label, here `milo`. There is no webhook to set up.
2. **Analyze.** An agent reads the repository and turns the issue into scenarios to satisfy. If something is missing, Milo asks in a comment and you edit the issue.
3. **Confirm.** A person confirms the decision for a new feature or a contract change, on the management screen you built. A bug fix goes straight on.
4. **Build and review.** Agents plan, build and evaluate until the checks and scenarios pass. Milo then opens a pull request, gives it a review tier and follows its CI. Your team merges it, or Milo does if you turned that on.
5. **Report back.** Milo keeps one status comment on the issue and moves its state, up to done after the merge.

Generated code never reaches credentials, and only the control plane writes to Linear and GitHub. There are no servers to keep running. [How Milo works](docs/how-milo-works.md) explains each step, and [Architecture](docs/architecture.md) the trust boundaries.

## Quick start

Try Milo on your machine. You need an ARM64 host (such as an Apple silicon Mac) with Docker Compose, [Bun](https://bun.sh) 1.4.2, the Rust release in [`server/rust-toolchain.toml`](server/rust-toolchain.toml), which [rustup](https://rustup.rs) installs, a C compiler (the command line tools of Xcode on macOS), and AWS credentials that can call an OpenAI model on Amazon Bedrock.

```sh
git clone https://github.com/haandol/milo.git && cd milo
bun install --frozen-lockfile
bun run tools:prepare
bun run setup
bun run local:bedrock --region <region>
bun run local:app
```

Milo now runs at <http://127.0.0.1:4311>, with an API and no screen. [Build your management screen](#build-your-management-screen), put its files in `.milo/web`, open that address and sign in with the token in `.milo/admin-token`. Model calls are billed to your AWS account. To connect a test repository and create your first pull request, follow the [local guide](docs/local.md#connecting-a-test-repository).

## Build your management screen

People connect repositories, confirm decisions and change settings through the management API. Milo ships no screen for it, so you can have exactly the one you want: a full console, a single page for approvals, or a page inside a tool you already have. Two documents are all your coding agent needs:

- [`SPEC.md`](SPEC.md): the rules every screen keeps, what a person must see before each judgment, and a description of one complete screen to follow or change.
- [`contracts/http/openapi.yaml`](contracts/http/openapi.yaml): every operation of the API with its inputs, answers and required role.

For example, ask your agent: "Read `SPEC.md` and `contracts/http/openapi.yaml`. Build a page that lists the decisions waiting for me and lets me approve, return or reject them. Follow section 1." [Section 6](SPEC.md#6-where-the-screen-goes) says where the built files go. Until you have a screen, work that needs a person's judgment waits.

## Deploy to AWS

```sh
aws configure   # credentials of the account to install into
bun run cloud:deploy --operator admin@example.com
```

The same command updates an installation, and `bun run cloud:destroy` removes it but keeps its data. The installation creates billed AWS resources. See the [installation guide](docs/installation.md) for permissions, options and connecting your repository.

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

Changes to checks, hooks and limits apply only after an administrator activates them. See the [configuration reference](docs/configuration.md) and a [full example](docs/examples/MILO.md).

## Documentation

| To                            | Read                                                                                                                                 |
| ----------------------------- | ------------------------------------------------------------------------------------------------------------------------------------ |
| Understand Milo               | [How Milo works](docs/how-milo-works.md) · [Architecture](docs/architecture.md) · [Compared with Symphony](docs/symphony.md)         |
| Prepare your repository       | [Repository checklist](docs/get-started.md) · [Production repositories](docs/production.md)                                          |
| Build your management screen  | [Specification](SPEC.md) · [OpenAPI document](contracts/http/openapi.yaml)                                                           |
| Install and operate           | [Local](docs/local.md) · [AWS](docs/installation.md) · [Operations](docs/operations.md) · [Infrastructure](packages/infra/README.md) |
| Let a coding agent install it | [Installation plugin](docs/installation.md#installing-with-an-agent)                                                                 |
| Develop Milo                  | [Development](docs/development.md) · [Extensions](docs/extensions.md) · [Decision records](docs/adr/README.md)                       |

## Contributing

Issues and pull requests are welcome; start with the [contributing guide](CONTRIBUTING.md). Please report vulnerabilities privately, as the [security policy](SECURITY.md) describes.

## License

[Apache License 2.0](LICENSE). The AWS Architecture Icons in the diagram belong to Amazon Web Services and are not covered by this license.
