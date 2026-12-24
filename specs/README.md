# TLA+ models

| Model                                              | What it covers                                                                                                                   |
| -------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------- |
| [run-machine](run-machine/README.md)               | The run state machine and the orchestration by the dispatcher and conductors                                                     |
| [round-commit](round-commit/RoundCommit.tla)       | Recording and publishing a round's result while contending with other writes                                                     |
| [external-write](external-write/ExternalWrite.tla) | One external write and its receipt (`Perform`, confirmation by reading, settlement by an administrator, release after a restart) |
| [merge-gate](merge-gate/MergeGate.tla)             | Conditional merge while people and other passes intervene                                                                        |

```sh
pnpm verify:tla                          # run-machine
node scripts/verify-tla-protocols.mjs    # The other three (--only name,… / --traces)
```

A `pass` check must explore every state in the configured scope and find no violation; the others must produce a counterexample to the property in their name. `finding-*` is a counterexample of a defect found with the model (for a fixed one, the design before the fix), `assumption-*` is a premise that a guarantee depends on, `mutation-*` is a check that deliberately breaks one rule, and `reachable-*` is a check that the model is not vacuous. The models are abstractions of the design, so passing is not a proof of the Go implementation.

## Findings

### Fixed

- **Contention became a failure of the round** (`round-finding-*`). For a transaction that lost 5 times, the store answered the same `domain.Conflict` as for a semantic conflict, and the run recorded it as a failure of the work. When an open transaction was pushed back by other commits 5 times in a row, the run became `failed` even though the branch was unchanged, the finished round's changes did not remain on the run, and publication stopped at `awaiting_external`. If the write recording that publication had stopped also lost, the run stayed `completed` without publication. Now the store answers `domain.WriteContention` and the next step continues the write. All properties hold in this design (`round-distinguished`). The model contains only the publication of completed changes. Draft publication of a change that was not completed can end in `awaiting_external` (waiting to publish) from contention alone, which is a result that the ADR (operations) allows (`TestAFailedChangeWhoseDraftStaysContendedWaitsForItsPublication`).
- **An approval withdrawn after the last count was not blocked** (`merge-finding-withdrawn-approval`). When the required number of approvals in the repository's protection rule is smaller than the tier's required number, the provider does not reject a withdrawal between the count and the merge taking effect. Now, on GitHub, Milo merges only when the protection rule requires as many as the tier, and in this design (`merge-provider-enforces-tier`, `merge-provider-requires-one`) the property holds. The model assumes that all approvals the provider counts are from qualified reviewers. A real protection rule also counts other people's approvals, so when there is such an approval the same gap remains. The protection rule is assumed not to change during the merge (`Protect` is a constant).
- **A write whose response was lost was settled as not applied right away** (`write-finding-late-landing`, `write-finding-applied-twice`). `SettleWrite` in `settlement.go` waited for `StoppedAdmissionMS` only on a `sent` receipt. If the request took effect after the administrator's last read, the `failed` receipt disagreed with reality, and only the provider's rejection by the expected head kept a second write from taking effect. Now an `unknown` receipt waits the same time, and all properties hold without relying on that rejection (`write-settle-waits`). The model assumes that a request does not take effect later than that wait.
