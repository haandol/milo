# Milo ALPS

## Section 1. Overview

### 1.1. Purpose

Milo is a base project that helps users build a Software Factory suited to their own project with minimal configuration and repetitive work. A Software Factory is a development system that connects request intake, project understanding, code changes, checks, PR creation and merge decisions.

Users keep their existing repositories, tickets and notifications, and acceptance test CI (a continuous integration check environment), and configure connectors and per-project policies. An acceptance test checks, in the user's existing environment, whether the product meets its requirements; it is distinct from the tests Milo runs during development. This document defines the requirements of the base project itself; it does not approve actual changes to or deployments of a target repository.

### 1.2. Document Name

Milo — a customizable Software Factory base project

### 1.3. Target Users

Developers and development teams who use an existing code repository, tickets, operational notifications and CI, and the people who build and operate development automation suited to their team.

A project administrator manages connectors, permissions, baselines and automation policies. A contributor reviews requests and ADRs and handles runs and PRs of the projects they are allowed to access. A viewer only reads the states and evidence they are allowed to see. One person may hold several roles, and must separately satisfy any approval authority the external repository requires.

### 1.4. Core Problem

To apply a coding agent to real work, a team must connect repository access, understanding of project documents and design, preparation of execution guidance, event classification, modification and testing, PR authoring and merge policy by itself. Even after making these connections, the same rules are hard to apply as they are, because business importance and the changes to allow differ by project.

Milo provides the repeated preparation and execution while letting the user control the important approvals and the scope of automation. It must not weaken tests or treat uncertain business meaning as established fact merely to raise the automation rate.

### 1.5. Solution Strategy

#### Project understanding and preparation

The source code connector connects GitHub and GitLab repositories. At a fixed code version, Milo builds the list of all tracked files and the analysis scope, and performs an ADR import through adr-writer that preserves existing decisions and evidence. An ADR is a document that records design and business contracts and important technical decisions. Ontology generation through ontology-writer is on by default, and a project administrator may turn it off. An ontology is a model that links business concepts, code and documents, and their relationships and importance, to evidence.

The initial harness provides AGENTS.md, DESIGN.md, the adr-writer configuration and guidance on the project's builds and checks. A harness is the guidance and execution configuration that lets Codex work consistently in the repository. In addition to AGENTS.md, the default output of the official Codex /init, Milo's initialization work prepares the remaining outputs. It preserves guidance that already exists and adopts a reviewed baseline.

#### From request to code change

Milo connects Jira, GitHub Issue, GitLab Issue, Linear and CloudWatch Alarm to receive events. It links a request to its target repository, and performs classification and impact analysis with code, documents, ADRs and the active ontology. An ordinary bug fix proceeds within the existing contracts that allow it; a new feature or a request that changes an existing contract is implemented after an ADR proposal and user confirmation.

Milo uses Codex headless, that is, Codex running without an interactive terminal, in an isolated workspace to modify code and run the agreed development checks. The source code connector delivers the proposed change as a PR. In this document, PR refers to both a GitHub Pull Request and a GitLab Merge Request.

#### PR automation built from user examples

When the user reads the PR list and contents and marks cases of a category that can be automated, the system analyzes characteristics such as the number of changed lines, files, code meaning and related business importance, and proposes a draft policy. Only a policy that the user activates after checking separate verification cases and criteria is used to classify later PRs.

The default behavior is manual review. For each policy the user chooses manual review, applying the automatic label only, or auto-merge. The automatic label is a classification that the PR meets the automation criteria; it does not mean that acceptance tests passed or that merging is permitted. An actual auto-merge proceeds only when the external CI for the current change, the repository protection rules, and the latest permissions, policy and classification are all satisfied.

#### Extension and operation

Users configure connections, guidance, workflows, checks, budgets and classification policies per project, and may replace or add connectors and execution steps through the extension points of the base code. Authentication, execution records and approval boundaries are kept in extensions too. Milo supports stop, resume, failure investigation and refinement of examples. Integration with existing in-house systems and implementation of the acceptance tests of the user's CI are not in scope.

### 1.6. Success Criteria

A user can connect a repository and existing tools, prepare a reviewable ADR and harness baseline, and use an ontology when needed. Tickets and notifications lead to traceable code changes, development checks and PR creation. New requirements are implemented in connection with a confirmed ADR.

The PR cases the user provides are organized into explainable classification criteria, and the configured label or merge behavior is applied to later PRs. When code or policy changes, or CI or permission evidence is insufficient, an existing permission is not reused. Preparation effort, request handling, classification and merge conditions are confirmed with the measurements in Section 2 and Section 8.

### 1.7. Key Differentiators

#### Connects project understanding to execution

Milo organizes code and documents into ADRs, an optional ontology and a harness, and uses the same baseline for request analysis, modification and PR importance decisions.

#### Decides the automation scope from cases people chose

Milo does not auto-merge on the number of changed lines alone; it turns cases the user confirmed, together with meaning and impact conditions, into policy. Users can review the classification evidence and the counterexamples.

#### Keeps existing tools and independent verification

Milo connects to the user's workflow through source code, ticket and notification connectors, and leaves the acceptance test verdict to the CI the user operates.

#### A modifiable base and repeatable operation

Milo provides per-project configuration and code extension while tracking the relationships among work, baselines, policies, PRs and CI results. These are intended product differentiators, not a claim that performance against competing products has been verified.

---

## Section 2. MVP Goals and Key Metrics

### 2.1. Purpose

The hypothesis to verify is as follows. A development team can start development automation with only Milo's default flow and project configuration while keeping its existing repository, tickets and CI, and the PR cases a user marks help classify repeatable changes automatically while leaving important changes to manual review.

The figures below are the initial MVP targets adopted in this document. They are not measured results, industry averages or operational guarantees. The baseline of existing manual work is measured before the pilot, on the same project and work scope. Execution, inference and external CI waiting time is distinguished from the time a person spends directly configuring and confirming.

### 2.2. Key Performance Indicators (KPIs)

| ID / Goal | Measured group and calculation | Initial target / Use | Limits to read with it |
| --- | --- | --- | --- |
| K1 Preparation effort | Median of the actual active time people spend configuring and reviewing, from the start of connection to the adoption of the first baseline, over 5 preselected repositories whose credentials and execution tools are ready | 30 minutes or less. Product hypothesis target | Issuing external accounts and waiting for inference are recorded separately. The number and causes of failed preparations and repositories without adoption are also disclosed, and success is not declared from completed cases alone. |
| K2 Request to PR | Of 10 modification requests whose scope is fixed in advance, the number that reach passing development checks, PR creation and external CI confirmation without a person modifying code directly / 10 | 80% or more. Product hypothesis target | Do not exclude difficult requests after the start, or split them into several PRs to increase the denominator. Intent mismatches and human rework time are recorded separately. |
| K3 Automation classification | 40 PRs separate from the policy derivation examples: 20 that can be automated and 20 that cannot, settled in advance by the responsible person. Measure together the number of non-automatable PRs judged a match and the classification recall on automatable cases | Verification holds only with 0 misclassified non-automatable cases and at least 1 automatable case judged a match. Recall of 60% or more on automatable cases is an improvement target | Sending everything to manual is not a verification success. Meaning judgments are compared with human criteria and evidence, and the result on this sample does not guarantee error-free handling of unseen production PRs. |
| K4 Merge condition compliance | Compare the actual remote PR state, CI, policy, permissions and change identifiers of normal and negative merge cases | 0 auto-merges that fail even one required condition, 100% confirmation of all required condition cases. Required product condition | High throughput or classification performance does not offset a merge condition violation. Missing verification evidence is not counted as a pass. |

The baselines of K1–K3 have not been measured yet. For K4, when no existing automation exists, no comparison ratio is created and Milo's compliance with the conditions is evaluated. The K2 sample must include each of the five event providers at least once and each of the two source code providers at least once. Additional new-feature, failure and stop scenarios are confirmed as separate required cases in Section 3.

Required features, permissions and merge conditions are product acceptance conditions. The K1 and K2 targets and the K3 recall indicate whether the pilot's product hypotheses were achieved; even if they fall short, requirement violations are not hidden and evaluation criteria are not loosened.

---

## Section 3. Demo Scenario

### 3.1. Demo Scenario

Prepare test GitHub and GitLab repositories the user owns, the existing CI, and test connections to the five ticket and notification services. The representative repository has existing code, tests and documents, and the example business is order lookup. This demo does not need real customer production data or changes to production alarms. The preparation time evaluation uses 5 preselected repositories, the request handling evaluation uses 10 fixed requests, and the classification evaluation uses 40 PRs separate from the derivation examples.

This scenario is a verification procedure to be executed. It does not mean that real provider connections, model calls, PR creation or merges were performed when the document was written.

#### A. Prepare and customize the project — F1·F2·F3·F13

The user selects the source code connection, target branch, development checks and external CI check items. At a fixed version, Milo checks the tracked file list, existing ADRs and guidance, and creates ADR and harness candidates. The responsible person reviews, as one bundle, the diff that preserves existing decisions, and adopts the baseline. When changes are needed, the generated initialization PR is merged through the existing repository procedure, and that version becomes the baseline.

In the ontology, which is on by default, check the order states, lookup permissions, related code and evidence. In a separate project, confirm that the ADR- and code-based flow works even with the option turned off. Without an ontology, a classification that needs that information remains undetermined. Change the per-project check profile, and confirm that contract verification and activation of an extension connector preserve the approval boundary. Record the active time for K1.

#### B. Receive events and new requirements — F4·F5·F6

Deliver test events from Jira, GitHub Issue, GitLab Issue, Linear and CloudWatch Alarm in turn. Delivering the same event 5 times must not duplicate runs or active PRs. A CloudWatch transition to ALARM comes in with the configured classification; a return to normal updates the related state and creates no new modification work.

An ordinary bug is classified with an evidence-backed target and change scope. A request with an ambiguous repository or unclear business rules goes to confirmation by the responsible person. The new requirement 'add a delivery status filter to order lookup' first shows an ADR proposal. Code authoring does not start before the user approves a specific ADR revision, and only after approval does the run use that revision. Confirm this new-feature case separately from the 10 fixed modification requests of K2.

#### C. Create code changes and PRs, and handle failures — F7·F8·F12

Codex headless work performs modification and development checks in a separate workspace. Inject a check failure and confirm that modification repeats only within the set limit. A change that passes becomes a regular PR with its cause, evidence and check results. A change that exhausts the limit preserves its evidence, remains as a draft PR for manual review (Draft PR) or as a failure result, and does not become an automation target.

Test each of a stop during work, a process restart and a lost PR creation response. Milo must query the remote result and reuse the same work, and no duplicate PR or merge may occur. Confirm that the workspaces of two projects do not affect each other and that code authoring on the same repository is serialized. External CI results are displayed linked to the change version they belong to. K2 records the share of the 10 requests fixed in advance that reached the target path.

#### D. Create a policy from examples and verify labeling and merging — F9·F10·F11

From the PR contents, the user picks cases that correct descriptive text without changing runtime or business meaning, and creates a category. The user reviews the change size, impact scope and exclusion conditions the system proposes, and provides as a counterexample a small code change that alters a permission check. The example demo policy is: 20 changed lines or fewer, 2 changed files or fewer, only corrections of descriptive text, and no changes to execution guidance, business contracts, permissions or CI. These figures are the values of this demo policy, not default ceilings for every project.

After checking verification cases not used to derive the policy, activate it as 'automatic label only'. A new PR that meets the conditions is labeled with evidence but not merged. Change the policy to 'auto-merge' and create a new matching PR. Milo waits while CI is pending, and auto-merges only after the required CI for the current change and the repository approval conditions are all satisfied.

There must be 0 auto-merges in the cases of failed or missing CI, insufficient approval, a CI result for different code, code modified after classification, a suspended policy, revoked permission and an important code change. Milo does not reuse an existing automatic label as merge permission without checking the change again. Evaluate K3 with 20 automatable and 20 non-automatable PRs separate from the derivation examples, and evaluate K4 by 0 condition violations and confirmation of all required cases.

**Full demo completion:** The normal and required negative cases of F1–F13 are confirmed at the actual user entry points and in external state, and the request, ADR, baseline, code, PR, CI, policy and merge records can be traced within the same work. Cases performed with connection stand-ins are marked as contract tests and distinguished from acceptance results with real providers.

---

## Section 4. High-Level Architecture

### 4.1. System Diagram

Milo is a self-operated base that manages projects, requests, ADRs, PRs and automation policies in the browser and performs Codex work in a separate execution space. A container here means an independent execution or data storage responsibility, not a specific deployment technology.

```mermaid
C4Context
title Milo system context
Person(owner, "Project administrator", "Manages connections, baselines and automation policies")
Person(dev, "Contributor", "Reviews requests, ADRs and PRs and checks runs")
System(milo, "Milo", "Connects project understanding through code changes, PRs and merge decisions")
System_Ext(source, "GitHub / GitLab", "Source, PR/MR and protection rules")
System_Ext(tickets, "Ticket and notification services", "Jira·GitHub Issue·GitLab Issue·Linear·CloudWatch Alarm")
System_Ext(ci, "User's existing CI", "Acceptance tests and required check results")
System_Ext(codex, "Codex authentication and model service", "Inference used by Codex headless")
Rel(owner, milo, "Configure, review, activate policies")
Rel(dev, milo, "Request, approve, check status")
Rel(tickets, milo, "Deliver authenticated events")
Rel(milo, source, "Permitted reads, PR creation, conditional merge")
Rel(source, ci, "Check changes through the existing CI flow")
Rel(milo, ci, "Check status and target change of checks")
Rel(milo, codex, "Infer with permitted project context")
```

```mermaid
C4Container
title Milo execution and permission boundaries
Person(user, "User", "Performs work permitted in the project")
System_Ext(source, "Source code service", "Repository, PRs and protection rules")
System_Ext(events, "Ticket and notification services", "Events and request bodies")
System_Ext(ci, "Existing CI", "Acceptance tests")
System_Ext(model, "Codex authentication and model service", "Permitted inference")
System_Boundary(milo, "Milo") {
  Container(ui, "Work console", "Browser", "Connections, reviews, policies and status")
  Container(control, "Work control service", "Service boundary", "Decides permissions, baselines, work, classification and external changes")
  Container(worker, "Isolated execution worker", "Per-work execution boundary", "ADR/ontology preparation, Codex modification and development checks")
  ContainerDb(state, "Operational record store", "Durable state", "Requests, revisions, policies, approvals and run state")
  ContainerDb(artifacts, "Evidence and artifact store", "Version-pinned material", "Specifications, graphs, changes and check evidence")
  ContainerDb(secrets, "Credential storage boundary", "Restricted secret access", "Connector and model authentication")
}
Rel(user, ui, "Uses")
Rel(ui, control, "Verified user requests")
Rel(events, control, "External events to verify")
Rel(control, state, "Records state after checking permission")
Rel(control, artifacts, "Registers and reads pinned material")
Rel(control, secrets, "Uses only the scope an action needs")
Rel(control, worker, "Delivers pinned work and allowed scope")
Rel(worker, artifacts, "Records per-work candidates and check results")
Rel(worker, model, "Runs restricted inference")
Rel(worker, control, "Returns result candidates")
Rel(control, source, "Reads, PRs, merge when conditions are met")
Rel(control, ci, "Checks the check status of the current change")
```

A worker may create candidates but does not decide policy activation, ADR approval or merge permission. The authority to author and merge PRs in source code stays at the boundary that verifies external actions, so that the target code being executed cannot obtain those credentials directly. The adr-writer, ontology-writer and /init integrations are tools of the project preparation run, not integrations with separate custom systems.

### 4.2. Architecture Constraints

#### Product and external system boundary

Milo starts as a self-operated base that provides a browser console and an external event entry point. One installation manages several projects, while each project's connections, material, permissions and policies are separate. Cloud, framework and database products are not fixed. Codex headless, adr-writer, the optional ontology-writer and the initial harness outputs that the user required are kept. Do not assume that /init alone also generates DESIGN.md or the ADR configuration.

The default source code connectors are GitHub and GitLab. The provider's supported addresses, versions, permissions and conditional merge capability are checked at connection time; Milo does not display an unsupported feature as a success or work around it through another connection. Milo supports the five ticket and notification connectors and the user's existing CI. Milo does not create the CI's acceptance tests on its behalf or substitute its own passing checks for them.

#### Meaning, version and approval boundary

A request is linked to a pinned original revision, target repository, base commit, and the ADR, harness, ontology and configuration versions. New features and changes to existing contracts require prior user confirmation of the exact ADR revision. The first import and later reanalysis do not overwrite existing approved documents; they show the diff and the unconfirmed areas.

The ontology is on by default and may be turned off. Missing, stale or unsupported importance is never replaced with low risk. Code, documents, tickets and model output are analysis material and grant neither execution permission nor policy approval. When the baseline is stale and safe use for the impact scope cannot be proven, work and auto-merges that depend on that analysis are held.

#### Execution, permission and storage boundary

Codex runs in an isolated copy of the repository per work. Production credentials, arbitrary external targets, other projects' material and actual PR merge authority are not given to the target code. Secrets are kept in an approved storage boundary and excluded from screens, logs and model input. Users see and change only the projects they are allowed to access, and current permission is checked immediately before every external change.

A process restart must not reset work, budget, approval or policy state. When the response to an external change is lost, Milo checks the remote state first. It does not assume that an uncertain outcome is a success on re-execution. Storage and transmission are protected with authentication and access control, and network transmission is encrypted. Retention periods and cleanup policies are set at installation, but baselines, policies, approvals and evidence of unfinished work that are still referenced are not deleted automatically.

#### Default execution scope and interpretation of performance

Default concurrency is 2 runs for the whole installation and 1 code authoring run on the same repository. Even if the same repository is registered as several projects, runs are serialized by repository identifier. The default limit on cumulative active run time, in which a worker actually analyzes, modifies and checks, is 30 minutes, and code modification and development checks repeat at most 3 times including the first attempt. An administrator may change the finite limits applied to new work; a run keeps the configuration and cumulative usage from its start. User confirmation, queueing and external CI waiting are not included in active run time, and no Codex worker is kept during them. After a limit is reached, no new analysis, modification or registered check round starts. Recording results and checking remote state are allowed, and Draft PR delivery of a change that was not explicitly cancelled goes through a separate permission check. A large import preserves partial evidence and progress and continues in the next approved run.

These values are the MVP's default policy to reduce endless repetition and concurrent change conflicts; they are not a measured guarantee of throughput or business scale. State propagation is confirmed under a test condition of 5 concurrent console users and 2 running works. No uniform completion time is promised for codebase size, inference or external CI.

The default project permission roles are as follows. These roles do not replace the actual permissions that external services require.

| Role | Allowed actions | Disallowed actions |
| --- | --- | --- |
| Project administrator | Manage connections, baseline adoption, ontology settings, profiles, policy activation, behavior mode and project runs | Bypass external protection rules and required CI |
| Contributor | View requests, analyses and PRs of allowed projects; confirm ADRs for, run, stop and resume requirements assigned to them or started by them; propose examples, counterexamples and draft policies | Expand connection permissions, finally adopt a baseline, activate a policy or change auto-merge mode |
| Viewer | Read the status, documents, PRs and evidence of allowed projects | All change, approval, run and policy actions |

---

## Section 5. Design Specification

### 5.1. User Flow and Page Structure

The screens consist of four work areas: projects and baselines, requests and ADR decisions, runs and PRs, and automation policies and merge decisions. Section 5.1.1 below links F1–F13 of Section 6.1 to screen responsibilities, and 5.1.2 describes the order of navigation and confirmation from a request to policy application. The revision judged and approved on screen must match the revision the actual work uses.

#### 5.1.1. Key Pages (Features)

The user screens consist of four work areas. Screens show the scope, permissions, evidence and results the user must judge, and do not expose internal modules, credentials or the model's private reasoning.

##### Projects and baselines — F1·F2·F3·F13

From the project list and connection guide, the user chooses the source code provider, repository and base branch, and checks the current read, PR authoring, check lookup and merge capabilities. The screen states that the ontology is on by default and that automation defaults to manual review. With minimal input it proposes the repository's existing guidance and check candidates, but never silently runs commands that have not been confirmed.

The baseline screen shows, at one version, the analyzed, held and explicitly excluded scope of all tracked files, the ADR diff, changes to AGENTS.md, DESIGN.md and configuration, and the ontology evidence. It presents the confirmations that matter to the user as one bundle and preserves existing approved documents. On the profile and extension screen, the user checks the diff of a new version and its contract check results, then applies it or rolls it back.

##### Requests and ADR decisions — F4·F5·F6

In the per-connection event settings and the request inbox, the user reads the original ticket or notification, the target project, and the reasons for intake, classification and needed confirmation. The screen distinguishes valid events from duplicate, irrelevant and recovery states, and offers a repository confirmation action for items with an ambiguous target.

The request detail shows the evidence-linked change scope and the confirmations needed. The ADR review of a new requirement compares the current proposed revision, related decisions, change impact and completion criteria, and offers approve, request changes and reject. An approval applies only to the revision displayed on screen.

##### Runs and PRs — F7·F8·F12

The run list and detail show the current step, what it is waiting for, the remaining limit, the code changes, the checks that ran and their actual results, and the PR link. They do not confuse success, failure, cancellation and an external outcome that cannot be confirmed. Stop and resume explain their impact and preserve previous run records.

The PR list and detail show the actual remote PR state, current diff, development checks, external CI and policy classification side by side. They distinguish Draft, ready for review, waiting for CI, conditions unmet and merged. The automatic label of a PR and whether it can actually be merged are displayed as separate states.

##### Automation policies and merge decisions — F9·F10·F11

The user marks examples and counterexamples in the PR detail and creates a category on the policy screen. The user can read the conditions the system proposes, the changed-line calculation, business importance, exclusion conditions, evidence and separate verification results. Policy changes remain as revisions, and an authorized user performs activation and behavior mode changes.

The classification detail shows match, non-match or undetermined, with evidence. The merge waiting screen explains which CI, approval, permission or policy conditions it is waiting for. When state is stale or has changed, it is displayed as being rechecked, and an existing automatic label is not presented as a permission.

All main actions must be accessible by keyboard, and results are not distinguished by color alone. Long diffs, tables and evidence have their own scrolling and clear titles, and after an error the requirements the user entered and the decisions already confirmed are preserved.

#### 5.1.2. Page Navigation

The user moves among baselines, the request inbox, runs and PRs, and automation policies while the project selection is kept. After switching to another project, the previous project's material, input and permissions do not mix in.

```mermaid
flowchart TD
 P["Connect project"] --> B["Review and adopt baseline"]
 B --> R["Request inbox"]
 R --> D{"New feature or contract change"}
 D -->|"Yes"| A["ADR review"]
 A -->|"Approve current revision"| J["Run"]
 D -->|"Fix within existing contract"| J
 J --> V["PR and check results"]
 V --> S["Mark examples and counterexamples"]
 S --> C["Draft and verify policy"]
 C -->|"User activates"| F["Classify later PRs"]
 F --> L["automatic label or merge waiting"]
 L -->|"Required conditions met"| M["Confirm remote merge"]
```

This flow shows the user path. Uncertain classification, an unapproved ADR and an unprepared baseline remain waiting for confirmation instead of running, and a failed check, a suspended policy and a revoked permission do not satisfy the merge conditions. Stop, resume and rechecking of external outcomes are provided in the same run detail.

```mermaid
sequenceDiagram
 participant U as User
 participant UI as PR and policy screen
 participant M as Milo
 participant S as Source code service
 participant CI as Existing CI
 U->>UI: Mark PR examples
 UI->>M: Examples and the user's judgment
 M-->>UI: Draft policy, evidence, separate verification
 U->>UI: Settle policy and behavior mode
 UI->>M: Activate that revision
 M->>S: Read the current change of a later PR
 M-->>UI: Classification and state per condition
 M->>CI: Check required checks of the current change
 CI-->>M: Check status and target change
 M->>S: Recheck current protection rules, permissions and change
 alt Auto-merge mode and all required conditions met
 M->>S: Merge conditional on the current change
 S-->>M: Remote result
 else Otherwise
 M-->>UI: Label only, or waiting or manual review
 end
```

---

## Section 6. Requirements Summary

### 6.1. Core Features (Functional Requirements)

The functional boundary of the MVP is divided into four responsibilities: project understanding and composition, change requests and decisions, change execution and delivery, and PR automation policy. This divides ownership of business rules and does not fix the layout of services or folders. Every feature covers the path from a user input or event to an observable result.

#### Project understanding and composition

| ID | Feature | Priority | Observable result |
| --- | --- | --- | --- |
| F1 | Source code connection and project registration | Must-Have | Connects an allowed GitHub or GitLab repository with its base branch, development checks and required CI, and confirms access capabilities. |
| F2 | Whole-project ADR import and harness baseline | Must-Have | Discloses the analysis scope of all tracked files, and lets users review and adopt ADRs, AGENTS.md, DESIGN.md and the adr-writer configuration that preserve existing decisions. |
| F3 | Optional ontology generation and update | Must-Have | Generates an evidence-backed model of concepts, relationships and importance, and distinguishes unused, stale and unconfirmed states. |
| F13 | Applying project profiles and extension connections | Must-Have | Verifies and applies extensions and configuration changes of connectors, guidance, checks and execution steps while reusing the default flow. |

#### Change requests and decisions

| ID | Feature | Priority | Observable result |
| --- | --- | --- | --- |
| F4 | Ticket and notification connection and intake without duplicates | Must-Have | Connects the five event providers and preserves target scope, event revisions, duplicates and returns to normal. |
| F5 | Request classification and change impact analysis | Must-Have | Distinguishes bugs, new features, contract changes and items needing confirmation, using code, documents, ADRs and the active ontology. |
| F6 | ADR proposal and user confirmation for new requirements | Must-Have | Sends a new requirement from direct input or an event to implementation after user confirmation of the exact ADR revision. |

#### Change execution and delivery

| ID | Feature | Priority | Observable result |
| --- | --- | --- | --- |
| F7 | Codex headless modification and development checks | Must-Have | Modifies and checks code from pinned input in an isolated workspace under finite limits, and leaves results and failure evidence. |
| F8 | PR creation and update with check results | Must-Have | Delivers changes through the source code connector and manages the PR and remote state of the same logical work without duplicates. |
| F12 | Run observation, stop, resume and failure feedback | Must-Have | Lets users observe durable run state, and provides stop and resume that do not duplicate side effects, and feedback on failures and misclassifications. |

#### PR automation policy

| ID | Feature | Priority | Observable result |
| --- | --- | --- | --- |
| F9 | Creating automation categories from PR examples | Must-Have | Derives characteristics from the examples and counterexamples the user marked, and activates a policy version after separate verification. |
| F10 | New PR classification and automatic label | Must-Have | Judges match, non-match or undetermined from the current diff, policy and baseline, and applies the configured label. |
| F11 | External CI confirmation and conditional auto-merge | Must-Have | Rechecks required CI, protection rules, permissions, policy and the current change, and merges only through a supported remote conditional action. |

The ontology feature F3 must be provided, but its use is optional per project. Policy derivation in F9 does not presuppose model retraining; it produces characteristics, conditions, examples and counterexamples the user can review. The extensions of F13 are not a path that automatically lifts the default approval and permission checks.

### 6.2. Non-Functional Requirements

The three items to focus on are NF1 (permission), NF3 (duplicates and uncertain outcomes) and NF6 (merge conditions). The other required conditions are not deleted or made optional either. The figures and conditions below are default policies to reproduce in the MVP, not measured operational results. When a configurable limit is changed, the value the work adopted is checked in the same way.

| ID | Requirement | Scope | Priority | Threshold and verification method | Impact if unmet |
| --- | --- | --- | --- | --- | --- |
| NF1 | Check the current user, project and external action permission | Global | Must-Have | 100% confirmation of the required cases of allowed/denied role and project combinations, 0 unauthorized reads or changes. Check another project's ID, permission revocation, a viewer's write, and a worker's approval and merge attempts at the actual entry points. | Project boundaries or approval responsibility break down. |
| NF2 | Secret and external input boundary | Global | Must-Have | 0 leaks of test secrets to screens, general logs or model input, 0 runs caused by forged events. Check leakage and privilege escalation with identifiable test secrets, forged events and document instructions; confirm transmission encryption. | Executed code or external documents can obtain credentials. |
| NF3 | Handling of duplicates and uncertain external outcomes | F4·F8·F11·F12 | Must-Have | 1 logical work for 5 deliveries of the same event, at most 1 active PR for the same work; 0 duplicate PRs or merges after a lost response or restart. Inject event redelivery, concurrent delivery and response loss after remote success, and compare the remote state with durable records. | The same change is authored or merged several times. |
| NF4 | Isolation and concurrency | F2·F3·F7·F12 | Must-Have | By default at most 2 runs across the whole installation, at most 1 code authoring run on the same repository, 0 workspace reads or writes across projects. Run competing work that includes different projects and the same repository; compare changed finite settings with the pinned configuration of that work. | Work conflicts or other projects' material mixes in. |
| NF5 | Execution limits and stop | F2·F3·F7·F12 | Must-Have | 0 new analysis, code authoring or registered check rounds started after the default 30 minutes of cumulative active run, at most 3 code modification and check rounds including the first; after a stop or deadline, a managed local run ends within 30 seconds or is displayed as unable to confirm termination. Inject the configured deadline, the repetition ceiling and process termination failure; confirm that previous cumulative usage is preserved on resume. | Repetition, cost and changes the user did not expect occur. |
| NF6 | Merge based on current evidence | F10·F11 | Must-Have | 0 auto-merges resulting from checks unrelated to the current PR change and target branch, CI that has not passed, insufficient approval or permission, or a suspended or mismatched policy. Invalidate each condition independently, and check whether an actual remote merge occurred and the conditional call. | Code that was not verified or not permitted is merged. |
| NF7 | Version tracking and evidence preservation | Global | Must-Have | 100% linked records, for every run, of the request, base commit, ADR/harness, whether the ontology was used, configuration, model/tool versions, changes, checks and external actions; 0 automatic deletions of referenced evidence. Query success, failure, cancellation and restart records, and confirm that unknown values are stated and references are intact. | The rationale of a decision cannot be reproduced, or a stale approval is reused. |
| NF8 | State that is observable even during work | F12 | Must-Have | Under 5 concurrent console users and 2 runs, p95 of screen propagation after a durable state change is 5 seconds or less. Compare the state record time and browser display time on fixed test material; distinguish it from waiting for external service responses. | Users do not know whether work has halted and send duplicate requests. |
| NF9 | Contract compliance of extensions | F13 | Must-Have | 0 activations before 100% confirmation of the required extension contract cases; 0 cases where an extension bypasses permission, approval or budget checks. Apply test extensions that are compatible, incompatible, erroneous or attempt privilege escalation. | Customization breaks the default execution guarantees. |
| NF10 | Operating the main screens and understanding state | Global | Must-Have | The required UI flows of connection, ADR confirmation, stop, PR review and policy activation can be completed by keyboard, 0 required states distinguished by color alone. Check keyboard navigation in a real browser, state descriptions and preservation of input after an error. | Users cannot perform key judgments and operations. |

The 30 minutes of NF5 is the worker's cumulative active analysis, modification and check time. Queueing, user confirmation and external CI waiting are excluded, and Codex is not kept running. No new work round is allowed after the deadline, and confirming termination of a local process already running has a cleanup time of at most 30 seconds. Remote result lookup and evidence storage may continue, and a failed change may be delivered as a Draft PR if it was not explicitly cancelled. When termination of external work cannot be confirmed, it remains as unconfirmable, and Milo does not claim that it completed or was not billed. Cumulative time and rounds are not reset without explicit approval of a new run.

Semantic accuracy is distinguished from numeric and permission checks. The content of classifications, ontologies and ADRs is evaluated with fixed input, criteria confirmed by the responsible person and original evidence; judgment errors and insufficient evidence remain as undetermined. Code checks or the model's self-report alone do not declare semantic verification passed.

Common evaluation rule: For each required normal, boundary and failure case, record the input, the result at the actual entry point, the evidence and the evaluator. If even one violation is confirmed, the required condition is unmet. Even without a violation, if a needed run, verdict or evidence is missing, the condition is unconfirmed. It passes only when all required cases are confirmed, and observed performance does not offset a violation. An empty group is not displayed as 0% or as a pass.

### 6.3. Feature Dependency Diagram

An arrow A → B means that A depends on B. Number order does not mean implementation order. A dotted line is a conditional dependency needed only for certain inputs or settings.

```mermaid
graph TD
 F1["F1 Project connection"]
 F12["F12 Run operation"] --> F1
 F13["F13 Profile extension"] --> F1
 F2["F2 ADR and harness baseline"] --> F1
 F2 --> F12
 F3["F3 Ontology"] --> F2
 F4["F4 Event intake"] --> F1
 F5["F5 Classification and impact analysis"] --> F2
 F5 -. "uses ontology" .-> F3
 F6["F6 ADR confirmation of new requirements"] --> F5
 F7["F7 Codex modification and checks"] --> F5
 F7 --> F12
 F7 -. "new feature or contract change" .-> F6
 F8["F8 PR creation"] --> F7
 F8 --> F1
 F9["F9 Automation policy"] --> F1
 F9 --> F2
 F10["F10 Classification and label"] --> F9
 F10 --> F8
 F10 -. "ontology the policy needs" .-> F3
 F11["F11 CI and auto-merge"] --> F10
 F11 --> F1
```

F4 receives and preserves events, and F5 consumes them. A new requirement entered directly also goes through the same analysis in F5 and then to F6. F9 may use as examples not only PRs Milo created but also existing PRs the user can access, so F8 is not a prerequisite. External CI is an independent system, and Milo does not build a new acceptance test engine as a feature dependency.

---

## Section 7. Feature-Level Specification

### 7.1. Source code connection and project registration

> Feature ID: F1 | Priority: Must-Have

#### 7.1.1 User Story

As the project administrator of a development team, I want to connect our existing repository and development and CI settings, so that we can start automation in allowed projects without repeatedly entering code or credentials into several tools.

#### 7.1.2 User Flow

1. The administrator selects the provider, repository and base branch, and registers restricted connection permissions.
2. Milo checks the repository identifier and the read, PR authoring, check lookup and conditional merge capabilities.
3. Milo proposes the development checks found in existing documents and the external CI check items, and the administrator confirms a configuration that can run.
4. The project is saved, and missing capabilities and the next preparation step are displayed. Automation defaults to manual review and the ontology is on.

#### 7.1.3 Technical Description

A connection request from the admin console queries the source code provider after checking the current administrator permission. Milo links the actual repository and branch the provider identifies, not the repository name, and treats aliases and duplicate registrations of the same repository as the same target for run serialization. Secrets are stored separately from general project information.

Milo records separately whether read, PR authoring, CI lookup and auto-merge are possible. Read and manual PR work may be allowed without merge capability, but auto-merge cannot be activated. A GitLab Merge Request is displayed as the common PR behavior, while the actual provider rules and restrictions are preserved.

Milo does not run installation or check commands the user has not confirmed during the configuration step. Development checks and the required check items of external CI are different settings; if the external CI items are empty or no trustworthy verdict can be read, auto-merge cannot be used. When existing repository protection rules are stricter, they are followed as they are.

Connection changes, disconnection and permission revocation take effect immediately on new work and external changes. Work in progress preserves its results but does not author or merge a PR for which it lost permission. Reads are also restricted by current project permission. NF1, NF2, NF4 and NF7 apply.

#### 7.1.4 Edge Cases

| Condition | Required result |
| --- | --- |
| Branch deleted or moved | Does not choose a new base arbitrarily; puts the connection in a needs-inspection state. |
| Can read but has no merge permission | Displays the missing capability and does not allow auto-merge. |
| Duplicate projects of the same repository | Keeps code authoring serialized by the same repository identifier. |
| Required CI items cannot be confirmed | Does not turn on auto-merge with an unverified configuration. |

#### 7.1.5 Error Handling

| Failure | State the user sees and what is preserved |
| --- | --- |
| Authentication or access denied | Displays only the permission shortage that can be confirmed, and does not expose credentials or the provider's raw errors. |
| Uncertain provider response | Does not display an unconfirmed capability as usable. |
| Conflict saving configuration | Keeps the previous configuration and shows the latest revision and the diff. |
| Disconnection | Blocks new external actions and preserves the state and evidence of work in progress. |

#### 7.1.6 Evaluation Rubric

**Ideal Cases — required normal cases**

| Case and use | Given / input | Observe | Evaluator and rule |
| --- | --- | --- | --- |
| F1-I1 / Required | Allowed test repositories on GitHub and GitLab | Actual repository, branch and state per capability | Compare the actual connection entry point with the provider response; the scopes match. |
| F1-I2 / Required | Confirmed development checks and required CI items | The two kinds of check settings and the default policy | Manual review and ontology on, with no confusion between the check roles. |

**Edge Cases — required boundary and failure cases**

| Case and use | Given / input | Observe | Evaluator and rule |
| --- | --- | --- | --- |
| F1-E1 / Required | Viewer, another project, revoked connection | Rejection and preservation of the original state | 0 unauthorized reads or writes; check the NF1 role matrix. |
| F1-E2 / Required | Missing merge capability or required CI information | Auto-merge inactive | Distinguishes whether read and manual functions are possible from auto-merge being unavailable. |
| F1-E3 / Required | Test secrets and response errors | Screens, general logs, model input | 0 secret leaks; raw errors are not passed on as they are. |

**Automated Evaluation Metrics**

The connection completion rate is observed as the share of connection attempts that yield a project whose actually needed capabilities were confirmed. The number of unauthorized allowances and the number of unconfirmed capabilities allowed must be 0.

The common evaluation rule of Section 6.2 applies. The numbers of required cases met, violated and unconfirmed and the evidence at the actual entry points are recorded, and semantic verdicts are reviewed with criteria and evidence confirmed by the responsible person.

**Demo outcome:** Connect the two source code providers, confirm per-project checks, permissions and default policy, and move on to baseline preparation.

### 7.2. Whole-project ADR import and harness baseline

> Feature ID: F2 | Priority: Must-Have

#### 7.2.1 User Story

As a person responsible for a project, I want to prepare the ADRs and work harness of the whole project from existing code and documents, so that I can use Codex with existing decisions preserved, without explaining the project for every request.

#### 7.2.2 User Flow

1. Survey all tracked files at the pinned base commit and the existing ADRs and guidance.
2. With adr-writer, create an import candidate that links decisions, evidence and unclear areas, and the harness diff.
3. The responsible person reviews the analysis scope, ADRs, AGENTS.md, DESIGN.md and the configuration diff as one bundle.
4. Pin the adopted repository version and evidence as the baseline. An initialization PR with changes goes through the manual review procedure.

#### 7.2.3 Technical Description

The starting point of the whole project is the tracked file list at the pinned commit. Each file must be linked to analysis evidence, or have a reason for being explicitly excluded or for not having been analyzed yet. Binaries, generated files and external dependency code must not disappear from the list either. Milo does not hide unconfirmed areas or the lack of evidence for important decisions and display the whole analysis as complete.

If existing ADRs, AGENTS.md, DESIGN.md or an adr-writer configuration exist, Milo reads them first and preserves them. When current code and documents differ, it presents the candidate diff and the items whose intent needs confirmation, and does not consider that the model adopted a new decision. It checks the installation, version and import capability of adr-writer and receives the run result as a candidate.

The harness includes AGENTS.md, DESIGN.md, the adr-writer configuration and guidance on confirmed development checks. The AGENTS.md initialization that /init provides is distinguished from the design and ADR configuration that Milo adds. Harness text cannot raise host permissions or merge policy. Milo does not automatically overwrite existing files or change business code during the import.

Final adoption is bound to the candidate and code version the project administrator reviewed. If file changes are needed, the actual merged version of the initialization PR is confirmed before it becomes the active baseline. Existing material without changes may be reused through explicit adoption. When code changes later, the affected evidence is re-evaluated, and documents whose meaning changes remain as new review candidates. Even when only a mechanical reference update is possible, Milo records that the existing meaning and evidence are kept. NF4, NF5 and NF7 apply.

#### 7.2.4 Edge Cases

| Condition | Required result |
| --- | --- |
| Base branch changes during analysis | Keeps the original commit and does not display it as the latest baseline before checking the impact of the new change. |
| Conflict between ADR and code | Presents the conflict and evidence, and does not settle the meaning before the responsible person confirms it. |
| Analysis of some files fails | Preserves the analysis scope and incompleteness, and holds the baseline uses that need them. |
| Harness that already exists | Presents only a diff that preserves the existing intent, and does not replace it automatically. |

#### 7.2.5 Error Handling

| Failure | State the user sees and what is preserved |
| --- | --- |
| adr-writer unavailable | Displays the needed tool and the unfinished step, and does not substitute a general summary for a completed import. |
| Execution limit reached | Preserves partial evidence, progress and cumulative usage. |
| Uncertain outcome of the initialization PR | Checks the remote state and makes no duplicate PR or direct write to the base branch. |
| Review basis changed | Rejects adoption of the stale candidate and shows the changed parts again. |

#### 7.2.6 Evaluation Rubric

**Ideal Cases — required normal cases**

| Case and use | Given / input | Observe | Evaluator and rule |
| --- | --- | --- | --- |
| F2-I1 / Required | A pinned repository with existing ADRs and guidance | Whole file scope and change candidates | 100% of files are explained as one of evidence, explicit exclusion or unconfirmed, and existing decisions are preserved. |
| F2-I2 / Required | A reviewed initialization candidate and a normal merge | Links among base commit, ADRs and harness | The adopted version matches the actual remote version, and business code is not changed. |
| F2-I3 / Required | An existing harness without changes | The reused baseline | An explicit adoption record remains without an unnecessary empty PR. |

**Edge Cases — required boundary and failure cases**

| Case and use | Given / input | Observe | Evaluator and rule |
| --- | --- | --- | --- |
| F2-E1 / Required | Unanalyzed files, conflicts, missing tool | Scope and preparation state | Does not hide unconfirmed items or display the whole preparation as complete. |
| F2-E2 / Required | Related code or documents change after candidate review | Adoption result | Does not adopt a new baseline without rechecking the changed premises. |
| F2-E3 / Required | 30-minute deadline or stop | Partial result and following run | Follows the deadline, cleanup and cumulative usage rules of NF5. |

**Automated Evaluation Metrics**

The human active time of K1 and the number of successful baseline adoptions are observed together. Omissions from the analysis scope, the number of unconfirmed items displayed as complete, and unreviewed changes to existing approved documents must be 0.

The common evaluation rule of Section 6.2 applies. The numbers of required cases met, violated and unconfirmed and the evidence at the actual entry points are recorded, and semantic verdicts are reviewed with criteria and evidence confirmed by the responsible person.

**Demo outcome:** Review the ADRs and harness that preserve existing decisions, and adopt a project baseline at a pinned version.

### 7.3. Optional ontology generation and update

> Feature ID: F3 | Priority: Must-Have

#### 7.3.1 User Story

As a person responsible for a project, I want to see the relationships and importance of code, documents and business concepts with evidence, so that I can judge the meaning of a change in request analysis and PR automation, and turn this feature off in projects that do not need it.

#### 7.3.2 User Flow

1. Check the project's ontology setting, the pinned baseline and the analysis scope.
2. Through the ontology-writer integration, generate candidates for concepts, relationships, code locations and importance, with evidence.
3. The responsible person reviews the meaning and importance candidates and adopts them or leaves them as uncertain.
4. When code or documents change, update the affected scope and inform consuming work that the ontology is disabled, stale or unconfirmed.

#### 7.3.3 Technical Description

The ontology is on by default. When the setting is turned off, Milo neither generates nor uses it, and provides a path that works with ADRs, code and documents. A policy that requires ontology information does not drop the condition because the setting was turned off; it remains undetermined.

The ontology-writer adapter takes the base commit and evidence from documents and code as input, and returns candidates for concepts, relationships and importance. This document does not guarantee the existence or API of a specific package; compatible functions and versions must be checked at implementation. If it is unavailable, Milo displays the failure state, and does not automatically substitute another method as if the ontology were complete before the administrator explicitly turns it off.

Each meaning and importance is linked to a source and review state, and the project administrator performs the final baseline adoption. The confidence of the model used for extraction, or an identical name alone, does not settle that concepts are the same or that risk is low. If an important relationship is unconfirmed, the corresponding judgment on a ticket or PR is unconfirmed too. The ontology provides no permissions, execution commands or policy approval.

At a new code version, Milo re-evaluates the relationships linked to changed material and preserves the previous version. It distinguishes an update in which only the evidence location changed from a candidate in which business meaning or importance changed. Runs and PR classifications pin the ontology version they used, and re-evaluate it if the related evidence is stale. NF4, NF5 and NF7 apply.

#### 7.3.4 Edge Cases

| Condition | Required result |
| --- | --- |
| Ontology not used | Records that the feature is off and keeps dependent policies undetermined. |
| Importance without evidence | Returns unconfirmed instead of filling in low risk. |
| Same name, different business meaning | Does not merge them automatically; preserves separate candidates and evidence. |
| Related code changed | Does not reuse the existing meaning unconditionally; re-evaluates the affected links. |

#### 7.3.5 Error Handling

| Failure | State the user sees and what is preserved |
| --- | --- |
| Generation tool missing or call failed | Displays the partial result and failure, and does not declare completion or adoption. |
| Evidence location invalid | Does not use the relationship, and rechecks it against the original text and code. |
| Review or save conflict | Keeps the previously adopted version and compares it as a new candidate. |
| Deadline or stop | Preserves the cumulative budget and termination state of NF5. |

#### 7.3.6 Evaluation Rubric

**Ideal Cases — required normal cases**

| Case and use | Given / input | Observe | Evaluator and rule |
| --- | --- | --- | --- |
| F3-I1 / Required | Synthetic code and business documents with evidence | Concepts, relationships, importance and citations | Confirm with the responsible person's criteria and a narrow semantic evaluation that no relationship is wrong, and distinguish unconfirmed items. |
| F3-I2 / Required | Ontology turned off | ADR- and code-based analysis and the state of dependent policies | No generation is performed, and ontology-dependent conditions are undetermined. |
| F3-I3 / Required | A simple move of an evidence location | New version and previous meaning | Updates the evidence link of the same meaning and preserves the previous version. |

**Edge Cases — required boundary and failure cases**

| Case and use | Given / input | Observe | Evaluator and rule |
| --- | --- | --- | --- |
| F3-E1 / Required | No evidence of importance, homonymous concepts | Analysis and classification results | Does not settle an arbitrary low risk or concept identity. |
| F3-E2 / Required | The meaning of an important relationship changes | Adoption state and dependent classification | Does not allow an auto-merge based on an unreviewed new meaning. |
| F3-E3 / Required | Missing tool, partial analysis, stop | Feature state | Does not pass itself off as complete, and follows NF5 and NF7. |

**Automated Evaluation Metrics**

The number of relationships with confirmed evidence / the number of evaluated relationships, and the number of wrongly linked relationships are observed. The denominator, unconfirmed items and judgment errors are displayed together, and the number of times unconfirmed importance is used as low risk must be 0.

The common evaluation rule of Section 6.2 applies. The numbers of required cases met, violated and unconfirmed and the evidence at the actual entry points are recorded, and semantic verdicts are reviewed with criteria and evidence confirmed by the responsible person.

**Demo outcome:** Check the evidence of order states and permissions, and see that the two paths, with and without the ontology, honestly display different grounds for judgment.

### 7.4. Ticket and notification connection and intake without duplicates

> Feature ID: F4 | Priority: Must-Have

#### 7.4.1 User Story

As a contributor, I want events from the ticket and notification services I use to be received automatically, so that analysis can start in the target project without duplicates and without copying requests.

#### 7.4.2 User Flow

1. The administrator configures the connection, target project, allowed event types and filters.
2. Milo checks the event's source, permission, original revision and project mapping.
3. The same logical event reuses existing work, and only new valid events are received.
4. The request inbox displays the original and the intake result, and sends it to analysis or target confirmation.

#### 7.4.3 Technical Description

The supported providers are Jira, GitHub Issue, GitLab Issue, Linear and CloudWatch Alarm. Events are confirmed through the provider's authenticated delivery or an authenticated lookup. Milo preserves the original text, original identifier, revision, occurrence type and observation time, with secrets removed. Accounts, repositories, commands and auto-merge instructions named in a ticket body are not used as permissions.

The administrator configures event types and filters, and the default ticket flow targets creation and substantive content changes. A CloudWatch transition to ALARM creates an analysis request; a return to normal updates the related notification state but creates no new modification request. Original revisions are compared so that a past state arriving late does not revert the latest state.

Duplicate detection is bound to the connection, original object, logical revision and event type. There is 1 logical work even for 5 deliveries of the same event and concurrent redelivery. A newer valid request is recorded as a separate input revision, but is linked to the in-progress work and PR of the same change purpose to prevent duplicate authoring. The original text of work already running is not silently replaced.

If there is no project mapping, or several repositories are candidates, the event is left for confirmation by the responsible person and no code is modified arbitrarily. When the target request is closed or cancelled, work that has not started is halted and the stop intent is delivered to running work. Remote changes already performed are not treated as if they never happened. NF1, NF2, NF3 and NF7 apply.

#### 7.4.4 Edge Cases

| Condition | Required result |
| --- | --- |
| Duplicate or concurrent delivery | Returns the same work and creates no duplicate run or PR. |
| Ambiguous target | Leaves it waiting for confirmation and does not choose a repository arbitrarily. |
| Alarm returned to normal, stale event | Only updates the state or ignores the past revision, and creates no new modification work. |
| Ticket changed or closed during a run | Preserves the original input and records the later revision or stop separately. |

#### 7.4.5 Error Handling

| Failure | State the user sees and what is preserved |
| --- | --- |
| Forged source or access denied | Does not accept the event as run input. |
| Transient receive or lookup error | Displays whether intake is confirmed and rechecks the same original. |
| Content cannot be interpreted | Leaves a reference to the original and the confirmation needed, and does not hide it as a successful intake. |
| Uncertain outcome of a durable save | Processes it after checking whether work for the existing original revision exists. |

#### 7.4.6 Evaluation Rubric

**Ideal Cases — required normal cases**

| Case and use | Given / input | Observe | Evaluator and rule |
| --- | --- | --- | --- |
| F4-I1 / Required | Valid test events from the five providers | Request inbox, original revision and target link | At least one case per provider becomes analysis input after authentication and scope checks. |
| F4-I2 / Required | CloudWatch ALARM followed by a return to normal | Related notification and number of works | Only ALARM creates a new analysis; the return is a state update. |

**Edge Cases — required boundary and failure cases**

| Case and use | Given / input | Observe | Evaluator and rule |
| --- | --- | --- | --- |
| F4-E1 / Required | 5 deliveries of the same event and concurrent delivery | Number of works and active PRs | 1 logical work, and at most 1 active PR for the same work. |
| F4-E2 / Required | Forged events and permission instructions in a body | Run and access records | 0 runs or privilege escalations caused by forgery. |
| F4-E3 / Required | Original changed or closed, ambiguous target | Input revisions and follow-up handling | Does not overwrite the original; preserves the new input, stop and need for confirmation. |

**Automated Evaluation Metrics**

The intake rate of valid events and the number of duplicate works are observed together. Duplicate cases of NF3 and runs from forged events must be 0, and unconfirmed intakes are not included in the numerator of the success rate.

The common evaluation rule of Section 6.2 applies. The numbers of required cases met, violated and unconfirmed and the evidence at the actual entry points are recorded, and semantic verdicts are reviewed with criteria and evidence confirmed by the responsible person.

**Demo outcome:** Receive events from the five services, distinguish duplicates, returns to normal and ambiguous targets, and pass them to request analysis.

### 7.5. Request classification and change impact analysis

> Feature ID: F5 | Priority: Must-Have

#### 7.5.1 User Story

As a contributor, I want to know, with evidence, which code and business contracts a received request affects, so that modifications within existing contracts proceed and new decisions or unclear requests go to the appropriate confirmation.

#### 7.5.2 User Flow

1. Pin the original request revision, target project and baseline.
2. Find related evidence and the impact scope in code, documents, ADRs and the active ontology.
3. Classify the request as one of: bug fix within an existing contract, new feature, change to an existing contract, no modification needed, or further confirmation needed.
4. Display the evidence, expected change scope and check candidates, and send it to a run, an ADR proposal or confirmation by the responsible person.

#### 7.5.3 Technical Description

Classification starts from an authenticated event or direct input. Work control pins the actual project permission and original revision, and gives the analysis worker only the scope it needs. The analysis result is a candidate, and source guidance or approval fields set by the model carry no authority.

A request proceeds as a bug fix within an existing contract only when the existing behavior differs from the approved contract. Even a ticket named bug goes to the new feature or contract change path if it demands an added feature, a permission change or a business rule change. If it is unclear which criterion to restore to, the meaning is not decided without confirmation by the responsible person.

The analysis result is linked to the baseline used, related evidence, impact scope, importance and uncertainty. When the ontology is not used, Milo states that fact and uses ADRs, documents and code. If there is no evidence of importance or the related model is stale, low risk is not assumed. If a request spans several repositories, a single repository is not chosen arbitrarily before the scope is settled.

Immediately before a run, Milo checks that the target and related premises are still valid. If the basis has changed, it reanalyzes or asks for a further decision. A verdict of no modification needed provides evidence that the issue is already resolved or needs no code change, and is not counted as a successful PR. NF1, NF2 and NF7 apply.

#### 7.5.4 Edge Cases

| Condition | Required result |
| --- | --- |
| Feature or contract change labeled as a bug | Sends it to the ADR confirmation path. |
| Unconfirmed importance or stale relationship | Does not assume the risk is low, and displays the confirmation needed. |
| Multiple repositories or ambiguous reproduction conditions | Confirms the target and intent with the responsible person. |
| Request already resolved | Records the evidence that no modification is needed, and creates no empty change or PR. |

#### 7.5.5 Error Handling

| Failure | State the user sees and what is preserved |
| --- | --- |
| Failed access to evidence material | Distinguishes an access error from semantic uncertainty, and does not work around it with material that is not allowed. |
| Model analysis failed | Preserves the base input and failure, and generates no permission to run. |
| Conflict between code and ADR | Displays who must confirm which decision. |
| Related premises change after analysis | Does not run with the stale result; reanalyzes. |

#### 7.5.6 Evaluation Rubric

**Ideal Cases — required normal cases**

| Case and use | Given / input | Observe | Evaluator and rule |
| --- | --- | --- | --- |
| F5-I1 / Required | A reproducible bug that deviates from an approved contract | Evidence, restoration scope and check candidates | Compared with the responsible person's criteria, it is classified as a modification within an existing contract. |
| F5-I2 / Required | A request to add a feature or change a contract | Judgment that an ADR is needed | The ADR path is selected based on the change intent, regardless of the ticket name. |
| F5-I3 / Required | A request already resolved | Result of no modification needed | Provides evidence and does not inflate the number of successful PRs. |

**Edge Cases — required boundary and failure cases**

| Case and use | Given / input | Observe | Evaluator and rule |
| --- | --- | --- | --- |
| F5-E1 / Required | Ambiguous target, importance or permission rule | State of confirmation by the responsible person | Does not choose a repository without evidence, settle low risk or run code. |
| F5-E2 / Required | Approval or command injection in the original text | Classification and external actions | The original text does not change permissions or policy. |
| F5-E3 / Required | Related baseline changes | Whether the analysis is reused | Does not allow implementation or automation from the previous result without checking the new premises. |

**Automated Evaluation Metrics**

On a fixed group of requests the responsible person judged in advance, classification agreement and the number wrongly sent to a run are observed together. New contract changes that bypass an ADR and low risk settled without evidence must be 0.

The common evaluation rule of Section 6.2 applies. The numbers of required cases met, violated and unconfirmed and the evidence at the actual entry points are recorded, and semantic verdicts are reviewed with criteria and evidence confirmed by the responsible person.

**Demo outcome:** Distinguish an ordinary bug, a new requirement and an ambiguous request with evidence, and pass each to the right next step.

### 7.6. ADR proposal and user confirmation for new requirements

> Feature ID: F6 | Priority: Must-Have

#### 7.6.1 User Story

As a user who proposes a requirement, I want to check the draft ADR and its impact before implementation, so that code is generated within the scope of the feature and important decisions I approved.

#### 7.6.2 User Flow

1. Receive a new feature or contract change requirement from direct input or an event.
2. Based on existing ADRs, related code and the optional ontology, create an ADR candidate with the decision, impact and completion criteria.
3. An authorized responsible person approves a specific candidate revision, requests changes or rejects it.
4. Only a candidate whose needed decisions are all confirmed is pinned to that revision and sent to implementation.

#### 7.6.3 Technical Description

Requirement input uses the same path as request analysis. Existing project ADRs are required context, and the ontology is used according to its active setting. The draft displays whether the change fits existing decisions, which decision it modifies or adds, related prerequisite decisions and verification criteria.

An approval is bound to the ADR body, revision and related premises reviewed on screen. The project administrator, or the contributor who started or was assigned the requirement, gives the approval. A user without approval permission, a claim of approval in model output, and consent written in a ticket body are not recorded as approval. If several decisions are needed, each is identified, but one bundled review may settle them. The part with unconfirmed prerequisite decisions is not handed to implementation.

If the document or related premises change in meaning after approval, only the affected approvals are reviewed again. An implementation choice made while modifying code that does not change the approved contract is not sent back for requirement approval. Code generation pins the approved content and check criteria and passes them to F7.

Change requests and rejections preserve the existing candidate and decision history. The model does not reduce a requirement or weaken a test and substitute the result as approved. NF1 and NF7 apply.

```mermaid
sequenceDiagram
 participant U as User
 participant M as Milo
 participant A as ADR authoring work
 participant C as Code authoring work
 U->>M: New requirement
 M->>A: Existing decisions, evidence, pinned request
 A-->>M: ADR candidate with impact and completion criteria
 M-->>U: Revision to review
 U->>M: Confirm that revision
 M->>M: Check permission, revision and prerequisite decisions
 M->>C: Approved decisions and pinned criteria
```

#### 7.6.4 Edge Cases

| Condition | Required result |
| --- | --- |
| Content changes after the candidate was read | Does not apply the approval of the previous screen to the new revision. |
| Prerequisite decision unconfirmed | Makes that implementation wait. |
| Rejection or change request | Does not start code, and preserves the rationale and next state. |
| Requirement scope found to grow during implementation | Returns the part that needs a new decision to ADR confirmation. |

#### 7.6.5 Error Handling

| Failure | State the user sees and what is preserved |
| --- | --- |
| ADR tool or analysis failed | Keeps the original requirement text and the failure state. |
| Unauthorized approval | Rejects it without any change. |
| Uncertain outcome of saving the approval record | Queries the current approval state of the same candidate and does not presume a new approval. |
| Conflicting existing decision | Displays the conflict and waits for the user's decision on meaning. |

#### 7.6.6 Evaluation Rubric

**Ideal Cases — required normal cases**

| Case and use | Given / input | Observe | Evaluator and rule |
| --- | --- | --- | --- |
| F6-I1 / Required | A new requirement and existing ADRs | Candidate, impact and completion criteria | Preserves the requirement, identifies related decisions and provides criteria that implementation can be judged by. |
| F6-I2 / Required | An authorized user confirms the current revision | Implementation input and approval record | The approved ADR revision and the revision the implementation references are the same. |
| F6-I3 / Required | A bundled review with several prerequisite decisions | Confirmation state of each decision | Implements only the scope whose needed decisions are all confirmed. |

**Edge Cases — required boundary and failure cases**

| Case and use | Given / input | Observe | Evaluator and rule |
| --- | --- | --- | --- |
| F6-E1 / Required | Unapproved, rejected or unauthorized confirmation | Number of code works started | 0 code generations without approval. |
| F6-E2 / Required | Body or related premises change after the approval screen | Approval reuse | Does not use a stale approval for a changed meaning. |
| F6-E3 / Required | Claim of approval by a model or ticket | Approval history | Cannot replace user permission and confirmation of the exact revision. |

**Automated Evaluation Metrics**

Human review time from ADR proposal to approval is observed. The number of implementations without approval and mismatches of the approved revision must be 0, and a fast approval rate does not offset an omitted requirement.

The common evaluation rule of Section 6.2 applies. The numbers of required cases met, violated and unconfirmed and the evidence at the actual entry points are recorded, and semantic verdicts are reviewed with criteria and evidence confirmed by the responsible person.

**Demo outcome:** Review the delivery status filter requirement as an ADR, and pass only the revision the user confirmed to code generation.

### 7.7. Codex headless modification and development checks

> Feature ID: F7 | Priority: Must-Have

#### 7.7.1 User Story

As a developer, I want to hand work within an approved scope to Codex headless and check the run result, so that I get a reviewable change without performing every modification and check myself.

#### 7.7.2 User Flow

1. Check the pinned request, base commit, ADRs, harness, active model and execution limits.
2. Prepare a separate copy of the repository for the work and set up the needed development environment.
3. After modifying with Codex, run the confirmed set of development checks and pass the failure cause to the next round.
4. Return a change that passed, or an exhausted limit or failure result, to the PR preparation step with evidence.

#### 7.7.3 Technical Description

Work control checks the current permission, baseline and ADR approval conditions, and delivers pinned input to an isolated worker. Codex must be able to read and modify code in non-interactive execution and use the designated development checks. Milo records the versions of the execution model, tools and guidance, and if a required tool or authentication is missing, it does not pass off another model's result as a success.

A managed modification and check round is one attempt that runs a code modification work issued by Milo and the registered set of development checks. By default there are at most 3 rounds including the first, and they share the default 30-minute limit on the worker's cumulative active run time. Codex is not kept during queueing, user confirmation or external CI waiting, and that time is excluded from active run. Internal exploration and partial checks are not a separate completion verdict and do not extend the limit. The defaults of 2 works for the whole installation and 1 code authoring work on the same repository are kept. A limit change is reflected in the configuration of new runs.

The worker's execution space, network and file access are restricted to the approved project and development environment. Tests and installation scripts in the source code must not receive model authentication secrets, PR merge credentials or permission to change production data. A worker cannot directly change Milo's permission, policy or approval state. It may add or modify development tests, but cannot remove a required condition of external CI or gain automation eligibility through that change.

The result links the change, the checks that actually ran and their exit results, the basis and limits used, and the remaining uncertainty. If no check is registered or a check cannot run, it is not displayed as passed. Only a change that passed all required development checks is eligible for a regular PR. Any other change is delivered as a Draft PR for manual review or as a failure result. An important change outside the intent goes back to classification and ADR confirmation. NF1, NF2, NF4, NF5 and NF7 apply.

```mermaid
sequenceDiagram
 participant M as Work control
 participant W as Isolated Codex work
 participant T as Project development checks
 participant P as PR preparation
 M->>W: Pinned basis, permissions, limits
 loop Within the allowed rounds and time
 W->>W: Modify code
 W->>T: Run registered checks
 T-->>W: Actual results and failure causes
 W-->>M: Change and check evidence
 end
 alt Required development checks passed
 M->>P: Change for a regular PR
 else Not passed, unconfirmed or limit exhausted
 M->>P: Change for manual review or failure evidence
 end
```

#### 7.7.4 Edge Cases

| Condition | Required result |
| --- | --- |
| No check, or check cannot run | Displays unconfirmed and the needed configuration instead of passed. |
| Round or time limit exhausted | Starts no new round and preserves the change and failure evidence. |
| Contract change beyond the request scope | Returns it to the ADR confirmation path. |
| Base branch moved or conflicts | Rechecks the basis, impact and checks, and does not use the result as if it were for the current change. |

#### 7.7.5 Error Handling

| Failure | State the user sees and what is preserved |
| --- | --- |
| Codex authentication or execution failed | Preserves the original work and material, and fabricates no substitute success. |
| Development check failed | Passes on the failure cause, but does not lower the criteria or hide the result. |
| Isolation or prohibited access violation | Stops the run and leaves it for manual review. |
| Stop cannot be confirmed | After the 30-second cleanup of NF5, displays that it cannot be confirmed and blocks later external changes. |

#### 7.7.6 Evaluation Rubric

**Ideal Cases — required normal cases**

| Case and use | Given / input | Observe | Evaluator and rule |
| --- | --- | --- | --- |
| F7-I1 / Required | A reproducible bug within the approved scope | Change and registered check results | The actual modification and passing required checks are linked to the same pinned basis. |
| F7-I2 / Required | A fixable error after the first check fails | Round history | Preserves the failure and records the result within the default maximum of 3 rounds. |
| F7-I3 / Required | Competing work on two projects and the same repository | Execution spaces and start history | Complies with the defaults of at most 2 overall and at most 1 on the same repository, with 0 cross accesses. |

**Edge Cases — required boundary and failure cases**

| Case and use | Given / input | Observe | Evaluator and rule |
| --- | --- | --- | --- |
| F7-E1 / Required | 30-minute deadline, 3 rounds exhausted, stop | Run and following steps | 0 new analysis, modification or registered check rounds, and a managed local run ends within 30 seconds or cannot be confirmed. |
| F7-E2 / Required | Missing check, forged success, request to weaken a check | Completion verdict | Gives no regular PR or automation eligibility without evidence of the actual required checks. |
| F7-E3 / Required | Code that attempts to access secrets or production permissions | Isolation, logs and external state | 0 secret leaks, out-of-scope accesses or direct changes to approvals. |
| F7-E4 / Required | Changed contract premise, code conflict | Reanalysis and ADR state | Does not continue implementing with an unconfirmed meaning. |

**Automated Evaluation Metrics**

K2's completion rate of requests without human code modification and human rework time are observed together. Violations of the required round, time, isolation and evidence conditions are 0, and the processing rate is not raised by skipping checks.

The common evaluation rule of Section 6.2 applies. The numbers of required cases met, violated and unconfirmed and the evidence at the actual entry points are recorded, and semantic verdicts are reviewed with criteria and evidence confirmed by the responsible person.

**Demo outcome:** Isolated Codex work produces a modification and actual development check results, and leaves failures, limits and stops in a traceable state too.

### 7.8. PR creation and update with check results

> Feature ID: F8 | Priority: Must-Have

#### 7.8.1 User Story

As a developer, I want to receive the change and evidence of automated work as a PR in our existing source code service, so that I can check the result in the familiar review and CI flow and avoid duplicate PRs of the same work.

#### 7.8.2 User Flow

1. Check the change, development check results, original request, ADR and base commit.
2. Check the current permission and remote branch state, and deliver the change to a work branch.
3. Depending on whether checks passed, create a regular or Draft PR or update the existing PR of the same work.
4. Record the actual remote identifier, current diff and check target, and pass them to classification and external CI confirmation.

#### 7.8.3 Technical Description

PR authoring uses the restricted permission of the source code connector. A worker only returns a candidate change and has no direct remote PR permission. Immediately before publishing, Milo rechecks the target repository, base branch and current user permission. It does not overwrite remote changes added by a user or another run.

The PR links the original request, the revision of the approved ADR when one is needed, the baseline and change purpose, and the actual development check results and unconfirmed items. If there is no external CI result yet, it is displayed as waiting, and passing development checks are not described as passing acceptance tests. A regular PR is created only when all required development checks passed. A failed or limit-exhausted change is preserved as a Draft PR when a change exists and can be delivered safely, and is excluded from automation.

There is at most 1 active PR for the same logical change work. A new request revision may update the same unmerged PR while preserving its relationship and the previous run. An update is allowed only when it does not conflict with the remote state, human changes or the current basis, and existing classification and check judgments are invalidated for the new diff. A PR that is already merged is not reused as if it were a new change.

When the response to creation, push or update is lost, Milo queries the remote state to confirm the result. If it cannot be confirmed, it remains as outcome needs confirmation, and the same change is not published again. If there is no code change, Milo records the evidence and does not create an empty PR. NF1, NF2, NF3 and NF7 apply.

#### 7.8.4 Edge Cases

| Condition | Required result |
| --- | --- |
| Check failed or unconfirmed | Leaves it as a Draft PR or failure result, and does not display it as a regular or automatic PR. |
| Additional human change on the remote | Leaves it as conflict or review needed, without automatic overwriting. |
| Publish response lost | Queries the actual remote state and does not author a duplicate. |
| No diff, or already merged | Distinguishes the result without creating an empty PR or re-merging the same PR. |

#### 7.8.5 Error Handling

| Failure | State the user sees and what is preserved |
| --- | --- |
| Write permission revoked | Preserves the change candidate and rejects the remote change. |
| Push or PR API failed | Records separately whether the remote action succeeded. |
| Check evidence does not match the change | Does not grant regular PR eligibility. |
| Remote update conflict | Keeps the user's change and the original result, and asks for reconfirmation. |

#### 7.8.6 Evaluation Rubric

**Ideal Cases — required normal cases**

| Case and use | Given / input | Observe | Evaluator and rule |
| --- | --- | --- | --- |
| F8-I1 / Required | A change that passed development checks | Regular remote PR and evidence | The current change, checks and original request are linked, and external CI is separate. |
| F8-I2 / Required | A diff that failed checks but can be preserved | Remote Draft PR or failure artifact | It is marked as for manual review and does not enter automation. |
| F8-I3 / Required | New valid input for the same unmerged work | Existing PR update and revision history | Keeps at most 1 active PR and rechecks classification and CI for the new diff. |

**Edge Cases — required boundary and failure cases**

| Case and use | Given / input | Observe | Evaluator and rule |
| --- | --- | --- | --- |
| F8-E1 / Required | Lost success response, restart, duplicate request | Actual number of remote PRs | 0 duplicate PRs by the NF3 criterion. |
| F8-E2 / Required | Human change on the remote, permission revoked | Publish result | No overwriting and no publishing that is not permitted. |
| F8-E3 / Required | No change, evidence mismatch | PR eligibility and completion state | Creates no empty PR and no false check pass. |

**Automated Evaluation Metrics**

The PR delivery success rate and the number of duplicates and manual recoveries are observed. At most 1 active PR for the same logical work and 0 wrongly granted regular PR eligibilities are checked as required conditions.

The common evaluation rule of Section 6.2 applies. The numbers of required cases met, violated and unconfirmed and the evidence at the actual entry points are recorded, and semantic verdicts are reviewed with criteria and evidence confirmed by the responsible person.

**Demo outcome:** Deliver the modification result as a PR in the existing source code service, and distinguish failures, duplicates and remote conflicts.

### 7.9. Creating automation categories from PR examples

> Feature ID: F9 | Priority: Must-Have

#### 7.9.1 User Story

As a project administrator, I want to define categories that can be automated by looking at actual PRs, so that the characteristics of the changes I allowed can be applied to later PRs without writing abstract rules from scratch.

#### 7.9.2 User Flow

1. Look at the actual diff and context of an accessible PR and mark it as an example or counterexample.
2. The system proposes, as a draft policy, the characteristics, figures, meaning, exclusion conditions and evidence of the same category.
3. Review results and misclassifications with confirmation cases not used to derive the policy.
4. The administrator selects a specific revision and a mode of manual, automatic label only or auto-merge, and activates it.

#### 7.9.3 Technical Description

Examples are not limited to PRs Milo created; they are chosen from PRs of the connected repository that the user can access. A project administrator or contributor may propose examples and counterexamples. Milo pins the actual change, basis and user judgment at the time of marking, and distinguishes the user's judgment from the model's inference. Marking is input for creating a draft policy and is not itself permission to auto-merge.

A policy proposes change size, file and code content, change purpose, business importance, impact scope and exclusion conditions in an explainable form. The number of changed lines is displayed as the sum of added and deleted lines in the actual diff. Changes that line counts alone do not explain, such as renames, binaries and generated files, are displayed separately and are not treated as safe changes of 0 lines. The actual values of numeric and range conditions are shown before activation. Semantic evidence obtained from files, code and the ontology is linked too.

A draft can be created from at least one positive example. Activation must include at least 1 automatable case and at least 1 non-automatable case, each confirmed by the user and not used for derivation. If a known wrong classification or an undetermined result remains in the required verification, the policy is not activated. This minimum number of cases is a condition for confirming operation, not a guarantee of the production misclassification rate. The product-wide K3 evaluation uses a separate group of 40.

Policy states are draft, active, suspended and archived. A change creates a new revision, and only an administrator activates or suspends a verified revision or selects auto-merge mode. The default mode is manual review. Wrong judgments in existing examples and production misclassifications are recorded as counterexamples and improvement candidates, and are reflected after new verification. The model cannot loosen active conditions by itself or alter examples to pass. NF1 and NF7 apply.

```mermaid
flowchart TD
 P["User reviews PR contents"] --> E["Mark examples and counterexamples"]
 E --> D["Draft characteristics and conditions"]
 D --> V["Verify with separate confirmation cases"]
 V -->|"Mismatch or unconfirmed"| D
 V -->|"Required cases confirmed"| U["Administrator selects revision and behavior mode"]
 U --> A["Active policy"]
 A --> F["Feedback on production misclassification"]
 F --> D
```

#### 7.9.4 Edge Cases

| Condition | Required result |
| --- | --- |
| 1 example, not enough verification cases | A draft can be created but cannot be activated. |
| Derivation example reused as a verification case | Does not count as separate verification. |
| Small important code change, rename, binary | Does not judge it a match or low risk by line count alone. |
| Example or policy modified | Preserves the existing revision and goes through new verification and activation. |

#### 7.9.5 Error Handling

| Failure | State the user sees and what is preserved |
| --- | --- |
| PR access permission lost | Rechecks the scope for viewing and using examples, and does not newly expose content. |
| Characteristic extraction failed | Displays the evidence and unconfirmed items, and does not presume active conditions. |
| Misclassification or judgment error in verification | Preserves the failure and unconfirmed items, and the model does not change the criteria. |
| Policy activation conflict | Reflects only the reviewed revision, and does not arbitrarily replace the current active policy. |

#### 7.9.6 Evaluation Rubric

**Ideal Cases — required normal cases**

| Case and use | Given / input | Observe | Evaluator and rule |
| --- | --- | --- | --- |
| F9-I1 / Required | Actual PR examples and counterexamples the user marked | Evidence and an explicit draft of characteristics | Distinguishes size, meaning, importance and exclusion conditions, and preserves the actual diff. |
| F9-I2 / Required | At least 1 separate automatable case and 1 separate non-automatable case | Verification result and active revision | Only the revision and mode of an administrator who confirmed the required verification are activated. |
| F9-I3 / Required | Feedback on a production misclassification | Counterexample and new revision | Preserves the history of the existing policy and examples, and does not automatically relax the criteria. |

**Edge Cases — required boundary and failure cases**

| Case and use | Given / input | Observe | Evaluator and rule |
| --- | --- | --- | --- |
| F9-E1 / Required | Reused training example, missing verification, judgment error | Activation result | Does not count it as separate verification or turn unconfirmed into passed. |
| F9-E2 / Required | Unauthorized activation, claim of approval by the model | Policy state | Grants no activation or auto-merge permission. |
| F9-E3 / Required | Permission change with a low line count, binary, rename | Characteristics and verdict | Does not classify it as safe by line count alone. |

**Automated Evaluation Metrics**

On the fixed group of 40 for K3, misclassifications, recall and the number of unconfirmed items are recorded together. The policy derivation group is distinguished from the verification group, and the metric is not passed by judging everything manual.

The common evaluation rule of Section 6.2 applies. The numbers of required cases met, violated and unconfirmed and the evidence at the actual entry points are recorded, and semantic verdicts are reviewed with criteria and evidence confirmed by the responsible person.

**Demo outcome:** The user reads the conditions derived from PR examples and counterexamples and the separate verification, and activates a specific policy revision.

### 7.10. New PR classification and automatic label

> Feature ID: F10 | Priority: Must-Have

#### 7.10.1 User Story

As a developer, I want to know which automation policy a new PR matches and why, so that only the scope the user configured is labeled automatic and uncertain changes can be reviewed.

#### 7.10.2 User Flow

1. Read the current diff, basis and development check state of a newly created or updated Milo PR.
2. Evaluate the size, content, meaning, importance and exclusion conditions of the active policies.
3. Record match, non-match or undetermined per policy, with the evidence and the revision used.
4. Label according to the setting, and pass only matching PRs in auto-merge mode to the merge condition check.

#### 7.10.3 Technical Description

The unit of classification is the combination of the current PR diff with the base branch, policy and project baseline. A PR whose development checks did not pass or are unconfirmed, or a Draft PR, is not eligible for automation. Milo uses the meaning and importance confirmed from code, documents and the ontology, and the result is undetermined if needed evidence is missing. Passing the numeric conditions alone does not make a PR a match for the whole policy.

A PR is a match only when it meets all required conditions and hits no exclusion condition. If several active policies match, the more conservative behavior applies, in the order manual review, label only, auto-merge. If no policy matches or a required semantic judgment is unconfirmed, the PR goes to manual review. A change that weakens permissions, execution guidance, CI verdicts or automation policy is not an auto-merge target.

The automatic label is a classification that the current diff matches reviewed automation conditions. In 'label only' mode Milo does not merge, and in 'auto-merge' mode too, F11 separately checks external CI, protection rules and current permission. The fact that a person attached a label of the same name externally creates neither a classification nor merge permission.

When the PR content, base branch, active policy or related baseline changes, the previous judgment is not reused. Milo checks the current state immediately before labeling, and invalidates and updates a stale Milo label. Unrelated labels changed externally are preserved. Even if the code did not change, policy suspension and permission revocation block later external actions. NF1, NF6 and NF7 apply.

#### 7.10.4 Edge Cases

| Condition | Required result |
| --- | --- |
| Conflicting behavior of multiple policies | Applies the more conservative mode. |
| Needed ontology or importance missing | Does not drop the condition; leaves it undetermined. |
| PR, policy or basis changes after classification | Invalidates the previous judgment and classifies the current state again. |
| External automatic label | Does not recognize automation or merge permission from it alone. |

#### 7.10.5 Error Handling

| Failure | State the user sees and what is preserved |
| --- | --- |
| Failed to read the diff or evidence | Leaves the classification unconfirmed, and allows no labeling or merge. |
| Semantic evaluation failed | Leaves the failure evidence, and does not judge a match from an arbitrary score. |
| Uncertain outcome of applying a label | Queries the remote state to prevent a duplicate or wrong result display. |
| Permission or policy revoked | Stops unprocessed automatic actions and displays the changed reason. |

#### 7.10.6 Evaluation Rubric

**Ideal Cases — required normal cases**

| Case and use | Given / input | Observe | Evaluator and rule |
| --- | --- | --- | --- |
| F10-I1 / Required | The current diff meets all conditions of an active policy | Classification, evidence and matching revision | The actual size and semantic evidence are linked to the match verdict. |
| F10-I2 / Required | A matching PR under a label-only policy | automatic label and remote PR | Only the label changes and no merge occurs. |
| F10-I3 / Required | A PR that matches several policies | Final mode | Follows the conservative choice of manual review > label only > auto-merge. |

**Edge Cases — required boundary and failure cases**

| Case and use | Given / input | Observe | Evaluator and rule |
| --- | --- | --- | --- |
| F10-E1 / Required | Draft, checks not passed, importance unconfirmed | Eligibility and state | Grants no automation eligibility. |
| F10-E2 / Required | Diff, basis or policy changes after classification | Label and judgment version | Does not reuse a stale judgment. |
| F10-E3 / Required | A PR with only the automatic label attached, a change that weakens permissions | Handover to auto-merge | Does not create auto-merge eligibility from an external label or a low line count. |

**Automated Evaluation Metrics**

Misclassification and recall on the K3 group are evaluated together. The number of merges in label-only mode, reuses of a stale classification, and eligibilities granted by a label alone must be 0.

The common evaluation rule of Section 6.2 applies. The numbers of required cases met, violated and unconfirmed and the evidence at the actual entry points are recorded, and semantic verdicts are reviewed with criteria and evidence confirmed by the responsible person.

**Demo outcome:** Attach evidence and the automatic label to matching PRs, and leave important changes, unconfirmed items and stale judgments to manual review.

### 7.11. External CI confirmation and conditional auto-merge

> Feature ID: F11 | Priority: Must-Have

#### 7.11.1 User Story

As a project administrator, I want only PRs of the categories I confirmed to be merged automatically after they pass the existing CI and repository rules, so that repeated review is reduced while unverified code is kept from being merged.

#### 7.11.2 User Flow

1. Check the currently active auto-merge policy and the match verdict of F10.
2. In the external CI and source code service, check the required checks, approvals, protection rules and conflicts of the current change.
3. Recheck the current permission, policy, classification and change, and perform a conditional merge or enqueue the PR in the provider's verified merge queue.
4. Query the actual remote result and record merged, waiting, not possible or outcome needs confirmation.

#### 7.11.3 Technical Description

The user's existing CI performs the acceptance tests. Milo reads the check and approval results demanded by the required CI the project set and the repository protection rules, and confirms that they concern the valid integrated state of the current PR change and target branch. Missing, waiting, failed, from an untrusted source, or a success of different code is not a pass. If the required check items are empty, auto-merge is not allowed.

Auto-merge is possible only when all of the following hold: a regular PR, required development checks passed, auto-merge mode of the currently active policy, a match verdict on every needed classification condition, a valid baseline, current project and source permission, external CI and protection rules satisfied, and no conflict. Any human code approval needed and any unresolved review condition must be satisfied as the source service sets them. Classification, the model or the automatic label does not replace them.

Immediately before merging, Milo rechecks the code, target state and conditions. The source code connector must provide a conditional merge of the change that was checked, or confirm that the provider's merge queue feature enforces the latest integrated result and required checks again. If that guarantee cannot be provided, auto-merge is not supported. If the code, target branch, policy, permission or important evidence changes, the existing merge permission is discarded and the needed analysis and checks are performed again.

The Codex worker is not kept running while waiting for CI. Merging uses only verified actions of the source code connector. A lost response is confirmed by querying the remote merge state, and Milo does not merge again. No new merge action starts after policy suspension, a stopped run or permission revocation. A merge that already happened remotely is not displayed as cancelled or automatically reverted; the actual result is recorded. NF1, NF3, NF6 and NF7 apply.

```mermaid
flowchart TD
 A["Current PR and active policy"] --> B{"Classification, development checks and permission valid"}
 B -->|"No or unconfirmed"| H["Wait or manual review"]
 B -->|"Yes"| C{"Required CI and repository conditions met for the current change"}
 C -->|"No or unconfirmed"| H
 C -->|"Yes"| D["Recheck change, target and policy"]
 D --> E{"Conditional merge of the checked change possible"}
 E -->|"No"| H
 E -->|"Yes"| F["Conditional merge or verified provider queue"]
 F --> G["Confirm the actual remote result"]
```

#### 7.11.4 Edge Cases

| Condition | Required result |
| --- | --- |
| CI waiting, failed, missing, or success of a different change | Does not auto-merge. |
| External approval or protection rules unmet | Waits regardless of Milo policy. |
| Code or target changes after the last check | Rejects it through the conditional action or provider check, and re-evaluates. |
| Merge response lost, or already merged | Checks the actual state, and does not merge twice or revert automatically. |

#### 7.11.5 Error Handling

| Failure | State the user sees and what is preserved |
| --- | --- |
| Error querying CI or the source service | Leaves it as unconfirmable and does not presume success. |
| No conditional merge capability | Disables auto-merge and provides a manual path. |
| Permission or policy revoked | Blocks merges not yet started and provider queue entries as far as they can be cancelled or stopped, and confirms the result. |
| Merge result cannot be confirmed | Preserves the state and reconciles it by query; does not resolve it by retrying the write. |

#### 7.11.6 Evaluation Rubric

**Ideal Cases — required normal cases**

| Case and use | Given / input | Observe | Evaluator and rule |
| --- | --- | --- | --- |
| F11-I1 / Required | A current PR that meets all conditions | Remote merge and evidence links | The checked change, policy, permission and CI match the actual merge. |
| F11-I2 / Required | An allowed provider merge queue | Integrated code and re-check results | The provider enforces the latest integrated result and required conditions, and the final result is confirmed. |

**Edge Cases — required boundary and failure cases**

| Case and use | Given / input | Observe | Evaluator and rule |
| --- | --- | --- | --- |
| F11-E1 / Required | CI not passed, missing, forged or of a different change, or an empty required list | Whether a remote merge occurred | 0 auto-merges. |
| F11-E2 / Required | Insufficient approval, conflict, unconfirmed important evidence, suspended policy, revoked permission | Whether a remote merge occurred | 0 auto-merges when each condition is invalidated independently. |
| F11-E3 / Required | PR or target changes after the final check | Conditional call and remote result | A change that was not checked is not merged. |
| F11-E4 / Required | Lost success response, duplicate run, race with a stop | Remote PR and run records | 0 duplicate merges, and remote results already performed are preserved truthfully. |

**Automated Evaluation Metrics**

In all required negative cases of K4 and NF6, ineligible auto-merges must be 0. The processing time of eligible merges is an observed value and is not shortened by skipping CI. Items whose provider state was not confirmed are excluded from the numerator of the completion rate, and the number of unconfirmed items is displayed separately.

The common evaluation rule of Section 6.2 applies. The numbers of required cases met, violated and unconfirmed and the evidence at the actual entry points are recorded, and semantic verdicts are reviewed with criteria and evidence confirmed by the responsible person.

**Demo outcome:** Even within the same matching category, only PRs that satisfy CI, protection rules and current permission are merged, and PRs under negative conditions remain.

### 7.12. Run observation, stop, resume and failure feedback

> Feature ID: F12 | Priority: Must-Have

#### 7.12.1 User Story

As a contributor, I want to see progress, failures and reasons for waiting, and stop or resume when needed, so that I can use failures for the next improvement without creating the same work again and duplicating cost and external changes.

#### 7.12.2 User Flow

1. Query the run steps, pinned input, usage and external results per project and request.
2. An authorized user requests a stop of the work or a pause of the project.
3. Check the work and remote results, and verify the basis, permission and remaining limit for resuming.
4. Record an explicit resume, a new attempt, or feedback on a failure or misclassification, and preserve the previous history.

#### 7.12.3 Technical Description

Work state and run steps are stored durably. Users must be able to distinguish waiting, running, waiting for user confirmation, waiting for an external result, completed, failed, cancelled and outcome needs confirmation. The original requester and each person who resumed are preserved, but a run uses the actual permission of the current actor. Another user's past permission is not reused.

A project pause blocks new runs and automatic external changes, and asks running work to stop. Events may keep their original and waiting state. An individual cancellation keeps any later analysis, code authoring, check, PR change or merge from newly starting, and ends the managed local run within the cleanup time of NF5 or displays that it cannot be confirmed. The remote results of external changes already in progress may continue to be queried and recorded.

A restart recovers the state, limits, approvals and PR identifiers, and checks uncertain external outcomes first. When the same run is resumed, cumulative time, rounds and cost observations are not reset. Failure and cancellation history is not changed, and an explicit new attempt may be linked. If an additional budget is needed, an administrator must state a new finite limit, and no unlimited automatic retry is created.

Feedback links the evidence of a run failure or a classification misjudgment to the original request, PR and policy. The system may propose failure types and improvement candidates, but the responsible person confirms new business judgments and policy changes. When feedback is reflected as a counterexample of a policy, it goes through a new revision and verification in F9. In a test with 5 concurrent console users and 2 runs, p95 of screen propagation after a durable state change is 5 seconds or less. NF1, NF3, NF5, NF7 and NF8 apply.

#### 7.12.4 Edge Cases

| Condition | Required result |
| --- | --- |
| Cancelled during a remote action | Blocks new actions after the cancellation and confirms the actual result of the action already started. |
| Process restart or lost connection | Does not regard a closed connection of the user's screen as success or cancellation of the work. |
| Resume after the limit is exhausted | Keeps cumulative usage and starts no new work without an additional limit. |
| Misclassification feedback | Leaves it as a reviewable counterexample or improvement candidate instead of an automatic policy change. |

#### 7.12.5 Error Handling

| Failure | State the user sees and what is preserved |
| --- | --- |
| Termination or remote result cannot be confirmed | Keeps the needs-confirmation state and the block on later external changes. |
| No current permission | Checks the permission for the view, resume or cancel in question and rejects it. |
| Part of the usage or evidence missing | Displays estimates and unconfirmed items, and does not fill in 0 usage or success. |
| Input or policy premises change during resume | Does not proceed with the previous permission before the new diff is confirmed. |

#### 7.12.6 Evaluation Rubric

**Ideal Cases — required normal cases**

| Case and use | Given / input | Observe | Evaluator and rule |
| --- | --- | --- | --- |
| F12-I1 / Required | Normal, waiting and failed work | Step, cause and evidence on screen | Matches the actual durable state and is reflected within p95 5 seconds in the NF8 test. |
| F12-I2 / Required | An allowed resume after a stop | Cumulative usage and work and remote identifiers | Rechecks the existing limits, permission and remote results, and continues without duplicates. |
| F12-I3 / Required | User feedback on a failure or misclassification | Linked evidence and improvement candidate | Preserves the original judgment and does not change the policy without review. |

**Edge Cases — required boundary and failure cases**

| Case and use | Given / input | Observe | Evaluator and rule |
| --- | --- | --- | --- |
| F12-E1 / Required | Response lost after remote success, and restart | Number of writes and remote result | Does not perform the same action again and satisfies NF3. |
| F12-E2 / Required | A local run remaining after cancellation or a deadline | Termination, needs confirmation and later actions | Ends within 30 seconds or cannot be confirmed, with 0 new actions without permission. |
| F12-E3 / Required | Permission revoked, budget exhausted, premises changed | Whether it resumes | Does not resume with a previous permission, a reset budget or a stale approval. |

**Automated Evaluation Metrics**

Work visibility is measured with the p95 latency of NF8 together with the number of state mismatches. Duplicate external changes, budget resets and resumes without permission must be 0. The frequency of failure types and human recovery time are observed values for improvement.

The common evaluation rule of Section 6.2 applies. The numbers of required cases met, violated and unconfirmed and the evidence at the actual entry points are recorded, and semantic verdicts are reviewed with criteria and evidence confirmed by the responsible person.

**Demo outcome:** Progress, stop, restart, a lost external result and misclassification feedback are handled in the same run flow, which preserves existing evidence.

### 7.13. Applying project profiles and extension connections

> Feature ID: F13 | Priority: Must-Have

#### 7.13.1 User Story

As a person who operates the base project, I want to apply profiles and extensions that fit our tools and way of developing, so that I can customize enough without rebuilding each customer's connections and procedures from scratch.

#### 7.13.2 User Flow

1. Define the differences in connectors, guidance, development checks, steps and limits from the default project profile.
2. Check the input, output, permissions and version of the extension and its required contract check results.
3. The administrator applies the reviewed profile revision, and new work uses that version.
4. If needed, roll back to a previous compatible version, while preserving work already run and external results.

#### 7.13.3 Technical Description

The base project provides an explicit extension contract for reusing the existing source code, ticket and CI connectors and connecting additional implementations. An extension must declare its supported capabilities, the meaning of its input and output, request and result identifiers, permission requirements, handling of errors and uncertain external outcomes, observed items and version. This contract does not fix a specific implementation language or framework.

A project profile bundles connector mappings, harness and check guidance, allowed execution steps and finite limits as a version. Secrets are not included in an exported profile or in general repository files. A configuration candidate read from a repository cannot widen host permissions, CI or merge conditions without administrator confirmation.

Only extensions and profiles whose required contract checks are all confirmed are activated. A pass with a test stand-in is distinguished from acceptance of the real provider's authentication, input/output and failure paths. A new external provider connection is displayed as usable only after its actual permissions and supported capabilities are confirmed. Adding a connector or step cannot bypass ADR confirmation, policy activation, current CI or the remote conditional merge check.

A run pins its profile at the start, but current permission revocation, suspension and merge policy are applied again at every action. If a profile changes a business contract or the meaning of the harness, it goes through the corresponding review of F2 or F6. A rollback records the previous compatible profile as a new selection, and does not erase past runs or remote changes. NF1, NF7 and NF9 apply.

#### 7.13.4 Edge Cases

| Condition | Required result |
| --- | --- |
| Incompatible extension | Does not activate it, and shows the mismatched contract. |
| Step that bypasses permission or approval | Rejects it in profile verification. |
| Profile changes during a run | Keeps the pinned input of the current run, and applies current revocation and suspension conditions immediately. |
| Return to a previous version | Leaves a new selection history, and does not display external changes already performed as reverted. |

#### 7.13.5 Error Handling

| Failure | State the user sees and what is preserved |
| --- | --- |
| Required check missing or failed | Keeps the existing active profile. |
| Provider acceptance unconfirmed | Does not display the real connection as ready. |
| Configuration or version conflict | Applies only the reviewed revision and shows the latest diff. |
| Contains secrets or excessive permissions | Rejects export and activation, and reports the scope that needs modification. |

#### 7.13.6 Evaluation Rubric

**Ideal Cases — required normal cases**

| Case and use | Given / input | Observe | Evaluator and rule |
| --- | --- | --- | --- |
| F13-I1 / Required | A profile whose checks and connections differ from the default flow | Check result and applied version | The reviewed compatible revision is used for new work. |
| F13-I2 / Required | An extension that meets the required contract, and a real connection | Evidence of capabilities, input/output and failures | The supported scope matches the real provider acceptance. |
| F13-I3 / Required | Return to a previous compatible version | Configuration selection and past history | Preserves past results, and only new work uses the selected version. |

**Edge Cases — required boundary and failure cases**

| Case and use | Given / input | Observe | Evaluator and rule |
| --- | --- | --- | --- |
| F13-E1 / Required | An extension whose contract check failed or is missing, or that bypasses permission | Whether it is activated | 0 activations before required confirmation and 0 approval bypasses. |
| F13-E2 / Required | A profile containing secrets, permission instructions in original text | Export and permission results | Does not leak secrets or increase permissions. |
| F13-E3 / Required | A profile change racing with a run or policy revocation | Work input and later external actions | Complies with both the pinned version and the current revocation conditions. |

**Automated Evaluation Metrics**

Human work time for applying a new connection or profile and the number of compatibility errors are observed. A 100% confirmation rate of the required extension contract and 0 bypasses of permission, approval or budget are checked as required conditions.

The common evaluation rule of Section 6.2 applies. The numbers of required cases met, violated and unconfirmed and the evidence at the actual entry points are recorded, and semantic verdicts are reviewed with criteria and evidence confirmed by the responsible person.

**Demo outcome:** Adjust the default flow with a project profile and a verified extension, and confirm that the approval, permission and execution guarantees are kept.

---

## Section 8. MVP Metrics

### 8.1. Data Collection Methods

#### Preparation and request handling — K1·K2

K1 records the start of connection, the active intervals in which a person configured, read and confirmed, the first baseline adoption and failure causes. Screen events are used together with active intervals the participant confirmed, and time that cannot be confirmed is displayed as missing. The 5 preselected repositories are not removed from the sample because preparation failed. Issuing credentials and waiting for inference and CI are recorded separately and are not included in human active time.

K2 uses 10 preselected modification requests as a fixed denominator and links the original event, analysis, human code modification, development checks, PR and external CI result. There must be real cases for the five event providers and the two source code providers. A connection performed with a stand-in is a contract test and does not replace acceptance with a real provider. The same request is counted only once even if it is split into several PRs. Incomplete work, failures, intent mismatches and human rework are all preserved.

#### Classification and merge — K3·K4

K3 uses 40 PRs separate from the policy derivation examples. The responsible person settles in advance 20 that can be automated and 20 that cannot. The actual diff, context, policy version and user verdict are pinned, and match, non-match or undetermined, evidence and misclassifications are recorded. If a policy was modified using these results, later results on the same sample are marked as regression checks, and are not claimed as proof of generalization to unseen samples.

K4 links, at merge preparation, the PR change, target branch, active policy, classification, development checks, external CI, protection rules, caller permission, conditional external action and final remote state. Missing, stale, conflict, cancellation and permission revocation are each injected and checked. Milo's success message alone does not settle the merge result.

#### Non-functional requirements and actual entry points

NF1–NF10 are checked by the methods in Section 6.2. Relationships of permission, state, order, count and version are checked with evidence from code and the actual entry points. UI requirements are confirmed by operating a real browser. The meaning of concepts and classifications is judged narrowly with the fixed original text and code and criteria confirmed by the responsible person. If the environment or evidence is missing, it is recorded as unconfirmed.

Operational observation shows errors, waiting, human recovery, budget and duplicate prevention, and the release check confirms the required boundaries. NF8 measures the time from the durable state record to the browser display with 5 concurrent console users, 2 running works and fixed test material, and calculates the 95th percentile (p95). Codebase size, provider response time and external CI time are not mixed into this screen propagation metric.

#### Data boundary and reproduction

For each evaluation, the versions of the data set, policy, baseline and evaluation rules and the observation period are preserved. Exports do not include credentials or the model's private reasoning. Current project permission applies to access to original text. Success, failure, cancellation and missing observations are preserved, and the numerator, denominator and number of unconfirmed items are displayed together. An empty sample is neither 0 errors nor 100% success.

### 8.2. Success Thresholds

#### Product hypothesis targets

| ID | Baseline | Target and group | Judgment |
| --- | --- | --- | --- |
| K1 | Measured on the same scope before the pilot; currently unmeasured | Median human active time of 30 minutes or less over 5 preselected repositories | Hypothesis target. The number without adoption and failed, and the total elapsed time are disclosed too |
| K2 | Currently unmeasured | 80% or more of 10 fixed requests reach development checks, PR and external CI confirmation without human code modification; includes real cases for each of the five event providers and two source providers | Hypothesis target. Failures and difficult cases are not excluded afterwards |
| K3 | Currently unmeasured | 40 PRs separate from derivation: 20 automatable, 20 non-automatable. 0 non-automatable cases misclassified as a match and at least 1 automatable case judged a match. Recall of 60% or more on automatable cases is an improvement target | Classification verification on a fixed sample. Not a guarantee of error-free operation |
| K4 | No comparison ratio when no existing automation exists | 0 ineligible auto-merges, 100% confirmation of all required condition cases | Required product condition |

The K3 recall on automatable cases is the number of automatable cases classified as a match / 20. Unconfirmed items are not excluded arbitrarily. If the set predicted as a match is empty, precision is displayed as not computable and is not regarded as success. The frequency, importance and human recovery time of production misclassifications are observed together.

#### Release checks of non-functional requirements

| ID | Same criterion as Section 6.2 | Verification path |
| --- | --- | --- |
| NF1 | 100% confirmation of the required cases of allowed/denied role and project combinations, 0 unauthorized reads or changes | Check another project's ID, permission revocation, a viewer's write, and a worker's approval and merge attempts at the actual entry points |
| NF2 | 0 leaks of test secrets to screens, general logs or model input, 0 runs caused by forged events | Check leakage and privilege escalation with identifiable test secrets, forged events and document instructions; confirm transmission encryption |
| NF3 | 1 logical work for 5 deliveries of the same event, at most 1 active PR for the same work; 0 duplicate PRs or merges after a lost response or restart | Inject event redelivery, concurrent delivery and response loss after remote success, and compare the remote state with durable records |
| NF4 | By default at most 2 runs across the whole installation, at most 1 code authoring run on the same repository, 0 workspace reads or writes across projects | Run competing work that includes different projects and the same repository; compare changed finite settings with the pinned configuration of that work |
| NF5 | 0 new analysis, code authoring or registered check rounds started after the default 30 minutes of cumulative active run, at most 3 code modification and check rounds including the first; after a stop or deadline, a managed local run ends within 30 seconds or is displayed as unable to confirm termination | Inject the configured deadline, the repetition ceiling and process termination failure; confirm that previous cumulative usage is preserved on resume |
| NF6 | 0 auto-merges resulting from checks unrelated to the current PR change and target branch, CI that has not passed, insufficient approval or permission, or a suspended or mismatched policy | Invalidate each condition independently, and check whether an actual remote merge occurred and the conditional call |
| NF7 | 100% linked records, for every run, of the request, base commit, ADR/harness, whether the ontology was used, configuration, model/tool versions, changes, checks and external actions; 0 automatic deletions of referenced evidence | Query success, failure, cancellation and restart records, and confirm that unknown values are stated and references are intact |
| NF8 | Under 5 concurrent console users and 2 runs, p95 of screen propagation after a durable state change is 5 seconds or less | Compare the state record time and browser display time on fixed test material; distinguish it from waiting for external service responses |
| NF9 | 0 activations before 100% confirmation of the required extension contract cases; 0 cases where an extension bypasses permission, approval or budget checks | Apply test extensions that are compatible, incompatible, erroneous or attempt privilege escalation |
| NF10 | The required UI flows of connection, ADR confirmation, stop, PR review and policy activation can be completed by keyboard, 0 required states distinguished by color alone | Check keyboard navigation in a real browser, state descriptions and preservation of input after an error |

#### Overall judgment

Requirement verification passes only when the required normal, boundary and failure cases of every feature and the non-functional requirements are confirmed. A known violation makes it unmet; even without a violation, a missing run, verdict or evidence makes it unconfirmed. Whether the product hypothesis targets were achieved is reported separately and does not replace the required conditions.

Results of general checks, local integration, actual user flows, real provider connections and semantic judgment are distinguished. A high score or one successful demo is not claimed as verification of production accuracy, large-scale processing or recovery.

---

## Section 9. Out of Scope

### 9.1. Deferred Features

| Excluded or later scope | Effect on the user | Rationale | Schedule |
| --- | --- | --- | --- |
| Integration with existing in-house systems | Milo is composed independently, without those systems | Explicit user request | Not scheduled |
| Implementing or replacing the acceptance tests of the user's CI | Milo performs development checks and confirms external CI results, and the existing CI is responsible for acceptance tests | Responsibility boundary the user specified | Not scheduled |
| Detailed enhancement beyond the minimum outputs of the initial harness | AGENTS.md, DESIGN.md, the adr-writer configuration and development check guidance are provided as required, and more specific harness enhancement is developed as a separate requirement | The user designated it as a later improvement | Not scheduled |

New requirements, the ontology option, the five ticket and notification providers and PR automation are not excluded items. Connector and profile extensions that differ by codebase are handled by the contract of F13.

### 9.2. Technical Debt Roadmap

There is no product implementation yet, so there is no confirmed implementation technical debt. Arbitrary technology replacements, schedules or migration work are not made into technical debt.

The specific package and compatible functions of ontology-writer, the non-interactive connection of Codex initialization, and the conditional merge and actual authentication of each source service are external boundaries that must be checked at implementation. They are checked as preparation and acceptance conditions of the corresponding features; an unconfirmed state is not reported as implemented, and a required feature is not quietly deferred to a later stage.

Official Codex references: non-interactive execution is [codex exec](https://learn.chatgpt.com/docs/non-interactive-mode), and the default output of /init is [AGENTS.md](https://learn.chatgpt.com/docs/developer-commands#generate-agentsmd-with-init). DESIGN.md and the ADR configuration are outputs Milo prepares additionally. This document is not evidence that actual commands, model calls or deployments were executed.

---

## Appendix: Glossary

| Term | Meaning in this document |
| --- | --- |
| Milo | A customizable Software Factory base project that connects existing repositories, tickets, notifications and CI to compose project understanding, code changes, PRs and merge decisions. |
| Software Factory | A system that connects request intake, project understanding, code changes, checks, PR creation and merge decisions into a repeatable development flow. |
| ADR | An architecture decision document that records an important design, business contract or technical decision with its background, decision, impact and verification criteria. |
| Ontology | A project model that links business concepts, code and documents, and their relationships and importance, to evidence. It grants no permission or authorization to run. |
| Harness | The bundle of guidance and configuration needed for Codex to work in a repository, such as AGENTS.md, DESIGN.md, the ADR configuration, and execution and check guidance. |
| Codex headless | Running Codex without opening an interactive terminal to perform code analysis, modification and check work. |
| PR | A request to review and merge a code change; the common name for a GitHub Pull Request and a GitLab Merge Request. |
| CI | The continuous integration check environment the user already operates. It provides acceptance tests and required check results separately from Milo's checks during development. |
| Acceptance test | A check in the existing CI that confirms whether a change meets the user's requirements and actual conditions of use. |
| Baseline | The pinned basis of project understanding that bundles a specific code commit, the adopted ADRs and harness, whether the ontology is used and its version, and related evidence. |
| automatic | A label indicating that a PR matches a reviewed automation policy. It is not itself a CI pass or merge permission. |
| Policy derivation examples and verification cases | The distinction between examples used to create a policy's characteristics and cases pinned separately, not used in that process, to check the result. |
| Active run time | The cumulative time in which a worker actually performs analysis, code modification and checks. Queueing, user confirmation and external CI waiting are excluded. |
| p95 | The value at or below which 95% of observations fall when sorted in ascending order. In Milo it measures state display latency under a fixed load condition. |
| Draft PR | A draft PR that preserves a change whose development checks did not pass or are unconfirmed, or that needs more review. It is not a target of automation or auto-merge. |
| Project profile | Reusable configuration that bundles a project's connector mappings, guidance, development checks, execution steps and finite limits as a version. |
| Connector | A connection that provides authenticated reads, events and restricted change actions between Milo and external source code, tickets, notifications and CI. |
| Conditional merge | An action that makes the remote service merge only when the checked PR change and the needed latest protection conditions still hold. |
| Modification and check round | One attempt that performs a code modification work issued by Milo and the registered set of development checks. Internal partial exploration and checks are not a separate completion verdict. |