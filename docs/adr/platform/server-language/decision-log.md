# Decision log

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
