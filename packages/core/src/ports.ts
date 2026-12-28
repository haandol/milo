import type {
  Analysis,
  CheckResult,
  Coverage,
  Decision,
  DecisionScope,
  DecisionAdoptionPrerequisite,
  FileChange,
  OntologyConcept,
  OntologyRelation,
  BusinessModel,
  OntologyInput,
  Project,
  Run,
  SourceSnapshot,
} from './model.js'
import type { PullReview } from './review-tiers.js'

export interface WorkInput {
  review?: import('./evolution.js').ReviewEvidence
  reviewGuidance?: import('./evolution.js').ReviewAssessment
  /** Workflow work only; pull request reviews and re-checks travel as their own task inputs. */
  run: Run & { kind: import('./model.js').TaskKind }
  remainingMs: number
  /** The tokens left in the work's allowance when it started; absent for none. */
  remainingTokens?: number
  project: Omit<Project, 'connection'>
  snapshot: SourceSnapshot
  request: { title: string; body: string } | null
  /**
   * Present only for the analysis of a request a ticket connection took in, which is that ticket's review: the
   * analysis also reports the ticket's review items. `fixed` is the review already recorded for this content —
   * passed, or recovered from the ticket — whose items and scenarios the analysis keeps as they are and does not
   * report again; null when this analysis decides the review.
   */
  ticketReview?: {
    fixed: {
      items: import('./ticket-review.js').TicketReviewItems
      scenarios: import('./ticket-review.js').TicketReviewScenario[]
    } | null
  }
  analysis?: Analysis | null
  /** Controller-pinned review evidence; absent metadata remains a readable historical input, never authority. */
  decisions: (Pick<Decision, 'title' | 'body' | 'verification'> &
    Partial<
      Pick<
        Decision,
        | 'id'
        | 'revision'
        | 'prerequisites'
        | 'scope'
        | 'originalRequest'
        | 'requiredScenarios'
        | 'owningContracts'
        | 'adoptionPrerequisites'
      >
    >)[]
  ontology: OntologyInput | null
  previousOntology?: (OntologyInput & { id: string; sourceSha: string }) | null
  /** The previous round's own summary: the modifying agent's claim, never failure evidence. */
  previousFailure: string | null
  /** What the control service established about the previous round; null on a first round. */
  repairEvidence?: RepairEvidence | null
  /** Probes fixed by the first evaluation of the current plan revision; only an evaluation phase receives them. */
  evaluationProbes?: import('./model.js').EvaluationProbe[]
  /**
   * UI tests fixed by the first evaluation of the current plan revision; only an evaluation phase receives them,
   * never the modifier or the evaluation's judge.
   */
  evaluationUiTests?: import('./model.js').UiTest[]
  /**
   * The phase of a change run this execution works. Absent for other kinds; pull request rounds and improvement
   * points send none and build.
   */
  phase?: 'plan' | 'build' | 'evaluate'
  /** The adopted plan a build works from and an evaluation tests with; for a re-plan, the plan it revises. */
  plan?: import('./model.js').EvaluationPlan | null
  /** The latest evaluation's feedback a re-build or re-plan receives: the evaluator's claim, never failure evidence. */
  evaluationFeedback?: string | null
  /** For a plan phase: why the control service did not adopt the previous plan; its own finding, not a model's. */
  planRejection?: string | null
  /**
   * Decision runs that redraft a returned decision: the owner path that names it among `decisions` and what the
   * person who returned it asked for. Business input, never an approval.
   */
  returnedDecision?: { ownerPath: string; action: 'request_changes' | 'reject'; opinion: string } | null
  previousBaseline?: {
    coverage: Coverage[]
    changes: FileChange[]
    conflicts: string[]
    summary: string
  } | null
  /**
   * A baseline run's factory definition to verify in the registered checks' isolation before the import; the
   * runner answers in the result's `factoryVerification`.
   */
  factoryVerification?: import('./factory.js').FactoryVerificationInput
  /**
   * Analysis only: the connected source provider's commit limits, by which the analysis splits a change
   * expected to exceed them into subtasks; null when the provider has none.
   */
  providerLimits?: import('./source-providers.js').ProviderLimits | null
}
export type CandidateResult =
  | {
      kind: 'baseline'
      summary: string
      coverage: Coverage[]
      changes: FileChange[]
      conflicts: string[]
      toolVersion: string
    }
  | {
      kind: 'ontology'
      turtle: string
      concepts: OntologyConcept[]
      relations: OntologyRelation[]
      uncertainties: string[]
      toolVersion: string
      businessModel?: BusinessModel
    }
  | {
      kind: 'analysis'
      analysis: Omit<
        Analysis,
        | 'baselineId'
        | 'sourceSha'
        | 'ontologyId'
        | 'requestRevision'
        | 'baselineRevision'
        | 'ontologyRevision'
        | 'requestSourceRevision'
      > & {
        /**
         * The ticket review items the analysis of a ticket request reports; the control service decides the
         * verdict from them and keeps them in the review record, never in the analysis.
         */
        ticketReview?: import('./ticket-review.js').TicketReviewOutput
      }
    }
  | {
      kind: 'decision'
      title: string
      body: string
      verification: string[]
      prerequisites: string[]
      scope: DecisionScope
      adoptionPrerequisites: Omit<DecisionAdoptionPrerequisite, 'digest'>[]
    }
  | { kind: 'change'; changes: FileChange[]; checks: CheckResult[]; summary: string; scopeChanged: boolean }
  | { kind: 'review'; assessment: import('./evolution.js').ReviewAssessment }
export interface WorkResult {
  /** An evaluation phase's probes, receipts and choice; set by the trusted runner. */
  businessAssessment?: import('./model.js').BusinessAssessment
  /** A plan phase's plan before the control service adopts it. */
  plan?: import('./model.js').PlanOutput
  candidate: CandidateResult
  /** Supplied only by the trusted runner adapter; candidate output cannot create execution observations. */
  workflowObservations?: import('./workflow.js').WorkflowObservation[]
  model: string
  toolVersion: string
  usage: import('./model.js').Usage | null
  /** The latest rate-limit windows Codex reported in the round. */
  rateLimits?: import('./model.js').RateLimitSnapshot | null
  /** Workspace preparation steps (tool installation and hooks) the trusted runner executed, in order, with truncated output. */
  hooks?: HookResult[]
  interrupted?: boolean
  /** Set by the trusted runner when a model process of the round wrote nothing for the stall period. */
  stalled?: boolean
  /**
   * Which process of a stalled round wrote nothing: the modifying process, or an evaluating one (the
   * independent evaluation or a read-only workflow step) after the modifying work ended. Absent means the
   * modifying process. Set by the trusted runner together with `stalled`.
   */
  stalledProcess?: 'modifying' | 'planning' | 'evaluating'
  /**
   * Set by the trusted runner when it saw a write cross an isolation boundary: a read-only workflow step
   * changed its workspace, or the modifying workspace changed while the separate evaluation or its probes
   * ran. The result is then also `interrupted`; it is never a checkpoint and its workspace is never reused.
   */
  isolationViolated?: boolean
  /** How a modifying round got its workspace; set by the trusted runner. */
  workspace?: WorkspaceCacheUse
  /** Preview screens the trusted runner captured from the base and the candidate; review evidence only. */
  screens?: PreviewCapture[]
  /** The UI tests the trusted runner ran on the base and the candidate; review evidence like screens, never part of the business assessment. */
  uiReport?: UiReportResult
  /** The execution that produced this result; set by the trusted runner adapter. */
  workId?: string
  /** What the trusted runner established of the input's `factoryVerification`. */
  factoryVerification?: import('./factory.js').FactoryVerificationOutput
}
/**
 * A file a patch-style tool call changes: its path, how (`add`, `update` or `delete`), the path an update
 * moves it to, and the lines the patch adds and removes.
 */
export interface ModelFileChange {
  path: string
  change: 'add' | 'update' | 'delete'
  movedTo?: string
  added: number
  removed: number
}
/**
 * One part of a model message, as metadata only: text, a tool call the model made, or the answer a tool gave.
 * `length` is the characters (UTF-16 code units) of the text, the call's arguments or the answer, which are
 * never recorded. A patch-style tool call adds the files it changes; one it cannot read has its length only.
 * A tool answer adds the exit code the tool reported.
 */
export type ModelMessagePart =
  | { type: 'text'; length: number }
  | {
      type: 'tool_call'
      id: string | null
      name: string
      length: number
      files?: ModelFileChange[]
      /** The files the patch changes beyond the ones listed. */
      omittedFiles?: number
    }
  | { type: 'tool_call_response'; id: string | null; length: number; exitCode?: number }
export interface ModelMessage {
  role: 'system' | 'user' | 'assistant' | 'tool'
  parts: ModelMessagePart[]
}
/**
 * One model call of a round: its model, token usage, timing, and the metadata of the request messages it
 * added to its conversation and of the response.
 */
export interface ModelCall {
  model: string
  startedAt: number
  durationMs: number
  inputTokens: number | null
  outputTokens: number | null
  /** The request messages the call added, oldest first: the ones after `earlier`, the latest within bound. */
  input: ModelMessage[]
  /** The response messages, tool calls included. */
  output: ModelMessage[]
  /** The provider refused the call or its response did not complete. */
  failed: boolean
  /** The round's output could not hold every call's messages: this older call keeps none. */
  messagesOmitted?: true
  /**
   * The request's first `messages` messages, which the call repeats from earlier in the round: they begin
   * the conversation of call `call` of the same round (that call's request messages, then its response).
   */
  earlier?: { call: number; messages: number }
  /**
   * The call added or answered more messages than one record keeps: this many are left out, the oldest it
   * added and the first of its response.
   */
  dropped?: number
}
/**
 * How a modifying round got its workspace. `off`: no session storage, a new workspace. `reused`: the
 * request's cached workspace matched the fixed start point. `created`: the request's first cached
 * workspace. `rebuilt`: the cache was missing (`missing`, the platform removed it), did not match
 * (`mismatch`) or belonged to another base commit (`base_changed`), and was made again from the start
 * point. `unavailable`: session storage failed, so the round used a new workspace outside it.
 */
export interface WorkspaceCacheUse {
  state: 'off' | 'reused' | 'created' | 'rebuilt'
  reason?: 'missing' | 'mismatch' | 'base_changed' | 'unavailable'
}
/** How a workspace preparation step ended: a hook, the tool installation, or a UI test side's `after_create`. */
export type HookResultStatus = 'passed' | 'failed' | 'timed_out'
/**
 * One workspace preparation step inside the task session's isolation: a workspace hook, or `installTools`, the
 * runner's own installation of the declared language tools before them, whose output ends with the bin
 * directories of the versions it installed.
 */
export interface HookResult {
  hook: 'installTools' | 'afterCreate' | 'beforeRun' | 'afterRun' | 'beforeRemove'
  status: HookResultStatus
  durationMs: number
  /** Combined output, truncated; secrets are never in the hook environment. */
  output: string
}
/** One captured screen of a declared preview route, or why it could not be captured. */
export interface PreviewCapture {
  route: string
  side: 'base' | 'candidate'
  status: 'captured' | 'failed'
  /** PNG bytes, base64; present only when captured. */
  png?: string
  digest?: string
  reason?: string
}
/** One UI test step as the runner reports it: its capture named by digest, the image in the report's screens. */
export type UiStepResult = Omit<import('./model.js').UiStepRun, 'screen'> & {
  screen: { status: 'captured' | 'omitted' | 'failed'; digest: string | null; path: string | null } | null
}
export interface UiTestResult extends Omit<import('./model.js').UiTestRun, 'steps'> {
  steps: UiStepResult[]
}
export interface UiSideResult extends Omit<import('./model.js').UiSideRun, 'log'> {
  log: string
}
/**
 * An evaluation's UI test report as the trusted runner returns it. The tests are present whenever the evaluator
 * wrote or the evaluation received them, so a plan revision fixes them even when the lane did not run.
 */
export interface UiReportResult {
  planRevision: number
  status: 'ran' | 'skipped'
  skipReason: import('./model.js').UiSkipReason | null
  sides: { base: UiSideResult; candidate: UiSideResult } | null
  tests: import('./model.js').UiTest[]
  refused: import('./model.js').UiRefusal[]
  results: { scenarioId: string; digest: string; base: UiTestResult; candidate: UiTestResult }[]
  /** Distinct captures by digest, PNG bytes base64. */
  screens: { digest: string; png: string }[]
}
export interface ToolReadiness {
  codex: string | null
  adrWriter: string | null
  ontologyWriter: string | null
  runtime: boolean
  modelConfigured: boolean
}
export interface ReviewTaskResult {
  review: PullReview
  model: string
  toolVersion: string
  usage: { inputTokens: number; outputTokens: number } | null
}
export interface CheckTaskResult {
  /** Every requested check; when the declared tools could not be installed, each one failed without running. */
  checks: CheckResult[]
  /** The installation of the declared tools, with truncated output; absent when none were declared. */
  hooks?: HookResult[]
}
/**
 * What the control service established about the previous round, given to a repair round: the failed or
 * unconfirmed registered checks with their exit results, every scenario that was not met with its input,
 * expected outcome and the fixed probe's observed results, and the verification reasons such as scope
 * violations or incomplete handoffs. The probe's own source is never part of it.
 */
export interface RepairEvidence {
  round: number
  checks: { name: string; status: 'failed' | 'unknown'; summary: string }[]
  scenarios: {
    id: string
    status: 'failed' | 'unknown'
    input: string
    expectedOutcome: string
    probe: {
      base: import('./model.js').ProbeOutcome['status']
      candidate: import('./model.js').ProbeOutcome['status']
      output: string
    } | null
  }[]
  reasons: string[]
}
