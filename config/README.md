# Local Runtime isolation

`agentcore-seccomp.json` is the profile of a trusted non-root namespace supervisor. It allows the namespace and mount calls needed by bubblewrap while container capabilities stay dropped and `no-new-privileges` stays enabled. Independent repository checks also run without network access. Runtime readiness executes both kernel isolation paths before reading the model credential.

This local Docker profile cannot establish the deployed AgentCore kernel's capabilities. Run the same readiness check in each reviewed deployment. Keep a failing Runtime unavailable; never fall back to running generated commands on the host.
