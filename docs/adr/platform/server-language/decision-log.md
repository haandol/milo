# Decision log

## 2026-12-06 — The control-step Lambdas are images that contain git

- **Current ADR**: [server-language](./0001-server-language.md)
- **Change type**: requirement rule change
- **What**: Every Lambda deployed as a zip → the API and schema migration Lambdas are deployed as zips, and the dispatcher and conductor steps are deployed as linux/arm64 images that put git and the Go executable on the OS-only runtime.
- **Why**: The Go provider connections run git commands to snapshot and publish GitHub and GitLab repositories, and the OS-only runtime zip environment has no git. The user decided to keep the two steps as images instead of using a pure Go implementation of git or a pinned git layer.
