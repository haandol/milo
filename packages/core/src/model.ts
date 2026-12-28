import type { HookResult } from './ports.js'
import type { TierJudgment } from './review-tiers.js'
export type Role = 'admin' | 'contributor' | 'viewer'
export type Provider = 'github' | 'gitlab' | 'codecommit'
export type Importance = 'low' | 'medium' | 'high' | 'unknown'
export type RequestKind = 'bug' | 'feature' | 'contract_change' | 'no_change' | 'clarification'
export type EventProvider = 'github' | 'jira' | 'linear' | 'cloudwatch'
export type TaskKind = 'baseline' | 'ontology' | 'analysis' | 'decision' | 'change' | 'review'
/**
 * Tasks a Milo pull request runs outside the profile workflow: `pull_review` reviews it for its review tier
 * and `pull_check` re-runs the registered development checks for a new head. Both share their request's
 * active-time allowance and the installation's places, and neither counts as a code-modification round.
 */
export type PullTaskKind = 'pull_review' | 'pull_check' | 'pull_land' | 'pull_repair'
/** How Milo processes review tiers: on its own screen only, also on the PR, or also by requesting and merging. */
export type ReviewMode = 'manual' | 'display' | 'apply'
export type RunStatus =
  | 'queued'
  | 'running'
  | 'awaiting_user'
  | 'awaiting_external'
  | 'completed'
  | 'failed'
  | 'cancelled'
  | 'unknown'

export interface Entity {
  id: string
  projectId: string
  revision: number
  createdAt: number
  updatedAt: number
}

export interface User extends Entity {
  name: string
  operator: boolean
  enabled: boolean
  /**
   * The installation agent: a non-human identity that authenticates with its own token, never through a browser
   * login, and may perform only the setup actions the API allows it. It is never a human user's stand-in.
   */
  agent?: boolean
}
export interface Membership extends Entity {
  userId: string
  role: Role
  /** An administrator-designated domain expert confirms business-model meaning. It adds no other authority. */
  domainExpert?: boolean
}
/**
 * A provider identity an administrator linked to one project member, regardless of the member's role.
 * Only approvals from an active link can count toward a review tier; the link grants nothing inside Milo.
 * The document id is derived from the project and member so each member has at most one provider user.
 */
export interface ProjectReviewer extends Entity {
  userId: string
  provider: Provider
  /**
   * Stable provider key approvals are matched against: a GitHub numeric user id, or the canonical
   * ARN of a same-account IAM user or IAM Identity Center session. Unique across active reviewers.
   */
  identity: string
  /** Provider account name for display only: the GitHub login or the IAM ARN at registration time. */
  displayName: string
  /** Lowercase commit author emails that attribute human commits to this reviewer. Administrators only. */
  commitEmails: string[]
  status: 'active' | 'removed'
}
/**
 * A reviewer as a project member reads it. Provider accounts are visible to every member; commit
 * author emails are personal data and are present only in administrator responses.
 */
export type VisibleProjectReviewer = Omit<ProjectReviewer, 'commitEmails'> & { commitEmails?: string[] }
export interface Limits {
  activeMs: number
  rounds: number
  /** The total tokens its model work may record; absent is the product default. */
  tokens?: number
}
/**
 * What a registered check verifies. It never changes how the check runs or is judged; it decides the project's
 * verification strength (see `verificationStrength`).
 */
export type CheckKind = 'type' | 'lint' | 'test' | 'architecture' | 'build' | 'other'
/**
 * Bounds and default of a registered check's own time limit, in milliseconds: the default is the time the baseline
 * verification gives each check, and the limit a round gives a check is never more than the round has left.
 */
export const CHECK_TIMEOUT_MS = { default: 900_000, min: 1_000, max: 3_600_000 } as const
export const CHECK_KINDS = [
  'type',
  'lint',
  'test',
  'architecture',
  'build',
  'other',
] as const satisfies readonly CheckKind[]
export interface DevelopmentCheck {
  name: string
  command: string[]
  /** What the check verifies; absent reads as `other`. */
  kind?: CheckKind
  /** The check's own time limit in milliseconds, within `CHECK_TIMEOUT_MS`; absent is its default. */
  timeoutMs?: number
}
/**
 * Whether a project's active registered checks hold a static check (`type` or `lint`) and a test: the kinds they
 * declare, each once in `CHECK_KINDS` order (an undeclared kind reads as `other`), and what they lack.
 */
export interface VerificationStrength {
  kinds: CheckKind[]
  missing: VerificationGap[]
  /**
   * At least one check declares a kind (`other` included; a check without one declares none). Only then does a
   * missing static check or test keep the verification perspective above low. Absent on strengths fixed before
   * it existed, which changed no tier.
   */
  declared?: boolean
}
/** What a project's checks lack: a static check (`type` or `lint`) or a test. */
export type VerificationGap = 'static' | 'test'
export const CHECK_KIND_LABELS: Record<CheckKind, string> = {
  type: '타입 검사',
  lint: '린트',
  test: '테스트',
  architecture: '아키텍처 검사',
  build: '빌드',
  other: '기타',
}
export const VERIFICATION_GAP_LABELS: Record<VerificationGap, string> = {
  static: '정적 검사(타입 검사 또는 린트)',
  test: '테스트',
}
/** Whether a check declares one of `CHECK_KINDS`; one without a kind, or with any other value, declares none. */
export const declaresKind = (check: Pick<DevelopmentCheck, 'kind'>): boolean =>
  !!check.kind && CHECK_KINDS.includes(check.kind)
/** The kind a check declares: one of `CHECK_KINDS`, and `other` when it declares none or any other value. */
export const checkKindOf = (check: Pick<DevelopmentCheck, 'kind'>): CheckKind =>
  check.kind && CHECK_KINDS.includes(check.kind) ? check.kind : 'other'
/** The verification strength of a project's active registered checks; see `VerificationStrength`. */
export function verificationStrength(
  checks: readonly Pick<DevelopmentCheck, 'kind'>[]
): VerificationStrength {
  const read = new Set(checks.map(checkKindOf))
  const kinds = CHECK_KINDS.filter((kind) => read.has(kind))
  const missing: VerificationGap[] = []
  if (!read.has('type') && !read.has('lint')) missing.push('static')
  if (!read.has('test')) missing.push('test')
  return { kinds, missing, declared: checks.some(declaresKind) }
}
/**
 * Independently observed provider capabilities. `null` means unverified and never grants an action.
 * Reviewer request and approval reading is its own capability because a readable, publishable
 * connection can still be unable to request reviewers or read the approvals a review tier needs.
 */
export interface Capabilities {
  read: boolean | null
  publish: boolean | null
  checks: boolean | null
  /** Reviewer requests and approval reads; absent on records observed before it existed, meaning unverified. */
  review?: boolean | null
  merge: boolean | null
  /** `fast-forward` merges exactly the checked source commit; the provider rejects it once the target moves. */
  mergeStrategy: 'protected-head' | 'merge-train' | 'fast-forward' | null
  reasons: string[]
}
export interface SourceConnection {
  provider: Provider
  origin: string
  repository: string
  repositoryId: string
  cloneUrl: string
  branch: string
  credentialId: string
  capabilities: Capabilities
}
export interface Project extends Entity {
  evolutionId?: string
  name: string
  connection: SourceConnection
  status: 'active' | 'paused' | 'disconnected' | 'needs_attention'
  profileId: string
  baselineId: string | null
  ontologyEnabled: boolean
  authorityEpoch: number
  /**
   * Review-tier processing chosen by an administrator. Absent reads as `manual`: Milo then shows tiers on
   * its own screen only and writes nothing tier-related to the provider.
   */
  reviewMode?: ReviewMode
  /**
   * The administrator's solo-operation choice. Absent reads as off: the requester's own approval never counts.
   * While on, it applies only to a count whose requester is the project's only administrator and only active
   * reviewer (see `ApprovalCount.soloOperation`).
   */
  soloOperation?: SoloOperation
  /** When an administrator has the pattern review run on its own; absent or null means it does not. */
  /** The active factory loop definition, chosen by an administrator; none keeps the factory loop's schedule off. */
  factoryLoopDefinitionId?: string | null
  /** When the administrator activated it: no scheduled pattern review slot before this runs. */
  factoryLoopActivatedAt?: number | null
}
/** An administrator's choice of solo operation for one project, with who made it and when. */
export interface SoloOperation {
  enabled: boolean
  /** The administrator who made this choice. */
  changedBy: string
  changedAt: number
}
export interface Profile extends Entity {
  evolutionId?: string
  workflow?: import('./workflow.js').WorkflowDefinition
  name: string
  checks: DevelopmentCheck[]
  requiredCi: string[]
  limits: Limits
  stages: TaskKind[]
  harnessInstructions: string
  extensions: string[]
  compatible: boolean
  validated: boolean
  parentId: string | null
  /** Set when the candidate came from the repository's factory definition. */
  source?: import('./factory.js').FactorySource | null
  /** Ticket write-back, landing and preview settings of the factory definition. */
  factory?: import('./factory.js').FactorySettings
  /**
   * Whether `harnessInstructions` is a strict work prompt template: a factory definition's body, or one carried
   * on unchanged. Absent or false means plain text, as an administrator's own instructions always are.
   */
  instructionsTemplate?: boolean
}
export interface SourceFile {
  path: string
  digest: string
  content: string | null
  encoding: 'utf8' | 'base64'
  kind: 'text' | 'binary' | 'symlink' | 'submodule'
  reason: string | null
  mode?: '100644' | '100755'
}
export interface SourceSnapshot {
  sha: string
  files: SourceFile[]
  complete: boolean
}
export interface Evidence {
  path: string
  digest: string
  quote: string
}
export interface Coverage {
  path: string
  status: 'analyzed' | 'excluded' | 'unknown'
  reason: string
  digest?: string
}
export interface FileChange {
  path: string
  content: string | null
  encoding: 'utf8' | 'base64'
  executable?: boolean
}
/**
 * The accepted progress a change run carries between rounds: the base commit plus `changes`. Only a round
 * the control service accepted within the approved scope, with its termination confirmed, becomes one; an
 * infrastructure failure leaves it as it was.
 */
export interface RunCheckpoint {
  /** The round whose result this is. */
  round: number
  digest: string
  changes: FileChange[]
}
/**
 * One point of a factory-improvement request: a pattern review's proposal for the execution method, with the
 * cause and the different requests that showed it. The proposal text is model output, passed only as data.
 */
export interface ImprovementPoint {
  id: string
  cause: import('./causes.js').FailureCause
  requestIds: string[]
  /**
   * The pattern review's candidate it works: the change, its reason, and the registered check it proposes for
   * the rule or why it leaves the rule to guidance (see `ReviewProposal`).
   */
  proposal: Pick<
    import('./evolution.js').ReviewProposal,
    'before' | 'after' | 'reason' | 'registeredCheck' | 'noCheckReason'
  >
  /**
   * How the point is enforced: `registered` adds a registered check to `MILO.md`, `harness_check` changes a mechanical
   * check a registered check runs, `guidance` changes only guidance text. A batch records the kind its proposal
   * plans and replaces it with the kind each build's changes show. A point recorded without it reads as its
   * proposal plans: `registered` with a registered check, `guidance` without one.
   */
  enforcement?: EnforcementKind
  /**
   * The point's cause recurred after an activated batch fixed it only by a guidance sentence: a build that
   * enforces it only by guidance is built again. Absent means false.
   */
  checkRequired?: boolean
}
/** How an improvement point is enforced: a registered check, a harness check a registered check runs, or guidance. */
export type EnforcementKind = 'registered' | 'harness_check' | 'guidance'
/** Where a round started: the round of the checkpoint it continued (`null` for the base commit) and its digest. */
export interface RoundStart {
  round: number | null
  digest: string
}
/**
 * A proposed harness file. `init_instructions` is the `/init` AGENTS.md; `preparation` is any additional
 * Milo preparation output. Records stored before the distinction existed have no artifact kind.
 */
export interface BaselineChange extends FileChange {
  artifact?: 'init_instructions' | 'preparation'
}
/**
 * Automatic renewal provenance: the administrator-adopted baseline inherited and the merged Milo PRs it adds.
 * A renewal over other commits names no PRs and lists every path that differs from the inherited version.
 */
export interface BaselineRenewal {
  previousBaselineId: string
  pullIds: string[]
  changedPaths?: string[]
}
export interface Baseline extends Entity {
  sourceSha: string
  adoptedSha: string | null
  /** A replaced adoption, including an earlier adoption of the same version, becomes `stale`. */
  status: 'candidate' | 'incomplete' | 'awaiting_merge' | 'adopted' | 'stale'
  /**
   * Why an adoption stopped holding for something other than the default branch moving on: the active
   * profile's harness instructions changed, or the repository was reconnected. Only an administrator's review
   * adopts after that; an automatic renewal never inherits it.
   */
  invalidatedBy?: 'harness' | 'connection'
  coverage: Coverage[]
  changes: BaselineChange[]
  renewal?: BaselineRenewal
  conflicts: string[]
  summary: string
  toolVersion: string
  runId: string
  ontologyId: string | null
  pullId: string | null
  adoptedBy: string | null
  /**
   * The verification of the factory definition the candidate carries or the commit holds; absent when the
   * commit has no `MILO.md` and the project no draft.
   */
  factoryVerification?: import('./factory.js').BaselineFactoryVerification
}
/**
 * A business term of one bounded context. Its identity is its id together with its context, so a
 * same-named term of another context is a different concept. A `correspondsTo` relation may link terms of
 * different contexts only, and each keeps its own meaning.
 */
export interface OntologyConcept {
  id: string
  contextId?: string
  name: string
  meaning: string
  importance: Importance
  evidence: Evidence[]
  sourceVerdict: 'stated' | 'inferred' | 'conflicting' | 'unconfirmed'
}
/** A relation between two concepts, identified by both concept ids and its kind; a model states each identity once. */
export interface OntologyRelation {
  from: string
  to: string
  meaning: string
  evidence: Evidence[]
  kind: 'hasPart' | 'refersTo' | 'correspondsTo'
  sourceVerdict: 'stated' | 'inferred' | 'conflicting' | 'unconfirmed'
}
export interface Ontology extends Entity {
  turtle: string
  baselineId: string
  sourceSha: string
  status: 'candidate' | 'adopted' | 'stale' | 'incomplete'
  concepts: OntologyConcept[]
  relations: OntologyRelation[]
  uncertainties: string[]
  toolVersion: string
  adoptedBy: string | null
  businessModel?: BusinessModel
  /** The project's latest adoption when this candidate was recorded; null for a project's first model. */
  previousId?: string | null
  /**
   * How the candidate differs from `previousId`: `initial` without one; `relocation` when meaning, Turtle and
   * every element's cited bytes and quotations are equal so only file locations moved, the only kind that
   * may later renew that adoption without a new meaning review; `meaning` for anything else, which waits
   * for an administrator or designated domain expert to adopt it.
   */
  changeKind?: 'initial' | 'relocation' | 'meaning'
}
export type SourceVerdict = 'stated' | 'inferred' | 'conflicting' | 'unconfirmed'
export interface BusinessElement {
  id: string
  name: string
  meaning: string
  evidence: Evidence[]
  sourceVerdict: SourceVerdict
}
export interface BoundedContext extends BusinessElement {
  responsibility: string
}
export interface BusinessContractElement extends BusinessElement {
  contextId: string
  realizations: Evidence[]
  unresolvedReason: string | null
}
export interface BusinessRule extends BusinessContractElement {
  stepIds: string[]
}
export interface BusinessStep extends BusinessContractElement {
  processId: string
  inputs: string[]
  outputs: string[]
  predecessors: string[]
  ruleIds: string[]
}
export interface BusinessHandoff extends BusinessContractElement {
  fromStepId: string
  toStepId: string
  eventId: string
  policyId: string
  condition: string
}
/**
 * Source verdicts are evidence claims. Only the containing ontology's current adoption by an administrator or
 * a designated domain expert makes the model the project's business meaning; it never grants permissions.
 */
export interface BusinessModel {
  contexts: BoundedContext[]
  rules: BusinessRule[]
  steps: BusinessStep[]
  handoffs: BusinessHandoff[]
  coverage: Record<
    'contexts' | 'rules' | 'flows' | 'handoffs',
    {
      status: 'complete' | 'not_applicable' | 'unknown'
      reason: string
      evidence: Evidence[]
    }
  >
}
export interface OntologyInput {
  concepts: OntologyConcept[]
  relations: OntologyRelation[]
  turtle?: string
  businessModel?: BusinessModel
}
/** A proposed unit of work records responsibility and scope, never permission to dispatch it. */
export interface WorkUnit {
  id: string
  contextId: string
  responsibility: string
  ruleIds: string[]
  stepIds: string[]
  handoffIds: string[]
  allowedPaths: string[]
  realizations: Evidence[]
  preconditions: { stepId: string; condition: string; evidence: Evidence[] }[]
  evidence: Evidence[]
  sourceVerdict: SourceVerdict
}
export interface SharedWorkScope {
  id: string
  responsibility: string
  contextIds: string[]
  ruleIds: string[]
  allowedPaths: string[]
  evidence: Evidence[]
  sourceVerdict: SourceVerdict
}
/**
 * How a required scenario is judged in this repository before merge: an existing registered development check, a
 * new test attached at a named repository interface, or a registered required external CI. A scenario that is
 * observable but cannot run in this repository's isolation before merge is `not_checkable` and proceeds with
 * its reason recorded. An outcome observable only after deployment is an evaluation metric, never a method here.
 */
export type ScenarioVerificationKind = 'registered_check' | 'new_test' | 'required_ci' | 'not_checkable'
/** How each pre-merge check method reads on the ticket and on the console. */
export const SCENARIO_VERIFICATION_LABELS: Record<ScenarioVerificationKind, string> = {
  registered_check: '등록 검사',
  new_test: '새 테스트',
  required_ci: '필수 외부 CI',
  not_checkable: '병합 전 검사 불가',
}
/**
 * The pre-merge judgment the analysis claims for a scenario. `detail` names the check, interface or CI, or for
 * `not_checkable` the reason it cannot run before merge. `evidence` is the repository basis that the method is
 * possible: every checkable kind cites it; `not_checkable` may cite none. The control service checks that the
 * claim is complete and cited literally, never that the method succeeds. `source` says whether the request states
 * this check method or the analysis supplemented it, apart from whether the request states the scenario itself:
 * a stated success condition often comes without a way to check it.
 */
export interface ScenarioVerification {
  source: 'request' | 'supplemented'
  kind: ScenarioVerificationKind
  detail: string
  evidence: Evidence[]
}
/** Check references name registered checks. The scenario neither executes commands nor replaces required checks. */
export interface BusinessScenario {
  id: string
  /**
   * `request` when the request states this success condition; `supplemented` when the analysis derived it from
   * the request's stated intent and goal because the request named none or did not cover them. Kept apart so a
   * reader can tell which criteria still rest on the analysis rather than on the requester.
   */
  source: 'request' | 'supplemented'
  criterion: string
  input: string
  expectedOutcome: string
  /**
   * Whether the expected outcome is behavior the request changes (a bug fix, a new feature or a contract
   * change) or behavior it must preserve. Fixed before code work; without it a scenario can never have
   * executed evidence and, if the evaluation accepts it, is recorded as accepted without execution evidence.
   */
  behavior?: 'changed' | 'preserved'
  ruleIds: string[]
  handoffIds: string[]
  checkRefs: string[]
  evidence: Evidence[]
  verification: ScenarioVerification
}
/** Selected business meaning is checked against the adopted model, or fixed source evidence when disabled. */
export interface WorkScope extends BusinessModel {
  basis: 'ontology' | 'source'
  concepts: (OntologyConcept & { contextId: string })[]
  workUnits: WorkUnit[]
  sharedScope: SharedWorkScope[]
  scenarios: BusinessScenario[]
  importanceEvidence: Evidence[]
  uncertainties: string[]
}
/** The observed discrepancy must cite actual source behavior and the implemented contract for its scenario's rules. */
export interface ContractDiscrepancy {
  scenarioId: string
  ruleIds: string[]
  expected: string
  actual: string
  contract: Evidence[]
  evidence: Evidence[]
}
export interface Analysis {
  kind: RequestKind
  summary: string
  affectedPaths: string[]
  checkCandidates: string[]
  evidence: Evidence[]
  importance: Importance
  uncertainties: string[]
  contractChanges: boolean
  baselineId: string
  sourceSha: string
  ontologyId: string | null
  requestRevision: number
  /** Absent on historical records. New candidates without scope remain incomplete. */
  workScope?: WorkScope
  discrepancies?: ContractDiscrepancy[]
  /**
   * Repositories outside the connected project that the request also needs, as the analysis reported them.
   * Any entry keeps the request waiting for clarification; it never widens the project's repository access.
   */
  otherRepositories?: string[]
  /** A proposed split into dependent child requests; the controller validates it and may discard it. */
  subtasks?: { key: string; title: string; goal: string; dependsOn: string[] }[]
  /** Work found outside the request's scope, which becomes discovered requests. */
  discoveries?: { title: string; summary: string }[]
  /** Canonical revisions are recorded by the controller, never accepted from candidate output. */
  baselineRevision?: number
  ontologyRevision?: number | null
  requestSourceRevision?: string
}
/** Token use the runner observed. Totals come from Codex's absolute thread totals, counted once per report. */
export interface Usage {
  inputTokens: number
  outputTokens: number
  totalTokens?: number
  /** Codex turns the round took on its thread. */
  turns?: number
  /** The part of `inputTokens` Codex reported as cached input; never more than `inputTokens`. */
  cachedInputTokens?: number
}
/**
 * The installation's prices a run's cost is estimated with: input, cached input and output tokens in USD per
 * million tokens, and Code Runtime active time in USD per hour.
 */
export interface CostPrices {
  inputPerMillion: number
  cachedInputPerMillion: number
  outputPerMillion: number
  runtimePerHour: number
}
/**
 * A run's estimated cost in USD, frozen with the prices of the end that computed it: (input − cached input),
 * cached input and output tokens at their prices per million, plus active hours at the hour price. An
 * estimate, never a bill, and never a condition of any work.
 */
export interface RunCostEstimate {
  usd: number
  prices: CostPrices
  /** When the end that froze it was written. */
  at: number
}
/** The latest rate-limit windows Codex reported; observability only, never a scheduling input. */
export interface RateLimitSnapshot {
  observedAt: number
  windows: {
    name: string
    usedPercent: number | null
    windowMinutes: number | null
    resetsAt: number | null
  }[]
}
/** A request's original ticket as last read; kept for selection, ordering and reconciliation. */
export interface TicketSnapshot {
  /** The human-readable key such as `ABC-123`. */
  identifier: string | null
  /** The provider's state name, spelled as the provider spells it. */
  state: string | null
  /** Normalized: trimmed, lowercase, without blanks or duplicates. */
  labels: string[]
  /** Lower is more urgent; 1 to 4 sort first. */
  priority: number | null
  createdAt: number | null
  observedAt: number
}
export interface WorkRequest extends Entity {
  title: string
  body: string
  initiatorId: string
  assigneeId: string | null
  logicalKey: string
  predecessorId: string | null
  source: { provider: EventProvider | 'direct'; objectId: string; revision: string; url: string | null }
  /**
   * `split`: the analysis divided the request into child requests and it waits for them; `done`: every child
   * merged or ended without a change.
   */
  state:
    | 'received'
    | 'analyzing'
    | 'needs_clarification'
    | 'needs_decision'
    | 'ready'
    | 'no_change'
    | 'cancelled'
    | 'split'
    | 'done'
  analysis: Analysis | null
  /** The request this one was split from or discovered in; depth is 1, so such a request has no children. */
  parentId?: string | null
  /** How Milo created it from its parent: a subtask of the split, or work discovered outside its scope. */
  origin?: 'subtask' | 'discovery' | null
  /** Sibling subtasks whose change must merge, or end without one, before this subtask's code work starts. */
  dependsOn?: string[]
  decisionIds: string[]
  /**
   * The returned decision revision whose redraft the request's limits refused, so it is not tried again by itself.
   * It says nothing once the decision has another revision or a later redraft started.
   */
  redraftRefused?: DecisionRedraft
  /** Source text before recorded answers were appended. Absent when no answer was recorded. */
  sourceBody?: string
  /** Answers by the request owner to clarification questions, carried into later source revisions. */
  answers?: RequestAnswer[]
  /** The original ticket as last read; absent for direct requests and events without ticket metadata. */
  ticket?: TicketSnapshot | null
  /**
   * The Milo ticket review section the ticket's body carried when this revision was taken in, its secrets removed.
   * It is read only to recover a verdict Milo has no record of, and only once its seal checks out; it is never the
   * request's content and grants nothing.
   */
  ticketReviewSection?: import('./ticket-review.js').TicketReviewSection | null
  /**
   * Set while the original ticket is outside the active states, lost a required label, or can no longer be
   * read (deleted, or no longer visible to the connection): no new run starts, running work receives stop
   * intent, and branch, pull request and usage are kept for the resumption. `reason` says which.
   *
   * `review`: a person took Milo's confirmed ticket review label off the ticket, so the content is reviewed again.
   * The revisions the earlier review admitted wait under it — no run, publication, merge or target integration,
   * their running work stopped — while the newest revision is reviewed; only a pass releases it. The ticket's
   * state never releases it.
   */
  hold?: { reason: 'inactive' | 'unroutable' | 'missing' | 'review'; since: number } | null
  /**
   * An edit taken in while the ticket carried Milo's confirmed ticket review label for its reviewed revision:
   * recorded as an input revision, but no work input. It replaces no revision, is not analysed and starts
   * nothing, so work keeps the reviewed content, until a person takes the label off, which reviews it.
   */
  unapplied?: boolean
  /**
   * The removal of the request's cached workspace once it ended: attempts so far, when last tried, whether
   * it was removed (null while unconfirmed) and the `before_remove` hook's result, redacted and truncated.
   */
  workspaceDiscard?: {
    attempts: number
    at: number
    discarded: boolean | null
    hook?: HookResult | null
  } | null
  /**
   * Set only on the factory canary's request, which Milo makes once a UTC day in the installation's canary project:
   * the day (`YYYY-MM-DD`) it is the canary of, when its bound ends (milliseconds since the epoch), its judgment —
   * `running` until it is judged once, `passed` or `failed` then — when it was judged, and when its cleanup (its
   * work ended, its pull requests closed unmerged and their branches deleted where the provider allows) completed.
   */
  canary?: {
    day: string
    deadline: number
    outcome: 'running' | 'passed' | 'failed'
    judgedAt: number | null
    cleanedAt: number | null
  }
}
/** An answer is fixed request input for later analysis. It grants no authority. */
export interface RequestAnswer {
  actorId: string
  at: number
  questions: string[]
  body: string
}
/** Ownership is a reviewable claim; only an exact user review can confirm a new owner or independent branch. */
export interface DecisionScope {
  contextIds: string[]
  ruleIds: string[]
  handoffIds: string[]
  scenarioIds: string[]
  owner: {
    path: string
    question: string
    boundary: string
    mode: 'reuse' | 'amend' | 'new' | 'branch'
    rationale: string | null
    branchOf: string | null
  }
}
/** The controller fingerprints a same-project candidate. Decision review never adopts that candidate. */
export interface DecisionAdoptionPrerequisite {
  kind: 'ontology' | 'profile'
  id: string
  revision: number
  digest: string
  impact: string
}
/** What the person who returned a decision revision asked for. It is input to the redraft, never an approval. */
export interface DecisionOpinion {
  action: 'request_changes' | 'reject'
  body: string
  actorId: string
  at: number
  /** The revision that was reviewed. */
  revision: number
}
export interface Decision extends Entity {
  requestId: string
  title: string
  body: string
  verification: string[]
  prerequisites: string[]
  basis: string
  status: 'proposed' | 'approved' | 'changes_requested' | 'rejected'
  approvedBy: string | null
  approvedPrerequisites: FrozenDecision[]
  /** Absent on historical records; missing validated scope cannot authorize new execution. */
  scope?: DecisionScope
  originalRequest?: Pick<WorkRequest, 'title' | 'body' | 'source'>
  requiredScenarios?: BusinessScenario[]
  owningContracts?: Evidence[]
  adoptionPrerequisites?: DecisionAdoptionPrerequisite[]
  /**
   * The opinion of the latest return, kept with the candidate that was redrafted from it. Absent before a return and
   * on decisions returned without one, which Milo does not redraft by itself.
   */
  opinion?: DecisionOpinion
}
/** A returned decision and the revision its return made. */
export interface DecisionRedraft {
  decisionId: string
  revision: number
}
export interface FrozenDecision {
  id: string
  revision: number
  digest: string
}
export interface CheckResult {
  name: string
  command: string[]
  exitCode: number | null
  status: 'passed' | 'failed' | 'unknown'
  durationMs: number
  summary: string
}
/** The phases a change run repeats, plan → build → evaluate; recorded on the run, each worked as its own execution. */
export type ChangePhase = 'planning' | 'building' | 'evaluating'
/** The re-plans a change run may make after its first plan. */
export const REPLAN_LIMIT = 3
/** How the build exposes one required scenario and how the evaluation tests it; planner output, never authority. */
export interface PlannedScenario {
  scenarioId: string
  /** The observable interface the build provides: commands, modules and functions, routes, inputs and outputs. */
  interface: string
  /** How the scenario is tested without network, credentials or installed dependencies. */
  testMethod: string
}
/** What a plan phase returns before the control service adopts it. */
export interface PlanOutput {
  scenarios: PlannedScenario[]
  /** The planner's public notes for the build; the evaluator, which never sees the code, does not receive them. */
  notes: string
  /** Approved scenarios the planner reports cannot be executed as approved or must change; the request returns to its decision. */
  scenarioProblems: { scenarioId: string; reason: string }[]
}
/**
 * A change run's evaluation plan as the control service adopted it: every required scenario once, with the
 * approved scenario's wording kept as it is. Fixed per revision; a re-plan adds a revision.
 */
export interface EvaluationPlan {
  revision: number
  scenarios: PlannedScenario[]
  notes: string
  /** Why the revision was made: absent for the first; for a re-plan, the round the evaluation judged and its feedback. */
  replanOf?: { round: number; feedback: string }
  createdAt: number
}
/**
 * What the evaluation chose after a result that did not pass: re-build keeps the plan and fixes the build,
 * re-plan revises how the scenarios are tested, accept takes scenarios no plan could execute as they are. The
 * evaluator's claim, never evidence that anything passed.
 */
export interface EvaluationVerdict {
  next: 'rebuild' | 'replan' | 'accept'
  feedback: string
}
export interface Run extends Entity {
  iterationId?: string
  evolutionId?: string
  reviewId?: string
  reviewGeneration?: number
  reviewRevision?: number
  reviewGuidanceSnapshot?: import('./evolution.js').ReviewAssessment
  requiredScenarios?: BusinessScenario[]
  reviewSnapshot?: import('./evolution.js').ReviewEvidence
  requestSnapshot?: import('./evolution.js').FrozenRequest | null
  /**
   * A baseline run's factory-definition draft, fixed when it was admitted: the draft revision and its digest. The
   * run verifies that revision when its commit has no `MILO.md`; a later draft waits for the next baseline.
   */
  factoryDraft?: { revision: number; digest: string } | null
  analysisSnapshot?: Analysis | null
  analysisResult?: Analysis
  businessVerification?: BusinessVerification
  /** Fixed before the first publication write; reading a lost result back uses the same branch. */
  publicationBranch?: string
  /** The draft decision fixed with the branch, so a settled receipt never depends on a recomputed rule. */
  publicationDraft?: boolean
  budget?: { id: string; limits: Limits }
  kind: TaskKind | PullTaskKind
  requestId: string | null
  logicalKey: string
  actorId: string
  originalActorId: string
  resumedBy: string[]
  status: RunStatus
  stage: string
  reason: string | null
  sourceSha: string
  baselineId: string | null
  ontologyId: string | null
  profile: Profile
  decisionIds: string[]
  decisionRevisions: FrozenDecision[]
  /** Set on a decision run that redrafts a returned decision from its opinion. */
  redraft?: DecisionRedraft
  basis: string
  activeMs: number
  rounds: number
  activeSince: number | null
  cancelRequested: boolean
  /** When the pending cancellation was first recorded; the 30-second termination deadline counts from it. */
  cancelRequestedAt?: number | null
  /**
   * When the dispatcher's judgement first found the work's stop (its cancellation or allowance end) come, for
   * that stop: a stop whose every notice was lost ends within 30 seconds of this judgement.
   */
  stopJudged?: { stop: number; at: number } | null
  /**
   * The conductor the work named when the dispatcher recorded its end as unconfirmed and sent the span of the
   * execution segment that record ended: a step of that conductor that still ends the same segment sends none.
   */
  segmentSpanned?: string | null
  /**
   * The pending stop intent came only from its request's hold: the work then ends held, and continues once
   * the hold is released, even when its end is established only after that. Any other stop clears it.
   */
  stoppedByHold?: boolean
  predecessorId: string | null
  /** The latest round's changes against the base commit: what the run delivers and its evidence describes. */
  changes: FileChange[]
  /**
   * Where the next round of a change run starts: the base commit plus these changes. Absent or `null` until a
   * round advanced it, which means the base commit itself. See `changeStart`.
   */
  checkpoint?: RunCheckpoint | null
  checks: CheckResult[]
  /** Trusted execution evidence is preserved with the run and the round that produced it. */
  workflowObservations?: import('./workflow.js').WorkflowObservation[]
  attempts: {
    round: number
    checks: CheckResult[]
    summary: string
    workflowObservations?: import('./workflow.js').WorkflowObservation[]
    businessVerification?: BusinessVerification
    /** The round's actual changes, kept when the round left the approved scope and later rounds replace them. */
    changes?: FileChange[]
    /** A model process of the round wrote nothing for the stall period and the round was stopped. */
    stalled?: boolean
    /** For a stalled round, the process that wrote nothing; absent means the modifying process. */
    stalledProcess?: 'modifying' | 'planning' | 'evaluating'
    /** The trusted runner saw this round cross an isolation boundary; it is evidence only. */
    isolationViolated?: boolean
    /** The fixed start point the round worked from. */
    start?: RoundStart
    /** Paths whose state this round changed relative to its start point. */
    roundPaths?: string[]
    /** Whether the round reused the request's cached workspace, and why it was made again. */
    workspace?: import('./ports.js').WorkspaceCacheUse
    /** The execution whose result this round accepted, so a later step never accepts it again. */
    workId?: string
    /** The plan revision the round built from. */
    planRevision?: number
    /** The workspace hooks the trusted runner reported for the round. */
    hooks?: HookResult[]
  }[]
  model: string | null
  toolVersion: string | null
  usage: Usage | null
  /**
   * The cost estimate the write that ended the run froze at that end's prices; absent while the run is not
   * ended, and for an end while any of the four prices was unset ('단가 없음'). Never changed after that end.
   */
  costEstimate?: RunCostEstimate
  /** The latest rate-limit windows Codex reported during the run. */
  rateLimits?: RateLimitSnapshot | null
  /**
   * An infrastructure failure (runtime not ready, connection lost) the scheduler retries after `dueAt`:
   * 10 s × 2^(failures − 1), capped by the profile's retry wait. It consumes neither rounds nor active time.
   */
  retry?: { failures: number; dueAt: number } | null
  /** Operational settings and the turn limit pinned when the run was dispatched. */
  execution?: { stallMs: number; readTimeoutMs: number; maxTurns: number }
  /**
   * The conductor that currently advances the run, recorded when the run is claimed. Only that conductor's
   * steps may start work for the run or record its outcome; a step of any other conductor is refused.
   * `confirmed` once the conductor's own execution is known to exist. `step` names the invocation of the
   * conductor's step that currently advances the run: each invocation records its own when it begins, so of
   * two invocations of the same step — a retried state machine task — only the later one may write.
   * `ended` once the end of the conductor's execution is known (the dispatcher pass that end started
   * records it): the conductor never counts as running again, whatever the running executions list.
   */
  conductor?: { id: string; since: number; confirmed: boolean; step: string | null; ended?: boolean } | null
  /** The execution the run's current step started, recorded before it is sent; a later step follows it. */
  workId?: string | null
  /** An administrator's settlement of the run's end after reads could not confirm it; absent otherwise. */
  settlement?: AdministratorSettlement | null
  resultId: string | null
  resultRevision?: number
  /** The preview screens of the latest round; the images are kept as separate screen records. */
  screens?: {
    screenId: string | null
    route: string
    side: 'base' | 'candidate'
    status: 'captured' | 'failed'
    reason: string | null
  }[]
  /**
   * The latest evaluation's UI test report, as the pull request body and the console list show it; the steps are
   * in its `uiTestReports` record. Removed when an evaluation reports none or a new build is accepted.
   */
  uiTestReport?: {
    reportId: string
    round: number
    planRevision: number
    status: 'ran' | 'skipped'
    skipReason: UiSkipReason | null
    scenarios: {
      scenarioId: string
      base: 'passed' | 'failed' | 'not_run'
      candidate: 'passed' | 'failed' | 'not_run'
      screenshots: number
    }[]
    refused: number
  }
  /** For `pull_review` and `pull_check`: the pull request and the exact remote state the task was admitted for. */
  pullTask?: {
    pullId: string
    headSha: string
    baseSha: string
    fingerprint: string
    /** A CI repair's evidence: each failing required CI and the provider's redacted, bounded failure text. */
    failures?: CiFailure[]
  }
  /**
   * A replay of an evaluation case for a benchmark comparison: it works from the case's fixed source version
   * and inputs under one profile, never publishes, and is no request's work.
   */
  benchmark?: { id: string; arm: 'current' | 'candidate'; caseKey: string }
  /**
   * The Factory Milo loop's improvement request: a change run of no ticket request that works the points of one
   * pattern review in one workspace, plan → build → evaluate like a product request, its evaluation the
   * benchmark comparison of the definition it built. Its result is published as one commit of one pull request.
   */
  improvement?: {
    reviewId: string
    points: ImprovementPoint[]
    /** The one commit the run publishes once its evaluation decided: its final changes. */
    commit?: FileChange[]
    /**
     * The MILO.md digest of the commit the batch works from (`null`: it has none), recorded when its work
     * starts: a definition the project had before the batch is never held as the batch's change.
     */
    baseDefinition?: string | null
    /** The build round the current comparison evaluates; a later build starts a comparison of its own. */
    comparedRound?: number
    /** The MILO.md text that comparison compared (`null`: the build left it as the base has it). */
    comparedContent?: string | null
    /** Each evaluation's failures, in order: the same failures ending three rounds stop the request. */
    evaluations?: { round: number; failures: string[] }[]
    /** Whether that commit is published. */
    published?: boolean
    /**
     * The kept evaluation cases its comparison replays, fixed when the batch started; archiving one later
     * leaves it in. Active cases beyond the comparison's case limit are named as left out.
     */
    caseIds: string[]
    casesLeftOut: string[]
    /** The grouped requests' change runs whose fixed probes the comparisons replay, fixed when the request was made. */
    originRunIds?: string[]
    /** Every comparison the request's evaluations started, whose replays spend the request's allowance. */
    comparisonIds?: string[]
    /**
     * The registered checks whose failures the batch's latest build is answerable for: those it added to
     * `MILO.md` and those whose files it changed. Absent when it answers for none, as on a batch built before it
     * was recorded.
     */
    enforcingChecks?: string[]
    /** What the batch's changes weaken against its base; such a batch's definition is never activated. */
    weakening?: string[]
    /** What only a person can judge as weakening or not, such as removed instruction lines; it stays a draft. */
    unconfirmed?: string[]
    /** The bundle and comparison of the pull request head's definition, once it was published. */
    evolutionId?: string
    benchmarkId?: string
    /** Why the pull request stays a draft; the compared head is the candidate definition's source commit. */
    draftReason?: string | null
    /**
     * The comparison of the batch that is starting (`id`, since `at`), from before its definition is read until
     * its bundle and comparison are recorded or it starts nothing. Meanwhile an administrator cannot end the
     * batch, and an ended batch is never claimed, so no ended batch gets a bundle or a comparison. A claim
     * lives only as long as its comparison may still record; an older one refuses nothing.
     */
    comparing?: { id: string; at: number }
    /**
     * Why the batch ended before it was presented or decided, by Milo (`actorId` null: its publication could no
     * longer be admitted) or by an administrator. An ended batch is published and compared no more, and the
     * findings it held count again.
     */
    ended?: { reason: string; actorId: string | null; at: number }
    /**
     * When the activated batch's definition stopped being the project's active profile: `actorId` activated
     * `profileId` in its place at `at`, a rollback when that is the profile the batch replaced. The batch's
     * adopted state ends there, once; its recurrence watch then proposes no rollback of it and counts no
     * later work as its own.
     */
    deactivated?: { at: number; actorId: string; profileId: string; rollback: boolean }
  }
  /** Evaluation probes fixed by the first evaluation of the current plan revision; never part of the modifier's input. */
  evaluationProbes?: EvaluationProbe[]
  /**
   * UI tests fixed by the first evaluation of the current plan revision, also when its judge stalled; never part
   * of the modifier's input.
   */
  evaluationUiTests?: UiTest[]
  /**
   * The phase a change run's next or current execution works; absent before its first, which plans. Recorded
   * as each phase's result is accepted, so a resumed run continues where it stood.
   */
  phase?: ChangePhase
  /**
   * When the change run began the current execution of its recorded phase; an execution a later step follows
   * keeps the time its phase began. Absent before the first phase starts.
   */
  phaseSince?: number
  /**
   * Why the run's latest execution ended on its work template, kept as the reason of the draft its changes
   * are then delivered as, on every path that records the delivery. Cleared when the run is resumed or
   * records a new attempt.
   */
  templateError?: string | null
  /** The plans the change run adopted, oldest first; the last one is current. */
  plans?: EvaluationPlan[]
  /**
   * The latest evaluation: the evaluator's choice and feedback, and what the run followed. Its feedback goes only
   * to the phase it followed — a re-plan's to the next plan, a re-build's to the next build. Absent before any.
   */
  evaluation?: {
    round: number
    planRevision: number
    verdict: EvaluationVerdict
    followed: 'pass' | 'rebuild' | 'replan' | 'accept' | 'stop'
  } | null
  /** The plan phases the change run worked, the first plan included; at most 1 + REPLAN_LIMIT. */
  planAttempts?: number
  /** Why the control service did not adopt the run's latest plan; the next plan receives it. Null once one is adopted. */
  planRejection?: string | null
  /** The plan and evaluation executions whose results the run accepted, the latest few, so none is followed again. */
  phaseWorkIds?: string[]
  /** Approved scenarios a plan reported as not executable as approved; the request then returned to its decision. */
  planReview?: { problems: PlanOutput['scenarioProblems']; at: number } | null
  /** The validated output of a `pull_review` and the review revision that produced it; candidate evidence only. */
  pullReview?: {
    review: import('./review-tiers.js').PullReview
    revision: import('./review-tiers.js').ReviewRevision
  }
}
/** Derived from actual file changes and trusted checks against the frozen business scenarios, never a model success flag. */
export interface BusinessVerification {
  assessment?: BusinessAssessment
  sourceSha: string
  scopeDigest: string
  changeDigest: string
  checkDigest: string
  profileDigest: string
  verdict: 'passed' | 'violated' | 'unknown'
  reasons: string[]
  sharedScope: {
    id: string
    contextIds: string[]
    responsibility: string
    paths: string[]
    ruleIds: string[]
  }[]
  workUnits: { id: string; contextId: string; paths: string[]; ruleIds: string[]; handoffIds: string[] }[]
  scenarios: {
    id: string
    criterion: string
    input: string
    expectedOutcome: string
    ruleIds: string[]
    handoffIds: string[]
    checkRefs: string[]
    status: 'passed' | 'failed' | 'unknown'
    checks: CheckResult[]
    behavior?: BusinessScenario['behavior']
    /**
     * Executed when a fixed probe's receipts prove the scenario; unexecuted when the evaluation accepted it
     * without execution evidence because no plan could execute it, which leaves it unconfirmed for review.
     */
    evidence?: 'executed' | 'unexecuted' | 'none'
    /** The probe receipt the status rests on, with redacted output. */
    probe?: ProbeReceipt
  }[]
}
/**
 * An evaluation phase's result. The evaluator never sees the code: it wrote the probes from the plan alone, and
 * the trusted runner ran them on the fixed base and the candidate and binds the receipts to the exact change.
 */
export interface BusinessAssessment {
  sourceSha: string
  scopeDigest: string
  changeDigest: string
  checkDigest: string
  /** The plan revision the probes were written from. */
  planRevision: number
  /** The probes this evaluation ran: written by the first evaluation of the plan revision, then fixed. */
  probes: EvaluationProbe[]
  /** The runner's own receipts of running each probe on the fixed base and on the candidate. */
  receipts: ProbeReceipt[]
  /** The evaluator's choice once the receipts did not prove every scenario; absent otherwise. */
  verdict?: EvaluationVerdict
}
/**
 * An executable check the independent evaluation wrote for one scenario, outside the candidate change. The
 * modifying agent never receives it; the runner executes it on the fixed base and on each candidate.
 */
export interface EvaluationProbe {
  scenarioId: string
  files: { path: string; content: string }[]
  command: string[]
}
export interface ProbeOutcome {
  status: 'passed' | 'failed' | 'unknown'
  exitCode: number | null
  /** A bounded excerpt of what the probe printed; untrusted output, redacted before anyone sees it. */
  output: string
}
/** What the runner observed running one fixed probe, identified by its digest, on the base and the candidate. */
export interface ProbeReceipt {
  scenarioId: string
  digest: string
  base: ProbeOutcome
  candidate: ProbeOutcome
}
/** The keys a UI test step may press. */
export const UI_KEYS = [
  'Enter',
  'Tab',
  'Escape',
  'Backspace',
  'Space',
  'ArrowUp',
  'ArrowDown',
  'ArrowLeft',
  'ArrowRight',
] as const
export type UiKey = (typeof UI_KEYS)[number]
/** The element a UI test step operates or checks: by accessible role and name, accessible name, or data-testid. */
export type UiTarget =
  { by: 'role'; role: string; name: string } | { by: 'name'; name: string } | { by: 'testId'; testId: string }
/** What a UI test step checks: an element shown or hidden, a text on the page, or the page's path. */
export type UiAssert =
  | { kind: 'visible' | 'hidden'; target: UiTarget }
  | { kind: 'text'; text: string }
  | { kind: 'path'; route: string }
/**
 * What a fill step types: a text, or one field of a declared test account by name, which the runner puts in
 * only when it runs the step, so the evaluator never sees the value.
 */
export type UiValue =
  { from: 'text'; text: string } | { from: 'account'; account: string; field: 'username' | 'password' }
/** One declared UI test step; the runner drives the browser by the step, and a page never runs the step's code. */
export type UiStep =
  | { action: 'goto'; route: string }
  | { action: 'click'; target: UiTarget }
  | { action: 'fill'; target: UiTarget; value: UiValue }
  | { action: 'press'; key: UiKey }
  | { action: 'waitFor'; target: UiTarget; state: 'visible' | 'hidden' }
  | { action: 'expect'; assert: UiAssert }
  | { action: 'screenshot'; label: string }
/**
 * The UI test an evaluator wrote for one scenario, from the plan alone. With an account the runner first signs in
 * as it through the administrator's declared login. Review evidence only: it never decides a scenario.
 */
export interface UiTest {
  scenarioId: string
  account?: string
  steps: UiStep[]
}
/** Why the runner refused one UI test file; a refused test never runs and never touches the evaluation. */
export interface UiRefusal {
  file: string
  scenarioId: string | null
  reason:
    | 'unsafe_path'
    | 'over_limit'
    | 'malformed'
    | 'unknown_scenario'
    | 'duplicate'
    | 'unknown_account'
    | 'no_login'
    | 'too_many_screenshots'
    | 'probe_file'
}
/**
 * Why an evaluation ran no UI test: it had none, a scenario failed, a scenario lacked execution evidence the
 * evaluation did not accept, the evaluation did not finish, or no time was left.
 */
export type UiSkipReason = 'no_tests' | 'scenario_failed' | 'unproven' | 'not_run' | 'time_exhausted'
/** One side's (base or candidate) start of its UI tests. Log and browser are untrusted text, account values masked. */
export interface UiSideRun {
  ran: boolean
  reason:
    | 'preparation_failed'
    | 'not_ready'
    | 'seed_failed'
    | 'seed_timed_out'
    | 'browser_failed'
    | 'timed_out'
    | 'time_exhausted'
    | null
  /** The side workspace's `after_create`, when the profile has one; never one of the round's hooks. */
  preparation: { status: import('./ports.js').HookResultStatus; durationMs: number } | null
  log: string | null
  browser: string | null
}
/** One step's result; a login step is the administrator's declared login before the evaluator's steps. */
export interface UiStepRun {
  phase: 'login' | 'test'
  status: 'passed' | 'failed' | 'skipped'
  durationMs: number
  failure: 'not_found' | 'ambiguous' | 'timeout' | 'mismatch' | 'navigation' | 'unavailable' | null
  /** What the page showed instead; untrusted page text, account values masked. */
  observed: string | null
  screen: { status: 'captured' | 'omitted' | 'failed'; screenId: string | null; path: string | null } | null
}
/** One UI test on one side. */
export interface UiTestRun {
  status: 'passed' | 'failed' | 'not_run'
  reason: 'side_not_run' | 'time_exhausted' | 'login_failed' | null
  steps: UiStepRun[]
}
/**
 * One evaluation's UI test report: the tests it ran on the base and the candidate, step by step, the captures kept
 * as screen records. Review evidence only: it never decides a scenario, eligibility or a review tier.
 */
export interface UiTestReport extends Entity {
  runId: string
  /** The round of the evaluation that judged the attempt. */
  round: number
  planRevision: number
  status: 'ran' | 'skipped'
  skipReason: UiSkipReason | null
  sides: { base: UiSideRun; candidate: UiSideRun } | null
  tests: UiTest[]
  refused: UiRefusal[]
  results: { scenarioId: string; base: UiTestRun; candidate: UiTestRun }[]
}
export interface DiffFile {
  path: string
  previousPath: string | null
  additions: number
  deletions: number
  patch: string | null
  kind: 'text' | 'binary' | 'renamed' | 'generated' | 'unknown'
}
/** One failing required CI as a repair round receives it; the excerpt is untrusted provider text. */
export interface CiFailure {
  name: string
  status: 'failed'
  excerpt: string | null
}
export interface CiCheck {
  name: string
  headSha: string
  baseSha: string | null
  status: 'passed' | 'failed' | 'pending' | 'unknown'
  trusted: boolean
  enforced: boolean
  /**
   * The provider's identity of the execution this result comes from, such as a check run or build id; a
   * re-run is a new execution with a new identity. Absent or null when the provider names none.
   */
  execution?: string | null
}
export interface RemotePull {
  remoteId: string
  url: string
  branch: string
  baseBranch: string
  headSha: string
  baseSha: string
  state: 'open' | 'closed' | 'merged'
  /**
   * The commit the provider's merge put on the target branch, read only from a merged pull request;
   * absent while open or when the provider does not say.
   */
  mergeCommitSha?: string
  draft: boolean
  title: string
  files: DiffFile[]
  complete: boolean
  labels: string[]
  checks: CiCheck[]
  approvalsSatisfied: boolean | null
  /**
   * Approvals the repository's own protection requires of every pull request, as the provider reports it:
   * absent when the provider has no such count, null when it cannot state it (an unreadable protection or
   * approval rule). Milo requires at least as many qualified approvals and never merges while it is null.
   */
  requiredApprovals?: number | null
  protectionSatisfied: boolean | null
  conflict: boolean | null
  /** Whether the head already contains the current target tip; absent or null when the provider cannot say. */
  upToDate?: boolean | null
  mergeQueued: boolean
  /** Human PR review and conversation comments; untrusted feedback evidence, never approval. */
  comments?: PullComment[]
}
export interface PullComment {
  id: string
  author: string
  kind: 'review' | 'comment'
  state: string | null
  body: string
  at: number
}
/** A tier judgment fixed for one exact remote state and its review inputs; any change makes it stale. */
export interface PullTierJudgment extends TierJudgment {
  fingerprint: string
  headSha: string
  at: number
}
export interface Pull extends Entity {
  mergeOperationKey?: string
  runId: string
  logicalKey: string
  remote: RemotePull
  testedHeadSha: string | null
  publishedHeadSha: string | null
  developmentPassed: boolean
  /** The review tier of the current remote state; null or absent while none is established. */
  tierJudgment?: PullTierJudgment | null
  /** Inputs of the current judgment, so a floor change is synthesized again without a new review. */
  tierBasis?: Omit<import('./review-tiers.js').TierInput, 'floor'> | null
  /** A human raise that stays the minimum tier while the pull request is open. */
  tierFloor?: import('./review-tiers.js').TierFloor | null
  /** The Milo tier label Milo confirmed on the provider; null or absent when none. */
  tierLabel?: import('./review-tiers.js').ReviewTier | null
  /**
   * The one Milo tier comment and the digest of the body Milo confirmed there; `shows` is true while that
   * body shows a tier and false once it says no tier applies.
   */
  tierComment?: { id: string; digest: string; shows?: boolean } | null
  /**
   * Every head Milo itself published on this branch. A commit of the head outside this list is a human
   * commit: it needs a re-check and re-review, and its author's approval does not count.
   */
  publishedHeads?: string[]
  /**
   * The head whose change the delivered run's own scenario results prove: the head its publication produced.
   * A head Milo integrated or repaired afterwards is a different change with no scenario results until
   * probes run on it, like a person's commit.
   */
  provedHeadSha?: string | null
  /** The reviewer request Milo confirmed on the provider for one head and tier. */
  reviewRequest?: {
    headSha: string
    tier: import('./review-tiers.js').ReviewTier
    identities: string[]
    digest: string
    /**
     * True for a CodeCommit hold that set only the approval rule and named nobody in a comment; a judgment's
     * request of the same rule still names its reviewers.
     */
    ruleOnly?: boolean
  } | null
  /**
   * What Milo's confirmed reviewer requests leave on the provider, across heads since a push keeps them: the
   * identities Milo asked for and has not withdrawn, and on CodeCommit the count of Milo's approval rule,
   * whose pool is exactly those identities (null on GitHub). Null or absent while Milo has none there.
   */
  providerReview?: { identities: string[]; required: number | null } | null
  /**
   * CodeCommit only: the head whose judged tier needed no approval, so Milo left it without an approval rule
   * of its own; a later request of Milo's replaces it. Like a request of the head, it is the judged rule the
   * head keeps while that judgment stands or its review stopped; once an input change voids the judgment, the
   * head is held until it is judged again.
   */
  ruleFreeHeadSha?: string | null
  /**
   * CodeCommit only: the head whose judgment a rubric revision's activation, pause or archive voided, so the
   * rule Milo set or left out for it (see `ruleFreeHeadSha`, `reviewRequest`), even one of the high tier's
   * count, is no longer the rule it keeps: until Milo's next rule of the head is recorded, it is held like a
   * head that is not judged. A judgment any other input change voids drops its judged rule the same way
   * without a mark, while a hold of the high tier's count stays (see `Automation.unheld`).
   */
  voidedRuleHeadSha?: string | null
  /** Qualified approvals Milo counted for the current head when it last decided about merging. */
  approvals?: import('./approvals.js').ApprovalCount | null
  /** The target commit Milo last integrated into the branch; absent means the delivered run's base. */
  integratedBase?: string | null
  /** Heads whose failed required CI Milo already re-ran once. */
  ciReruns?: string[]
  /**
   * The one CI re-run Milo sent for the latest re-run head: the failed required checks it asked for, the
   * execution each one replaced, and the checks the provider re-ran, as it answered or a read-back showed;
   * `rerun` stays null while that is unclear.
   */
  ciRerun?: {
    headSha: string
    names: string[]
    replaced: Record<string, string | null>
    rerun: string[] | null
  } | null
  /**
   * Required CI whose results disagreed on one head (the latest 20 kept): a check Milo re-ran after it failed
   * (`first`) that a later read of the same head showed passed in another execution (`rerun`). One record per
   * head and check; a new head starts without any, and no CI repair round opens for a check flaky on the
   * current head.
   */
  ciFlaky?: {
    name: string
    headSha: string
    first: CiCheck['status']
    rerun: CiCheck['status']
    at: number
  }[]
  /** Heads for which Milo already opened a CI repair round, one per head and failure. */
  ciRepairs?: string[]
  /** Why Milo leaves the current head's failing required CI to people. */
  ciRepair?: {
    headSha: string
    /**
     * `outcome_unknown` while a Milo commit on the pull request waits for its outcome to be read back;
     * `paused` while its request does not stand behind the change, such as while it is held.
     */
    state: 'exhausted' | 'unresolved' | 'human_commits' | 'outcome_unknown' | 'paused'
    reason: string
  } | null
  /**
   * Who merged the pull request as Milo observed it: Milo through its own merge admission, or a person on the
   * provider. `required` is the approvals the merged head's current judgment required and `approved` the
   * qualified approvals Milo counted for that head; null when there was no judgment or no readable count.
   */
  mergedBy?: { by: 'milo' | 'person'; required: number | null; approved: number | null } | null
  /** Why Milo could not integrate the target into this pull request, for the current head. */
  landing?: {
    headSha: string
    /**
     * `outcome_unknown` while a Milo commit on the pull request waits for its outcome to be read back;
     * `paused` while its request does not stand behind the change, such as while it is held.
     */
    state: 'unresolved' | 'exhausted' | 'human_commits' | 'outcome_unknown' | 'paused'
    reason: string
  } | null
  mergeState:
    | 'not_requested'
    | 'ci_waiting'
    | 'review_waiting'
    | 'reviewer_shortage'
    | 'integration_needed'
    | 'blocked'
    | 'queued'
    | 'merged'
    | 'unknown'
  mergeReasons: string[]
}
export interface Example extends Entity {
  remote: RemotePull
  /** The tier a person judged for this pull request; absent on examples marked before review tiers. */
  tier?: import('./review-tiers.js').ReviewTier
  purpose: 'training' | 'validation'
  markedBy: string
  explanation: string
  /**
   * Operating feedback that contradicts a Milo pull request's judged tier: a reviewer's tier objection, or a
   * revert or defect after its merge, linked to the judgment it contradicts. It is a validation case for a
   * new rubric revision; by itself it changes no rubric and no processing mode.
   */
  counterexample?: {
    kind: 'objection' | 'revert' | 'defect'
    pullId: string
    judgment: Pick<
      PullTierJudgment,
      | 'tier'
      | 'judged'
      | 'requiredApprovals'
      | 'headSha'
      | 'fingerprint'
      | 'at'
      | 'rubric'
      | 'review'
      | 'reasons'
    >
  } | null
}
/** One validation case: the tier a person confirmed and what the review synthesis judged for it. */
export interface TierValidationRow {
  exampleId: string
  expected: import('./review-tiers.js').ReviewTier
  judged: import('./review-tiers.js').ReviewTier
  outcome: 'match' | 'over' | 'under' | 'unknown'
  reasons: string[]
}
export interface Policy extends Entity {
  activatedBy: string | null
  name: string
  status: 'draft' | 'active' | 'paused' | 'archived'
  /** The review-tier rubric of this revision. A revision without one never sets a tier. */
  rubric?: import('./review-tiers.js').TierRubric
  /** The review revision the rubric was validated with; a different review revision cannot judge low. */
  validatedReview?: import('./review-tiers.js').ReviewRevision | null
  trainingIds: string[]
  validation: TierValidationRow[]
  /** Digest of the rubric the validation judged; activation needs it to equal the current rubric. */
  validatedRulesDigest: string | null
  validatedContext?: string | null
  /**
   * An under-tier that a validation of this revision recorded. It stays however the revision is validated
   * again: the revision never activates, and only a new revision is validated.
   */
  underTier?: boolean
  /**
   * The cases a validation of this revision judged below the tier a person confirmed. Every later validation
   * of any revision of the project includes each of them, and no revision with this content activates.
   */
  underCases?: string[]
  /** The cases of the latest validation that left unknown outcomes; a new validation includes every one. */
  unknownCases?: string[] | null
  rationale: string
  parentId: string | null
}
/**
 * A rubric revision as the project state shows it: why the API refuses activating it now (empty when it
 * would activate) and every case its next validation must include. Neither is stored.
 */
export interface PolicyView extends Policy {
  activationProblems: string[]
  requiredCases: string[]
}
export interface EventConnection extends Entity {
  ownerId: string
  provider: EventProvider
  origin: string
  scope: string
  credentialId: string
  enabled: boolean
  allowedKinds: string[]
  filter: string
  /**
   * The change time every earlier change of the scope was taken in before, as ISO time: each poll reads the changes
   * from a second before it, oldest change first, and moves it to the newest change it read once it took that in.
   */
  cursor: string | null
  lastPolledAt: number | null
  lastError: string | null
  /** The sweep of a window of changes a poll could not page past by change time alone; absent or null when none. */
  pollSweep?: EventPollSweep | null
  /** Ticket write-back; absent means on. CloudWatch alarms are never written. */
  writeBack?: boolean
  /** The provider's answer to whether this credential may comment on and transition tickets. */
  writeAccess?: { state: 'confirmed' | 'denied' | 'unknown'; checkedAt: number; reason: string | null } | null
  /**
   * The bounded category and time of the last ticket write that failed on this connection, never provider
   * text; the next write that succeeds clears it.
   */
  writeError?: { code: string; at: number } | null
}
/**
 * A window of changes ([`from`, `to`), ISO times) holding more changes than a page holds at the time the tracker's
 * change filter cannot tell apart from the cursor, read in the order of a key of the tracker's own: `after` is the
 * key of the last change taken in (null before the first page). The window had ended before the sweep began, so
 * no change can land in it meanwhile; once every change in it is taken in, the cursor moves to `to`.
 */
export interface EventPollSweep {
  from: string
  to: string
  after: string | null
}
/** One captured preview screen of a run's round; review evidence that never lowers review. */
export interface Screen extends Entity {
  runId: string
  round: number
  route: string
  side: 'base' | 'candidate'
  digest: string
  /** PNG bytes, base64. */
  png: string
  /** Set on a UI test capture: the `uiTestReports` record whose step it shows. */
  uiReportId?: string
}
/**
 * The ticket stage Milo reflects: the ticket's content passed its ticket review (shown as a state only where the
 * tracker cannot take Milo's ticket review label), work started, a pull request awaits review, the change merged.
 */
export type TicketStage = 'ticketReviewed' | 'started' | 'review' | 'done'
/** What Milo last wrote to one source ticket; one record per logical request. */
export interface TicketStatus extends Entity {
  connectionId: string
  objectId: string
  logicalKey: string
  requestId: string
  /** The one Milo status comment on the ticket. */
  commentId: string | null
  /** Digest of the comment body Milo last confirmed. */
  digest: string | null
  /** The stage Milo last transitioned the ticket to; Milo never writes the same stage twice. */
  stage: TicketStage | null
  /** When Milo transitioned to each stage, so its own closing is never read as the source closing. */
  transitions: Partial<Record<TicketStage, number>>
  /**
   * The ticket review marks Milo last confirmed on the ticket: the reviewed content's digest and verdict, the
   * digest of the ticket review section it wrote into the body, and whether it put the ticket review label on.
   * Milo writes a mark only when what it shows changes, so it never puts back a section a person removed, and
   * puts its label on once per passed review (see `TicketReview.labelConfirmedAt`): a label a person took off
   * comes back only with the pass of the review that taking it off started.
   */
  ticketReview?: {
    digest: string
    status: 'passed' | 'failed'
    section: string | null
    labeled: boolean
  } | null
  lastError: string | null
  attemptedAt: number
}
export interface IncomingEvent {
  objectId: string
  revision: string
  occurredAt: number
  /** `removed`: the tracker reports the ticket deleted; its work is held like a ticket a re-read no longer sees. */
  kind: 'created' | 'updated' | 'closed' | 'alarm' | 'recovered' | 'removed'
  title: string
  body: string
  url: string | null
  /** Ticket metadata when the provider exposes it; alarms have none. */
  ticket?: Omit<TicketSnapshot, 'observedAt'>
}
export interface EventReceipt extends Entity {
  connectionId: string
  objectId: string
  sourceRevision: string
  occurredAt: number
  kind: IncomingEvent['kind']
  title: string
  body: string
  url: string | null
  requestId: string | null
}
/**
 * An administrator's settlement of an outcome reads could not establish: a write recorded as not applied, or
 * an execution recorded as ended, after the administrator checked the provider. Who, when and why; the
 * reason is redacted text, never provider output.
 */
export interface AdministratorSettlement {
  actorId: string
  at: number
  reason: string
}
/**
 * How an administrator settled a write: `not_applied` (the receipt is `failed` and the logical change's next
 * write is admitted again), `rewritten` — the publication made its pull request, which a person then
 * rewrote so no commit holds the write's tree (the receipt is `confirmed`; Milo records the pull request
 * without a head of its own) — or `unidentified`: the write's tree is on its pull request but no read can
 * single out its commit (the receipt is `confirmed`; Milo records no head of its own for that write).
 * `ended_with_batch` settles an improvement batch's publication whose pull request a person rewrote, as an
 * administrator ends the batch: the receipt is `confirmed` without a result and Milo records no pull request
 * for it, which stays the person's.
 */
export interface WriteSettlement extends AdministratorSettlement {
  outcome: 'not_applied' | 'rewritten' | 'unidentified' | 'ended_with_batch'
}
/**
 * What a commit-writing receipt (a publication, an integration or a CI repair commit) intended, fixed when it
 * was admitted, so its outcome can be read back from the receipt alone: the logical change it belongs to, the
 * branch it wrote, the head it was written onto (null for a new branch), and the tree it carries — exactly
 * `base` with `changes` applied.
 */
export interface WriteIntent {
  logicalKey: string
  branch: string
  head: string | null
  base: string
  changes: FileChange[]
}
export interface Operation extends Entity {
  key: string
  kind:
    | 'publish'
    | 'label'
    | 'tier_label'
    | 'tier_comment'
    | 'review_request'
    | 'merge'
    | 'cancel_merge'
    | 'integrate'
    | 'ci_rerun'
    | 'ci_repair'
  actorId: string
  targetId: string
  state: 'sent' | 'confirmed' | 'unknown' | 'failed'
  fingerprint: string
  result: string | null
  transmissionStarted: boolean
  /** Set when an administrator settled a write that reads could not establish. */
  settlement?: WriteSettlement | null
  /**
   * Set on a `failed` receipt the provider certainly refused once its transmission had started, such as a
   * commit past the provider's limits: nothing of it applied, so it holds no later write back.
   */
  refused?: boolean
  /** For a publication, integration or CI repair commit: what reading it back needs; see {@link WriteIntent}. */
  intent?: WriteIntent | null
  /** For a tier label, tier comment or review request Milo showed or asked for: see {@link TierWrite}. */
  tierWrite?: TierWrite | null
  /**
   * For a tier write: set when it is confirmed and cleared together with Milo's pull request record of what it
   * left, so a confirmed write whose record was lost (a failed store transaction, an ended invocation) is read
   * back and recorded, and a processing mode that does not allow it withdraws it.
   */
  unrecorded?: boolean
}
/**
 * What a tier write that puts something on a pull request intended, fixed when it was admitted, so a receipt
 * whose answer was lost can be read back by itself and what it left recorded: the tier label it set, the
 * digest of the tier comment body it wrote and whether that body shows a tier, or the reviewers and approval
 * count it requested for one head (`ruleOnly` for a CodeCommit hold that named nobody).
 */
export type TierWrite =
  | { kind: 'tier_label'; tier: import('./review-tiers.js').ReviewTier }
  | { kind: 'tier_comment'; digest: string; shows: boolean }
  | {
      kind: 'review_request'
      headSha: string
      tier: import('./review-tiers.js').ReviewTier
      identities: string[]
      digest: string
      required: number
      ruleOnly: boolean
    }
/** Feedback is review evidence from a project member. It never approves, activates or authorizes work. */
export interface Feedback extends Entity {
  targetType: 'run' | 'pull' | 'policy' | 'request'
  targetId: string
  body: string
  authorId: string
}
/**
 * A scenario of a merged Milo pull request proven by executed evidence, kept with what a replay needs: its
 * fixed probe and receipts, the source version and the request revision, model and decisions it was made
 * under. It serves only comparisons of execution methods and never gates a product change.
 */
export interface EvaluationCase extends Entity {
  status: 'active' | 'archived'
  /** Who archived it and why; an archived case leaves new comparisons and keeps its history. */
  archived: { actorId: string; reason: string; at: number } | null
  requestId: string
  runId: string
  pullId: string
  scenario: BusinessScenario
  probe: EvaluationProbe
  receipt: ProbeReceipt
  /** The source version the change was made from, which a replay starts from again. */
  sourceSha: string
  mergedSha: string | null
  baselineId: string | null
  ontologyId: string | null
  decisionIds: string[]
  decisionRevisions: Run['decisionRevisions']
}
/** One replayable case of a benchmark: a kept evaluation case or a probe of a request the pattern grouped. */
export interface BenchmarkCase {
  key: string
  origin: boolean
  /** For a case of a grouped request: the causes of the batch's points that request is evidence of. */
  causes?: import('./causes.js').FailureCause[]
  evaluationCaseId: string | null
  requestId: string
  runId: string
  scenario: BusinessScenario
  probe: EvaluationProbe
  sourceSha: string
}
/**
 * A case's request as its comparison read it when the comparison started: the original ticket and the request's
 * times, which a work template reads besides the request revision the case's run fixed. Every round of both
 * arms renders from this one read, so a ticket that changes between the arms' rounds does not set them apart.
 */
export interface BenchmarkCaseRequest {
  ticket: TicketSnapshot | null
  createdAt: number
  updatedAt: number
}
export interface BenchmarkArmResult {
  status: 'passed' | 'failed' | 'unknown'
  runId: string | null
  rounds: number
  activeMs: number
  tokens: number | null
}
/**
 * The comparison of an improvement batch's profile candidate with the active profile: its case set is the
 * grouped requests' probes and the kept cases the batch fixed when it started, and does not change once the
 * comparison started. Each case runs once under each profile with the same inputs, scored by the same probe
 * and the active profile's registered checks, and nothing it runs publishes. Activation needs no regression
 * and no weakening; the effect is only shown.
 */
export interface Benchmark extends Entity {
  evolutionId: string
  current: { profileId: string; revision: number }
  candidate: { profileId: string; revision: number }
  cases: BenchmarkCase[]
  casesDigest: string
  /** Each case's request as read when the comparison started, by case key; outside the case set and its digest. */
  caseRequests: Record<string, BenchmarkCaseRequest>
  budget: { id: string; limits: Limits }
  status: 'running' | 'completed' | 'incomplete'
  reason: string | null
  results: { key: string; current: BenchmarkArmResult | null; candidate: BenchmarkArmResult | null }[]
  regressions: string[]
  improved: string[]
  weakening: string[]
  effect: 'confirmed' | 'unconfirmed' | null
  startedBy: string
}
export interface EntityMap {
  benchmarks: Benchmark
  patternPeriods: import('./pattern-schedule.js').PatternPeriod
  factoryLoopDefinitions: import('./factory.js').FactoryLoopDefinition
  evaluationCases: EvaluationCase
  reviews: import('./evolution.js').Review
  evolutions: import('./evolution.js').Evolution
  authFlows: AuthFlow
  controlJobs: ControlJob
  runtimeExecutions: RuntimeExecution
  runtimeReadiness: RuntimeReadiness
  factoryDefinitions: import('./factory.js').FactoryDefinitionRecord
  factoryDrafts: import('./factory.js').FactoryDraft
  ticketStatuses: import('./ticket-records.js').TicketStatusRecord
  ticketReviews: import('./ticket-review.js').TicketReview
  screens: Screen
  uiTestReports: UiTestReport
  users: User
  memberships: Membership
  reviewers: ProjectReviewer
  projects: Project
  profiles: Profile
  baselines: Baseline
  ontologies: Ontology
  requests: WorkRequest
  decisions: Decision
  runs: Run
  pulls: Pull
  examples: Example
  policies: Policy
  eventConnections: EventConnection
  eventReceipts: EventReceipt
  operations: Operation
  feedback: Feedback
}

/** One-use login state. PKCE verifier and nonce are stored in the separate credential store. */
export interface AuthFlow extends Entity {
  expiresAt: number
  consumed: boolean
}

export type ControlAction =
  | 'baseline_adopt'
  | 'ontology_adopt'
  | 'baseline_publish'
  | 'pull_classify'
  | 'policy_validate'
  | 'pull_merge'
  | 'run_publish'
  | 'events_poll'
export interface ControlJob extends Entity {
  actorId: string
  action: ControlAction
  targetId: string
  expectedRevision: number | null
  exampleIds: string[]
  state: 'queued' | 'running' | 'completed' | 'failed' | 'cancelled' | 'unknown'
  result: unknown
  error: string | null
  startedAt: number | null
  completedAt: number | null
  /**
   * Where a rubric validation stands between dispatcher passes: the judged cases so far, the review revision
   * they used, the review execution of the next case once it was started, and the executions already judged.
   */
  progress?: {
    rows: TierValidationRow[]
    used: import('./review-tiers.js').ReviewRevision | null
    workId: string | null
    /** When the next case's review began; its deadline counts from here across passes. */
    since: number | null
    consumed: string[]
  } | null
}
/** The step a running execution reports: modifying code, running the registered checks, or evaluating independently. */
export const RUNTIME_PHASES = ['planning', 'modifying', 'checking', 'evaluating'] as const
export type RuntimePhase = (typeof RUNTIME_PHASES)[number]
export interface RuntimeExecution extends Entity {
  actorId: string
  runId: string | null
  kind: 'perform' | 'assess' | 'check'
  runtimeArn: string
  qualifier: string
  imageRevision: string
  sessionId: string
  inputKey: string
  inputDigest: string
  outputKey: string
  state: 'prepared' | 'sent' | 'running' | 'finished' | 'unknown'
  terminated: boolean
  activeMs: number | null
  startedAt: number | null
  completedAt: number | null
  /** The step the execution last reported while running; display only, never a gate. */
  phase?: RuntimePhase | null
  /** Its output was read and its end recorded from it; a later read of the same output reports nothing again. */
  collected?: boolean
  /**
   * The stall time pinned when it was sent: the conductor step judges its running model process stalled once
   * the session reports that quiet for this long, and the work stalled once its status reads fail for as long.
   */
  stallMs: number
  /**
   * The model process a change run's phase runs, which a stall of this execution names: its plan plans, its
   * evaluation evaluates, its build modifies; null for other work.
   */
  process: 'planning' | 'modifying' | 'evaluating' | null
  /**
   * The status reads that failed in a row: how long steps read without an answer (`ms`, the reads themselves and
   * one step's pauses between them, never a time no step was reading) and when the latest one failed (`at`). An
   * answer ends it.
   */
  unanswered?: { ms: number; at: number } | null
}
/**
 * What the Code Runtime's probe last reported about its tools, the installation's one record: the probe that
 * guards each execution records it, and the console's tool status reads it instead of probing. It holds for
 * the runtime image revision the probe answered for only.
 */
export interface RuntimeReadiness extends Entity {
  /** The runtime image revision the probe answered for. */
  imageRevision: string
  runtime: boolean
  codex: string | null
  adrWriter: string | null
  ontologyWriter: string | null
  modelConfigured: boolean
  /** When the probe answered. */
  observedAt: number
}
