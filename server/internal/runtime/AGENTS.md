# Isolated Execution

The runner receives fixed work and returns candidate changes and trusted check results. It has no authority to approve decisions, alter budgets, publish PRs, or merge. Never mount host credentials, the operational database, the Docker socket, or another task's workspace into an execution container.

Keep model credentials in the trusted gateway and run repository checks without credentials or network. Use argument arrays, finite deadlines, bounded output, task-owned container labels, and verified cleanup. Do not log prompts, model reasoning, secrets, or raw subprocess output. A candidate cannot report its own development checks as trusted results.
