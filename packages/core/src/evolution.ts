import type {
  Analysis,
  BusinessScenario,
  BusinessVerification,
  CheckResult,
  Entity,
  FileChange,
  FrozenDecision,
  Profile,
  RunStatus,
  TaskKind,
  WorkRequest,
} from './model.js'
import type { WorkflowObservation } from './workflow.js'

export type ReviewImpact = { status: 'needed' | 'unnecessary' | 'unknown'; reason: string }
export interface ReviewFinding {
  id: string
  verdict: 'met' | 'violated' | 'unknown'
  summary: string
  /** The failure cause; a finding without one is recorded as incidental, an unexplained failure. */
  cause?: import('./causes.js').FailureCause
  /** Why the review gave the finding its cause; a recorded finding says so when the review gave none. */
  causeReason?: string
  contextIds: string[]
  ruleIds: string[]
  handoffIds: string[]
  scenarioIds: string[]
  evidenceIds: string[]
}
/** A semantic diff is a proposal. It cannot adopt a model, approve a decision or authorize execution. */
export interface ReviewProposal {
  id: string
  target: 'ontology' | 'profile' | 'decision' | 'baseline'
  findingIds: string[]
  contextIds: string[]
  ruleIds: string[]
  adrPaths: string[]
  scenarioIds: string[]
  before: string
  after: string
  reason: string
  workflowJson: string | null
  /**
   * The registered check a profile proposal adds so that the rule it answers is checked mechanically: what the
   * check runs and which rule it verifies; null when it adds none.
   */
  registeredCheck: string | null
  /**
   * Why a profile proposal that adds no registered check leaves its rule to guidance: the reason the rule
   * cannot be checked mechanically; null when it adds a check or the question does not arise. A proposal for an
   * ignored instruction that has neither is not accepted.
   */
  noCheckReason: string | null
  verification?: string[]
}
export interface ReviewAssessment {
  summary: string
  findings: ReviewFinding[]
  impacts: { ontology: ReviewImpact; workflow: ReviewImpact }
  proposals: ReviewProposal[]
  uncertainties: string[]
}
export type FrozenRequest = Pick<WorkRequest, 'id' | 'title' | 'body' | 'source'>
/** Only observable input, public outputs and trusted checks are included; never model reasoning or credentials. */
export interface ReviewSession {
  runId: string
  revision: number
  kind: Exclude<TaskKind, 'review'>
  sourceSha: string
  baselineId: string | null
  ontologyId: string | null
  profile: Profile
  decisions: FrozenDecision[]
  analysis: Analysis | null
  request: FrozenRequest | null
  status: RunStatus
  stage: string
  reason: string | null
  cancelRequested: boolean
  changes: FileChange[]
  checks: CheckResult[]
  attempts?: import('./model.js').Run['attempts']
  workflowObservations: WorkflowObservation[]
  businessVerification?: BusinessVerification
  /** A change run's plan revisions, each with the evaluation feedback that asked for it, and its latest evaluation. */
  plans?: import('./model.js').EvaluationPlan[]
  evaluation?: import('./model.js').Run['evaluation']
  resultId: string | null
  rounds: number
  activeMs: number
  budgetId: string
}
export interface ReviewObservation {
  id: string
  runId: string
  kind: 'scope' | 'change' | 'check' | 'workflow' | 'outcome' | 'decision' | 'feedback' | 'finding'
  value: string
  digest: string
}
export interface ReviewEvidence {
  reviewId: string
  kind: 'session' | 'workflow' | 'pattern'
  /**
   * A pattern review's recurring causes and the findings of different requests it groups, each with its
   * cause. One review groups every cause that recurred by the time it started.
   */
  pattern?: {
    causes: import('./causes.js').FailureCause[]
    findings: PatternEvidenceFinding[]
    /**
     * The grouped causes an activated batch fixed only by a guidance sentence and that then recurred in at least
     * two different logical requests: a proposal for one of them adds a registered or harness check, or says why
     * the rule cannot be checked mechanically and waits for the administrator outside the batch. Absent when
     * there is none.
     */
    checkRequiredCauses?: import('./causes.js').FailureCause[]
  }
  iterationId: string
  requestId: string | null
  ontologyEnabled: boolean
  sessions: ReviewSession[]
  observations: ReviewObservation[]
  scenarios: BusinessScenario[]
  missing: string[]
  /** Present only when user feedback or a terminal PR outcome is attached; absent keeps historical digests stable. */
  signalDigest?: string
}
/** One request review finding a pattern review groups, with the request it came from. */
export interface PatternEvidenceFinding {
  reviewId: string
  findingId: string
  requestId: string
  summary: string
  cause: import('./causes.js').FailureCause
}
export interface Review extends Entity {
  kind: 'session' | 'workflow' | 'pattern'
  /** A pattern review's own finite allowance, set by the administrator who started it. */
  budget?: { id: string; limits: import('./model.js').Limits }
  iterationId: string
  requestId: string | null
  generation: number
  evidence: ReviewEvidence
  evidenceDigest: string
  status: 'pending' | 'queued' | 'completed' | 'incomplete'
  reason: string | null
  runId: string | null
  requestedFromRevision: number | null
  assessment: ReviewAssessment | null
  previousRevision: number | null
}
export interface EvolutionTarget extends FrozenDecision {
  kind: 'baseline' | 'ontology' | 'profile' | 'decision'
}
/** Current owners confirm exact candidate revisions. The complete compatible combination activates atomically. */
export interface Evolution extends Entity {
  preparationDigest: string
  requestBasis: string | null
  analysisPreview: Analysis | null
  reviewId: string
  reviewRevision: number
  requestId: string | null
  evidenceDigest: string
  before: {
    baselineId: string | null
    ontologyId: string | null
    profileId: string
    sourceSha: string
    digest: string
  }
  targets: EvolutionTarget[]
  proposalIds: string[]
  scenarios: BusinessScenario[]
  status: 'proposed' | 'adopted' | 'rejected'
  /**
   * Why a bundle stopped waiting without activation: a person rejected it (`actorId`), or Milo ended it
   * because its improvement batch's pull request closed unmerged or a new comparison replaced it (`null`).
   */
  rejection?: { actorId: string | null; reason: string; at: number } | null
  approvals: { targetId: string; digest: string; actorId: string; at: number }[]
  adoptedBy: string | null
  adoptedAt: number | null
  activation: {
    baselineId: string
    ontologyId: string | null
    profileId: string
    sourceSha: string
    /**
     * For an improvement batch's bundle: the comparison that allowed it and its effect. An unconfirmed effect
     * names the administrator who saw it and activated anyway, and when.
     */
    comparison?: {
      benchmarkId: string
      effect: 'confirmed' | 'unconfirmed'
      acknowledgedBy: string | null
      acknowledgedAt: number | null
    }
  } | null
  reflections: {
    runId: string
    verdict: 'confirmed' | 'violated' | 'unknown'
    reason: string
    scenarios: {
      id: string
      before: 'passed' | 'failed' | 'unknown'
      after: 'passed' | 'failed' | 'unknown'
    }[]
    changeDigest: string
    paths: string[]
  }[]
  humanRework: { actorId: string; runId: string; description: string; at: number }[]
}
