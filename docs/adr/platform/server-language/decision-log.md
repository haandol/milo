# Decision log

## 2026-12-27 — Without a prepared ARM64 Linux machine the full checks run in containers

- **Current ADR**: [server-language](./0001-server-language.md)
- **Change type**: requirement rule change
- **What**: The full checks can run in the local environment, with no rule for a machine that lacks what they need → they run directly on ARM64 Linux with the declared tools, and in linux/arm64 containers on any other ARM64 Linux machine and on ARM64 macOS. The command decides once per run, never mixes the two ways, gives the same verdicts either way, and keeps the machine's credentials out of the containers and its Git hooks in force.
- **Why**: The full check command could not pass on a maintainer's Mac. The server code uses Linux-only system calls, and some checks depended on the machine's Git hooks and on how the browser behaves on macOS, although the same commit passed them on Linux. A Linux machine with a missing or different tool has the same problem, so the rule follows what the machine has and not its operating system.

## 2026-12-25 — Two local checks, and DynamoDB in place of PostgreSQL

- **Current ADR**: [server-language](./0001-server-language.md)
- **Change type**: requirement rule change
- **What**: One local environment made of an AWS emulator, PostgreSQL, an object store and the work runtime → a local environment of a local DynamoDB, an object store and the work runtime container for checking features, also with the developer's own Linear, GitHub and model provider, and a separate check that installs the stacks into an AWS emulator for the connections between services. The schema migration Lambda is gone.
- **Why**: The user separated the two purposes. A feature check needs real providers and quick restarts, not deployed functions; a connection check needs the deployed stacks, not providers. The canonical state moved to DynamoDB the same day ([runtime](../runtime/decision-log.md)).

## 2026-12-06 — The control-step Lambdas are images that contain git

- **Current ADR**: [server-language](./0001-server-language.md)
- **Change type**: requirement rule change
- **What**: Every Lambda deployed as a zip → the API and schema migration Lambdas are deployed as zips, and the dispatcher and conductor steps are deployed as linux/arm64 images that put git and the Go executable on the OS-only runtime.
- **Why**: The Go provider connections run git commands to snapshot and publish GitHub and GitLab repositories, and the OS-only runtime zip environment has no git. The user decided to keep the two steps as images instead of using a pure Go implementation of git or a pinned git layer.
