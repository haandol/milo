# Extending profiles and code

## Changing a profile

In your management screen, save the check commands, required CI, execution limits and additional harness as a new profile, and apply the version you reviewed. A run pins its profile when it starts. Revoking a current permission and stopping a project or a policy are separate and apply immediately. A change to the meaning of the harness requires renewing the baseline. Selecting an earlier compatible profile again still preserves past runs.

## Code extension points

Implement the server's source port (`source::Port` in `server/crates/connectors`), tracker port (`Port` in `server/crates/events`) and execution port (`Runner` in `server/crates/ports`), and connect them at the composition entry point (`server/crates/config`). Each tracker is an `Adapter` of `server/crates/events`, listed in `adapters` of `server/crates/trackers`. The default source adapter supports both providers, and the event adapter supports four providers (GitHub Issue, Jira, Linear, CloudWatch alarms). GitLab, whose intake is retired, has no event adapter. The stand-ins in tests (those of the fixture server `server/crates/fixtureserver` and of the server's own tests) also work through the same ports up to the real HTTP entry point, so you can verify an extension's contract.

A port for external writes must call the current-permission check function it is given both after asynchronous preparation and immediately before the actual send. A merge checks the current required CI and the provider's enforcement together. A returned candidate or metadata cannot replace the checks of approvals, budgets and current permissions. Extensions for models and code execution must keep the same isolation and credential boundaries.

## Extension references in a profile

This installation has no path for registering an extension and verifying its contract. It therefore does not accept a profile that references an extension. An administrator revision, a review improvement bundle and the activation of such a profile are rejected with `not_ready`, nothing is stored, and the response gives the extension reference as the reason for the rejection. A repository `MILO.md` candidate that would inherit an extension is recorded as a definition error with the same reason. The extension contract (the meaning and permissions to declare, the results of contract cases that actually ran, and the separation of test stand-ins from provider acceptance) is decided when the registration path is built.

## Replacing the runtime

A project that needs other development tools extends the default runtime image and runs the registered checks in a real container. Keep Codex's standard non-interactive execution and the Responses gateway contract. If a tool distribution uses a different file layout or protocol, connect its adapter so that it checks the installation, version and compatible features, and preserve the existing failure paths.

Official sources: [Codex non-interactive execution](https://learn.chatgpt.com/docs/non-interactive-mode), [Responses gateway compatibility](https://learn.chatgpt.com/docs/enterprise/gateway-compatibility), [GitLab merge train API](https://docs.gitlab.com/api/merge_trains/).
