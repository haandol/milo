# Contributing

Issues and PRs are welcome. Report vulnerabilities privately as described in the [security policy](SECURITY.md).

## How PRs are applied

`main` of this repository is a snapshot of the canonical source, which the maintainers develop separately. So PRs are not merged here directly. The maintainers move a reviewed change to the canonical source, put it in the next snapshot, push that to `main`, and then close the PR. The commit that carries the change credits the contributor with `Co-authored-by`.

## Before you make a change

- Discuss a change in behavior in an issue first. The [ADRs](docs/adr/README.md) define the implementation contract; to change the contract, change the ADR first.
- Do not put installation values such as accounts, regions, repositories or models in code, templates or tests.
- The rules for the whole repository are in [AGENTS.md](AGENTS.md), and they also apply to changes written by people.

## Verification

Prerequisites and running locally are described in [Development and verification](docs/development.md). Make the following pass before you open a PR.

```sh
pnpm install --frozen-lockfile
pnpm tools:prepare
pnpm run setup
pnpm local:up
pnpm exec playwright install chromium
pnpm verify
```

If your environment cannot run every check, state in the PR which checks you ran and which you could not run.

## License

Contributions are distributed under the [Apache License 2.0](LICENSE). State in the PR the source and license of any code taken from elsewhere.
