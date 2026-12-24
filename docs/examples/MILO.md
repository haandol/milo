---
# Copy this file to the root of the target repository as MILO.md and adapt it to the project.
# Operating settings (polling, agent.max_concurrent_agents*, codex.*_timeout_ms) apply immediately;
# the rest applies only after you activate the candidate in the console's project profile. All keys are in docs/configuration.md.
name: Order service factory
checks:
  - name: unit
    command: [pnpm, test]
    kind: test
  - name: types
    command: [pnpm, typecheck]
    kind: type
requiredCi: [build]
limits:
  rounds: 20
  activeMinutes: 240
tracker:
  active_states: [Todo, In Progress]
  terminal_states: [Done, Cancelled]
  required_labels: [milo]
  states:
    started: In Progress
    review: In Review
    done: Done
landing:
  enabled: true
  ciRetries: 1
polling:
  interval_ms: 60000
agent:
  max_concurrent_agents: 4
  max_concurrent_agents_by_state:
    In Progress: 2
  max_turns: 20
  max_retry_backoff_ms: 300000
codex:
  stall_timeout_ms: 300000
  read_timeout_ms: 5000
hooks:
  after_create: pnpm install --frozen-lockfile
  timeout_ms: 120000
# Screen evidence and UI test reports (for reporting only, not used in judgments). UI tests need preview.
# Test account values are local test values, not secrets, and everyone who reads this file and the working model can see them.
# The seed command receives the accounts in MILO_UI_ACCOUNTS ([{name,username,password}], sorted by name) after the app is ready on its port.
# preview:
#   command: [node, app/server.mjs]
#   port: 4100
#   routes: [/login, /orders]
#   readySeconds: 30
# uiTest:
#   seed: [node, scripts/seed-ui-accounts.mjs]
#   seedSeconds: 60
#   accounts:
#     member:
#       username: member@example.test
#       password: local-member-pass
#   login:
#     route: /login
#     username: { by: name, name: Email }
#     password: { by: name, name: Password }
#     submit: { by: role, role: button, name: Sign in }
#     success: { kind: path, route: /orders }
---

{{ issue.identifier }}: {{ issue.title }}{% if attempt %} (retry after {{ attempt }} earlier rounds){% endif %}

{{ issue.description }}

- Add a test for every behavior you change, and keep existing behavior as it is.
- Keep the permission contract of order queries.
