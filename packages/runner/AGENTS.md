# Code Runtime Contract

`src/remote-contract.ts` defines the Code Runtime's input and output: the schemas the API sends and reads and the runtime's limits. `bun run contracts` generates the contract documents under `contracts/runtime/` and the Go types and embedded copies from it, so a change here is a contract change: regenerate, keep `tests/contract-parity.test.ts` passing, and change the Go runtime in `server/internal/runtime` in the same change. The runtime itself is Go; this package holds no execution code. `assets/` and `AgentCore.Dockerfile` are the runtime image's inputs.
