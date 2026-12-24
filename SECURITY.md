# Security policy

## Reporting a vulnerability

Do not report a vulnerability in a public issue or PR; report it through GitHub's [private vulnerability reporting](https://github.com/haandol/milo/security/advisories/new).

Include the following in the report.

- The affected commit and component
- Steps to reproduce, the expected behavior and the actual behavior
- The permissions the attacker must already have and what the attacker gains

Do not include real secrets such as tokens, account IDs or customer data. If they are needed to reproduce the problem, replace them with fake values.

## Supported versions

Only the latest commit of `main` is fixed. An installation made from an earlier commit receives the fix by updating to the latest commit.

Repository files, tickets, generated code and model output are inputs that Milo does not trust. If these inputs can cross the approval, budget, isolation or credential boundary, that is a vulnerability. The boundaries are described in [Architecture and trust boundaries](docs/architecture.md).

The fixed passwords in the local development configuration (`compose.yaml`) are development values opened on loopback only and are not vulnerabilities.
