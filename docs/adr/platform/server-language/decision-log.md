# Decision log

## 2026-12-31 — State when a helper function may run as the deployment does it

- **Current ADR**: [server-language](./0001-server-language.md)
- **Change type**: requirement rule change
- **What**: the API and the helper functions run only a published version whose code has the pinned digest → the API runs only such a version, and a helper function runs only after Lambda has published a version of it with that digest.
- **Why**: CloudFormation refuses to change the service token of an existing custom resource, so the deployment steps call the function without a version. The deployment was already built that way; the sentence claimed more than it does.

## 2026-12-29 — The servers are Rust, replaced in one change

- **Current ADR**: [server-language](./0001-server-language.md)
- **Change type**: adopted alternative replaced, decision driver inverted
- **What**: Server components and the plugin's definition checker are Go, and components move to a new language one at a time → they are Rust, and all of them are replaced in one change unit that removes the Go code. Architecture, packaging, contracts and recorded behavior stay.
- **Why**: The user wants lower cold start and memory and more defects caught by the compiler. Go was chosen to match the other service the maintainers operate; the user no longer requires that match and plans to move that service to Rust soon. The user chose one replacement over a period with two server languages, so the guarantees are confirmed by the recordings and contract checks before the first release.

## 2026-12-28 — Milo runs nothing on Node.js, in the work runtime image either

- **Current ADR**: [server-language](./0001-server-language.md)
- **Change type**: requirement rule change
- **What**: Node.js stays in the work runtime image for the Codex CLI, the hook runner and the checks inside the isolation, and where their tests run → Milo's own scripts run there on Bun, the Codex CLI starts as its native executable, and Node.js stays only for the commands of target repositories. No check needs Node.js on the machine.
- **Why**: The user decided that a target repository may use Node.js but Milo depends on Bun only. The writer plugins in the image also call Bun, which the image lacked.

## 2026-12-28 — The plugin and the repository's tools run on Bun, and the checker is a WebAssembly module

- **Current ADR**: [server-language](./0001-server-language.md)
- **Change type**: requirement rule change
- **What**: the plugin's helper and the definition checker are Go executables for four platforms, downloaded and checked by digest, while the repository's tools run on Node.js → the plugin and the repository's tools run on Bun, the checker is the server's Go code as one WebAssembly module in the plugin, and Node.js stays only inside the work runtime image and where that part is tested.
- **Why**: The user wants no Node.js on an operator's or maintainer's machine. One module serves every platform without a download, and it comes from the server's own source.

## 2026-12-28 — Remove the console from the languages that stay

- **Current ADR**: [server-language](./0001-server-language.md)
- **Change type**: requirement rule change
- **What**: the console and the infrastructure definition stay outside Go, and the full checks include browser checks → only the infrastructure definition stays, and the delivery flows check the whole server.
- **Why**: The user decided that Milo ships no management screen and that each user has one built from the API's document and specification.

## 2026-12-28 — Keep the TypeScript definitions as a contract source

- **Current ADR**: [server-language](./0001-server-language.md)
- **Change type**: requirement rule change
- **What**: the source of each contract moves to its language-neutral document when the TypeScript server component using it moves to Go → each contract keeps its one source, the hand-written documents or the TypeScript definitions the documents are generated from.
- **Why**: No TypeScript server component is left, and moving the source would rewrite the console's types without changing any accepted value. The user chose to keep the present way.

## 2026-12-28 — No Lambda@Edge function is left

- **Current ADR**: [server-language](./0001-server-language.md)
- **Change type**: requirement rule change
- **What**: A Node.js origin-signing function on Lambda@Edge stays → removed, with every helper function under the Go rule.
- **Why**: CloudFront signs with Origin Access Control, so the installation has no Lambda@Edge function.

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
