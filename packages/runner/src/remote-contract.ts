import { z } from 'zod'
import {
  FACTORY_CHECK_EXCLUSIONS,
  FACTORY_HOOK_TIMEOUT_MS,
  FACTORY_MAX_ACTIVE_MINUTES,
  FACTORY_READ_TIMEOUT_MS,
  FACTORY_STALL_MS,
  stallTime,
  FACTORY_TURNS,
  RUNTIME_PHASES,
  candidateSchema,
  factorySettingsSchema,
  factoryHooksSchema,
  factoryToolsSchema,
  workflowSchema,
  decisionScopeSchema,
  decisionAdoptionSchema,
  businessScenarioSchema,
  evidenceSchema,
  changeSchema,
  checkSchema,
  idSchema,
  limitsSchema,
  pathSchema,
  pullReviewSchema,
  tierRubricSchema,
  reviewAssessmentSchema,
  businessAssessmentSchema,
  FAILURE_CAUSES,
  evaluationProbeSchema,
  evaluationPlanSchema,
  evaluationVerdictSchema,
  REPLAN_LIMIT,
  TERMINATION_GRACE_MS,
  within,
  planOutputSchema,
  probeReceiptSchema,
  ticketReviewItemsSchema,
  ticketReviewScenarioSchema,
  textSchema,
  evaluationProbesOutputSchema,
  uiTestSchema,
  UI_LOGIN_STEPS_MAX,
  UI_TEST_STEPS_MAX,
  UI_TESTS_MAX,
  type CandidateResult,
  type CheckTaskResult,
  type FactoryVerificationInput,
  type FactoryVerificationOutput,
  type ModelCall,
  type ModelMessage,
  type ReviewTaskResult,
  type WorkInput,
  type WorkResult,
  type WorkflowObservation,
} from '@milo/core'

export const RUNTIME_INPUT_MAX_BYTES = 64 * 1024 * 1024
export const RUNTIME_OUTPUT_MAX_BYTES = 64 * 1024 * 1024
// Service capacity, not an administrator's budget. Larger budgets must be rejected before work.
export const RUNTIME_MAX_ACTIVE_MS = FACTORY_MAX_ACTIVE_MINUTES * 60 * 1000
export const RUNTIME_TERMINATION_MS = TERMINATION_GRACE_MS
/** The largest preview screen kept; a larger capture is recorded as failed. */
export const PREVIEW_MAX_BYTES = 1_000_000
/** The most UI test captures one evaluation returns; a later one is recorded as omitted. */
export const UI_SCREENS_MAX = 16
/** The base64 length of the largest kept capture. */
export const UI_SCREEN_BASE64_MAX = Math.ceil(PREVIEW_MAX_BYTES / 3) * 4
export const RUNTIME_CODEX_VERSION = 'codex-cli 0.177.1'

const digest = z.string().regex(/^[a-f0-9]{64}$/)
const revision = z.string().regex(/^[a-f0-9]{40}$/)
const sourceCommit = z.string().regex(/^(?:[a-f0-9]{40}|[a-f0-9]{64})$/)
const workId = z.string().regex(/^[A-Za-z0-9][A-Za-z0-9_-]{0,127}$/)
const timestamp = z.number().int().nonnegative().safe()
const text = z.string()
const activeMs = z.number().positive().finite().max(RUNTIME_MAX_ACTIVE_MS)
const nullableText = text.nullable()

/** Signed capabilities stay in the trusted supervisor; no grant is part of a model prompt. */
export const runtimeStartSchema = z
  .object({
    version: z.literal(1),
    operation: z.literal('start'),
    workId,
    expectedRevision: revision,
    input: z
      .object({
        url: z.string().url().max(16_384),
        sha256: digest,
        bytes: z.number().int().positive().max(RUNTIME_INPUT_MAX_BYTES),
        expiresAt: timestamp,
      })
      .strict(),
    output: z
      .object({
        url: z.string().url().max(16_384),
        fields: z.record(z.string().min(1).max(200), z.string().max(16_384)),
        expiresAt: timestamp,
        maxBytes: z.number().int().positive().max(RUNTIME_OUTPUT_MAX_BYTES),
      })
      .strict(),
  })
  .strict()

/**
 * The adopted profile's `before_remove` hook a cached workspace's removal runs first, with the profile's
 * declared language tools, installed first within the same time limit.
 */
export const discardHookSchema = z
  .object({
    script: factoryHooksSchema.shape.beforeRemove.unwrap(),
    timeoutMs: factoryHooksSchema.shape.timeoutMs.unwrap(),
    tools: factoryToolsSchema.optional(),
  })
  .strict()
  .nullable()
export type DiscardHook = z.infer<typeof discardHookSchema>
/**
 * How long a removal may take: the task process's sandbox probe, the tools' installation and the hook, then the
 * termination grace.
 */
export const discardDeadlineMs = (hook: DiscardHook) =>
  60_000 + (hook?.timeoutMs ?? 0) * (hook?.tools ? 2 : 1) + RUNTIME_TERMINATION_MS

export const runtimeControlSchema = z.discriminatedUnion('operation', [
  z.object({ version: z.literal(1), operation: z.literal('probe'), expectedRevision: revision }).strict(),
  /**
   * Removes the session's cached workspace once its request ended, after the adopted profile's
   * `before_remove` hook; refused while work runs in the session.
   */
  z
    .object({
      version: z.literal(1),
      operation: z.literal('discard'),
      expectedRevision: revision,
      hook: discardHookSchema,
    })
    .strict(),
  runtimeStartSchema,
  z
    .object({
      version: z.literal(1),
      operation: z.literal('status'),
      workId,
      inputDigest: digest,
      expectedRevision: revision,
    })
    .strict(),
  z
    .object({
      version: z.literal(1),
      operation: z.literal('cancel'),
      workId,
      inputDigest: digest,
      expectedRevision: revision,
    })
    .strict(),
  /**
   * The conductor step judged the work's running model process stalled: the session stops it as stalled, the
   * way the work ends any stalled process, only if it has written nothing for at least `quietMs` by now.
   */
  z
    .object({
      version: z.literal(1),
      operation: z.literal('stall'),
      workId,
      inputDigest: digest,
      expectedRevision: revision,
      quietMs: z.number().int().min(FACTORY_STALL_MS.min).max(FACTORY_STALL_MS.max),
    })
    .strict(),
])

export const runtimeErrorSchema = z.enum([
  'unauthenticated',
  'invalid_input',
  'conflict',
  'not_found',
  'not_ready',
  'tool_unavailable',
  'budget_exhausted',
  'cancelled',
  'provider_unavailable',
  'outcome_unknown',
  'internal_error',
])

/** Small observations are safe to persist in the control plane; results are private S3 objects. */
export const runtimeObservationSchema = z
  .object({
    version: z.literal(1),
    sessionId: z.string().min(1).max(256),
    workId,
    inputDigest: digest,
    revision,
    state: z.enum(['starting', 'running', 'succeeded', 'failed', 'cancelled', 'unknown']),
    startedAt: timestamp.nullable(),
    completedAt: timestamp.nullable(),
    activeMs: z.number().int().nonnegative().safe(),
    terminated: z.boolean(),
    error: runtimeErrorSchema.nullable(),
    upload: z
      .object({ confirmed: z.literal(true), sha256: digest, bytes: z.number().int().positive() })
      .strict()
      .nullable(),
    /** The step the running work last reported; display only. Absent from images that do not report it. */
    phase: z.enum(RUNTIME_PHASES).nullable().optional(),
    /**
     * How long the work's running model process has written nothing, as of this answer; null while none runs
     * (between turns, during checks) and once the work ended. The conductor step judges a stall by it.
     */
    quietMs: z.number().int().nonnegative().safe().nullable(),
  })
  .strict()

/**
 * The readiness step that failed and, for a process step, how the process ended. It names a step and an exit
 * status only, never command output, provider text or paths, so it can be returned to the control service.
 */
export const PROBE_STAGES = [
  'workspace',
  'sandbox',
  'cli_version',
  'cli_sandbox',
  'app_server_start',
  'app_server_initialize',
  'app_server_thread',
  'tools',
  'library',
  'model',
] as const
export type ProbeStage = (typeof PROBE_STAGES)[number]
export const probeFailureSchema = z
  .object({
    stage: z.enum(PROBE_STAGES),
    exitCode: z.number().int().min(-1).max(255).nullable(),
    timedOut: z.boolean(),
  })
  .strict()
export type ProbeFailure = z.infer<typeof probeFailureSchema>

export const runtimeProbeSchema = z
  .object({
    version: z.literal(1),
    revision,
    model: z.string().max(200),
    readiness: z
      .object({
        runtime: z.boolean(),
        codex: z.string().nullable(),
        adrWriter: z.string().nullable(),
        ontologyWriter: z.string().nullable(),
        modelConfigured: z.boolean(),
      })
      .strict(),
    error: runtimeErrorSchema.nullable(),
    /** The failed readiness step, when readiness failed in a named step. */
    failure: probeFailureSchema.nullable().optional(),
  })
  .strict()

const entity = {
  id: idSchema,
  projectId: idSchema,
  revision: z.number().int().positive(),
  createdAt: timestamp,
  updatedAt: timestamp,
}
const taskKind = z.enum(['baseline', 'ontology', 'analysis', 'decision', 'change', 'review'])
const changeCandidate = candidateSchema.options[4]
const ontologyCandidate = candidateSchema.options[1]
const baselineCandidate = candidateSchema.options[0]
const analysisInput = candidateSchema.options[2].shape.analysis.extend({
  baselineId: idSchema,
  sourceSha: sourceCommit,
  ontologyId: idSchema.nullable(),
  requestRevision: z.number().int().positive(),
  baselineRevision: z.number().int().positive().optional(),
  ontologyRevision: z.number().int().positive().nullable().optional(),
  requestSourceRevision: text.optional(),
})
const inputChange = changeSchema.extend({ executable: z.boolean().optional() })
const checkResult = changeCandidate.shape.checks.element
const businessVerification = z
  .object({
    assessment: businessAssessmentSchema.optional(),
    sourceSha: sourceCommit,
    scopeDigest: text,
    changeDigest: text,
    checkDigest: text,
    profileDigest: text,
    verdict: z.enum(['passed', 'violated', 'unknown']),
    reasons: z.array(text),
    sharedScope: z.array(
      z
        .object({
          id: idSchema,
          contextIds: z.array(idSchema),
          responsibility: text,
          paths: z.array(pathSchema),
          ruleIds: z.array(idSchema),
        })
        .strict()
    ),
    workUnits: z.array(
      z
        .object({
          id: idSchema,
          contextId: idSchema,
          paths: z.array(pathSchema),
          ruleIds: z.array(idSchema),
          handoffIds: z.array(idSchema),
        })
        .strict()
    ),
    scenarios: z.array(
      z
        .object({
          id: idSchema,
          criterion: text,
          input: text,
          expectedOutcome: text,
          ruleIds: z.array(idSchema),
          handoffIds: z.array(idSchema),
          checkRefs: z.array(text),
          status: z.enum(['passed', 'failed', 'unknown']),
          checks: z.array(checkResult),
          behavior: z.enum(['changed', 'preserved']).optional(),
          evidence: z.enum(['executed', 'unexecuted', 'none']).optional(),
          probe: probeReceiptSchema.optional(),
        })
        .strict()
    ),
  })
  .strict()
const tokens = z.number().int().nonnegative().safe()
/** Turns are bounded per round by the profile; a run's total stays far below this. */
const turnCount = z.number().int().nonnegative().max(1_000_000)
const usage = z
  .object({
    inputTokens: tokens,
    outputTokens: tokens,
    totalTokens: tokens.optional(),
    turns: turnCount.optional(),
    /** The part of the input Codex reported as cached; never more than the input. */
    cachedInputTokens: tokens.optional(),
  })
  .strict()
  .nullable()
/** The latest rate-limit windows Codex reported; observability only. */
const rateLimits = z
  .object({
    observedAt: timestamp,
    windows: z
      .array(
        z
          .object({
            name: z.string().min(1).max(100),
            usedPercent: z.number().min(0).max(100).nullable(),
            windowMinutes: z.number().int().nonnegative().safe().nullable(),
            resetsAt: timestamp.nullable(),
          })
          .strict()
      )
      .max(16),
  })
  .strict()
  .nullable()
/** How a workspace preparation step ended: a hook, the tool installation, or a UI test side's `after_create`. */
export const hookResultStatusSchema = z.enum(['passed', 'failed', 'timed_out'])
/** One workspace preparation step the runner executed (a hook or the tool installation); its output is a truncated tail. */
export const hookResultSchema = z
  .object({
    hook: z.enum(['installTools', 'afterCreate', 'beforeRun', 'afterRun', 'beforeRemove']),
    status: hookResultStatusSchema,
    durationMs: z.number().int().nonnegative().safe(),
    output: z.string().max(8 * 1024),
    /** The round owed this hook and did not run it: its time ended or it was cancelled. */
    notRun: z.boolean().optional(),
  })
  .strict()
/**
 * The answer to `discard`: whether the session had a cached workspace that is now removed, and the
 * `before_remove` hook's result, null when none ran.
 */
export const runtimeDiscardSchema = z
  .object({
    version: z.literal(1),
    sessionId: z.string().min(1).max(256),
    revision,
    discarded: z.boolean(),
    hook: hookResultSchema.nullable(),
  })
  .strict()
/** The operational settings and turn limit the API pinned at dispatch. */
const execution = z
  .object({
    stallMs: stallTime,
    readTimeoutMs: within(FACTORY_READ_TIMEOUT_MS),
    maxTurns: within(FACTORY_TURNS),
  })
  .strict()
const ontologyData = z
  .object({
    concepts: ontologyCandidate.shape.concepts,
    relations: ontologyCandidate.shape.relations,
    businessModel: ontologyCandidate.shape.businessModel,
    turtle: text.optional(),
  })
  .strict()
const ontology = ontologyData.nullable()
const profile = z
  .object({
    ...entity,
    evolutionId: idSchema.optional(),
    name: text,
    checks: z.array(checkSchema),
    requiredCi: z.array(text),
    limits: limitsSchema,
    stages: z.array(taskKind),
    harnessInstructions: text,
    extensions: z.array(text),
    compatible: z.boolean(),
    validated: z.boolean(),
    parentId: idSchema.nullable(),
    workflow: workflowSchema.optional(),
    source: z
      .object({ path: z.string().max(1_000), commit: z.string().max(200), digest: z.string().max(200) })
      .strict()
      .nullable()
      .optional(),
    factory: factorySettingsSchema.optional(),
    instructionsTemplate: z.boolean().optional(),
  })
  .strict()
const artifactBinding = z.object({ id: idSchema, digest }).strict()
/** Native observations bind actual delivered/output values and the source used by independent checks. */
const workflowObservation = z
  .object({
    stepId: idSchema,
    inputs: z.array(idSchema),
    outputs: z.array(idSchema),
    checks: z.array(checkResult),
    inputArtifacts: z.array(artifactBinding).optional(),
    outputArtifacts: z.array(artifactBinding).optional(),
    sourceDigest: digest.optional(),
  })
  .strict()
  .refine((observation) => {
    if (
      observation.inputArtifacts === undefined &&
      observation.outputArtifacts === undefined &&
      observation.sourceDigest === undefined
    )
      return true
    return (
      observation.sourceDigest !== undefined &&
      [
        { ids: observation.inputs, bindings: observation.inputArtifacts },
        { ids: observation.outputs, bindings: observation.outputArtifacts },
      ].every(
        ({ ids, bindings }) =>
          new Set(ids).size === ids.length &&
          bindings !== undefined &&
          ids.length === bindings.length &&
          ids.every((id, index) => id === bindings[index]!.id)
      )
    )
  })
  .meta({ 'x-milo-rules': ['observationArtifacts'] })
// Core observations use readonly arrays; parsing also accepts historical traces without native bindings.
export const runtimeWorkflowObservationSchema: z.ZodType<
  z.output<typeof workflowObservation>,
  WorkflowObservation
> = workflowObservation

const attemptResult = z
  .object({
    round: z.number().int().nonnegative(),
    checks: z.array(checkResult),
    summary: text,
    workflowObservations: z.array(runtimeWorkflowObservationSchema).optional(),
    businessVerification: businessVerification.optional(),
    changes: z.array(inputChange).optional(),
  })
  .strict()
/** The source providers a request can come from. */
const requestProvider = z.enum(['direct', 'github', 'jira', 'linear', 'cloudwatch'])
const frozenRequest = z
  .object({
    id: idSchema,
    title: text,
    body: text,
    source: z
      .object({
        provider: requestProvider,
        objectId: text,
        revision: text,
        url: nullableText,
      })
      .strict(),
  })
  .strict()
const reviewSession = z
  .object({
    runId: idSchema,
    revision: z.number().int().positive(),
    kind: z.enum(['baseline', 'ontology', 'analysis', 'decision', 'change']),
    sourceSha: sourceCommit,
    baselineId: idSchema.nullable(),
    ontologyId: idSchema.nullable(),
    profile,
    decisions: z.array(
      z.object({ id: idSchema, revision: z.number().int().positive(), digest: text }).strict()
    ),
    analysis: analysisInput.nullable(),
    request: frozenRequest.nullable(),
    status: z.enum([
      'queued',
      'running',
      'awaiting_user',
      'awaiting_external',
      'completed',
      'failed',
      'cancelled',
      'unknown',
    ]),
    stage: text,
    reason: nullableText,
    cancelRequested: z.boolean(),
    changes: z.array(inputChange),
    checks: z.array(checkResult),
    workflowObservations: z.array(runtimeWorkflowObservationSchema),
    attempts: z.array(attemptResult).optional(),
    businessVerification: businessVerification.optional(),
    plans: z
      .array(evaluationPlanSchema)
      .max(1 + REPLAN_LIMIT)
      .optional(),
    evaluation: z
      .object({
        round: z.number().int().nonnegative(),
        planRevision: z.number().int().nonnegative(),
        verdict: evaluationVerdictSchema,
        followed: z.enum(['pass', 'rebuild', 'replan', 'accept', 'stop']),
      })
      .strict()
      .nullable()
      .optional(),
    resultId: idSchema.nullable(),
    rounds: z.number().int().nonnegative(),
    activeMs: z.number().nonnegative(),
    budgetId: idSchema,
  })
  .strict()
export const runtimeReviewEvidenceSchema = z
  .object({
    reviewId: idSchema,
    kind: z.enum(['session', 'workflow', 'pattern']),
    pattern: z
      .object({
        causes: z.array(z.enum(FAILURE_CAUSES)).min(1).max(FAILURE_CAUSES.length),
        findings: z
          .array(
            z
              .object({
                reviewId: idSchema,
                findingId: idSchema,
                requestId: idSchema,
                summary: text,
                cause: z.enum(FAILURE_CAUSES),
              })
              .strict()
          )
          .max(200),
        /** The grouped causes a guidance sentence no longer answers: each proposal for one needs a check. */
        checkRequiredCauses: z.array(z.enum(FAILURE_CAUSES)).min(1).max(FAILURE_CAUSES.length).optional(),
      })
      .strict()
      .optional(),
    iterationId: idSchema,
    requestId: idSchema.nullable(),
    ontologyEnabled: z.boolean(),
    sessions: z.array(reviewSession).min(1),
    observations: z.array(
      z
        .object({
          id: idSchema,
          runId: idSchema,
          kind: z.enum([
            'scope',
            'change',
            'check',
            'workflow',
            'outcome',
            'decision',
            'feedback',
            'finding',
          ]),
          value: text,
          digest,
        })
        .strict()
    ),
    scenarios: z.array(businessScenarioSchema),
    missing: z.array(text),
    signalDigest: digest.optional(),
  })
  .strict()

const run = z
  .object({
    ...entity,
    publicationBranch: text.optional(),
    publicationDraft: z.boolean().optional(),
    iterationId: idSchema.optional(),
    evolutionId: idSchema.optional(),
    reviewId: idSchema.optional(),
    reviewGeneration: z.number().int().positive().optional(),
    reviewRevision: z.number().int().positive().optional(),
    reviewGuidanceSnapshot: reviewAssessmentSchema.optional(),
    requiredScenarios: z.array(businessScenarioSchema).optional(),
    reviewSnapshot: runtimeReviewEvidenceSchema.optional(),
    requestSnapshot: frozenRequest.nullable().optional(),
    analysisResult: analysisInput.optional(),
    budget: z.object({ id: idSchema, limits: limitsSchema }).strict().optional(),
    kind: taskKind,
    requestId: idSchema.nullable(),
    logicalKey: text,
    actorId: idSchema,
    originalActorId: idSchema,
    resumedBy: z.array(idSchema),
    status: z.enum([
      'queued',
      'running',
      'awaiting_user',
      'awaiting_external',
      'completed',
      'failed',
      'cancelled',
      'unknown',
    ]),
    stage: text,
    reason: nullableText,
    sourceSha: sourceCommit,
    analysisSnapshot: analysisInput.nullable().optional(),
    businessVerification: businessVerification.optional(),
    baselineId: idSchema.nullable(),
    ontologyId: idSchema.nullable(),
    profile,
    decisionIds: z.array(idSchema),
    decisionRevisions: z.array(
      z.object({ id: idSchema, revision: z.number().int().positive(), digest: text }).strict()
    ),
    basis: text,
    activeMs: z.number().nonnegative().finite(),
    rounds: z.number().int().nonnegative(),
    activeSince: timestamp.nullable(),
    cancelRequested: z.boolean(),
    cancelRequestedAt: timestamp.nullable().optional(),
    predecessorId: idSchema.nullable(),
    changes: z.array(inputChange),
    checks: z.array(checkResult),
    workflowObservations: z.array(runtimeWorkflowObservationSchema).optional(),
    attempts: z.array(attemptResult),
    model: nullableText,
    toolVersion: nullableText,
    usage,
    rateLimits: rateLimits.optional(),
    retry: z
      .object({ failures: z.number().int().nonnegative().max(1_000), dueAt: timestamp })
      .strict()
      .nullable()
      .optional(),
    execution: execution.optional(),
    resultId: idSchema.nullable(),
    resultRevision: z.number().int().positive().optional(),
    screens: z
      .array(
        z
          .object({
            screenId: idSchema.nullable(),
            route: z.string().min(1).max(500),
            side: z.enum(['base', 'candidate']),
            status: z.enum(['captured', 'failed']),
            reason: z.string().max(500).nullable(),
          })
          .strict()
      )
      .max(10)
      .optional(),
    benchmark: z
      .object({ id: idSchema, arm: z.enum(['current', 'candidate']), caseKey: z.string().max(200) })
      .strict()
      .optional(),
  })
  .strict()
export const runtimeSnapshotSchema = z
  .object({
    sha: sourceCommit,
    complete: z.boolean(),
    files: z.array(
      z
        .object({
          path: pathSchema,
          digest: text,
          content: z.string().nullable(),
          encoding: z.enum(['utf8', 'base64']),
          kind: z.enum(['text', 'binary', 'symlink', 'submodule']),
          reason: nullableText,
          mode: z.enum(['100644', '100755']).optional(),
        })
        .strict()
    ),
  })
  .strict()
const pull = z
  .object({
    remoteId: text,
    url: text,
    branch: text,
    baseBranch: text,
    headSha: sourceCommit,
    baseSha: sourceCommit,
    state: z.enum(['open', 'closed', 'merged']),
    draft: z.boolean(),
    title: text,
    files: z.array(
      z
        .object({
          path: pathSchema,
          previousPath: pathSchema.nullable(),
          additions: z.number().int().nonnegative(),
          deletions: z.number().int().nonnegative(),
          patch: nullableText,
          kind: z.enum(['text', 'binary', 'renamed', 'generated', 'unknown']),
        })
        .strict()
    ),
    complete: z.boolean(),
    labels: z.array(text),
    checks: z.array(
      z
        .object({
          name: text,
          headSha: sourceCommit,
          baseSha: sourceCommit.nullable(),
          status: z.enum(['passed', 'failed', 'pending', 'unknown']),
          trusted: z.boolean(),
          enforced: z.boolean(),
        })
        .strict()
    ),
    approvalsSatisfied: z.boolean().nullable(),
    protectionSatisfied: z.boolean().nullable(),
    conflict: z.boolean().nullable(),
    upToDate: z.boolean().nullable().optional(),
    mergeCommitSha: sourceCommit.optional(),
    mergeQueued: z.boolean(),
    comments: z
      .array(
        z
          .object({
            id: text,
            author: text,
            kind: z.enum(['review', 'comment']),
            state: text.nullable(),
            body: text,
            at: z.number().finite(),
          })
          .strict()
      )
      .optional(),
  })
  .strict()

/** A baseline run's factory definition to verify: the checks it would register and what prepares them. */
export const factoryVerificationInputSchema = z
  .object({
    source: z.enum(['draft', 'repository']),
    digest,
    checks: z.array(checkSchema).max(30),
    afterCreate: factoryHooksSchema.shape.afterCreate,
    hookTimeoutMs: within(FACTORY_HOOK_TIMEOUT_MS).optional(),
    tools: factoryToolsSchema.optional(),
  })
  .strict() satisfies z.ZodType<FactoryVerificationInput>
/** What the runner established of it: its preparation steps and each check's result, in the input's order. */
export const factoryVerificationOutputSchema = z
  .object({
    digest,
    preparation: z.array(hookResultSchema).max(2),
    checks: z
      .array(
        z
          .object({
            name: checkSchema.shape.name,
            command: checkSchema.shape.command,
            status: z.enum(['passed', 'excluded']),
            reason: z.enum(FACTORY_CHECK_EXCLUSIONS).nullable(),
            step: z.enum(['check', 'installTools', 'afterCreate']),
            exitCode: z.number().int().nullable(),
            durationMs: z.number().int().nonnegative().safe(),
          })
          .strict()
          .refine((check) => (check.status === 'passed') === (check.reason === null))
          .meta({
            if: { properties: { status: { const: 'passed' } } },
            then: { properties: { reason: { type: 'null' } } },
            else: { properties: { reason: { not: { type: 'null' } } } },
          })
      )
      .max(30),
  })
  .strict() satisfies z.ZodType<FactoryVerificationOutput>

export const runtimeWorkInputSchema = z
  .object({
    run,
    remainingMs: activeMs,
    /** The tokens left in the work's allowance when it started; the model gateway stops the work once its model calls used them. */
    remainingTokens: z.number().nonnegative().finite().optional(),
    project: z
      .object({
        ...entity,
        name: text,
        evolutionId: idSchema.optional(),
        status: z.enum(['active', 'paused', 'disconnected', 'needs_attention']),
        profileId: idSchema,
        baselineId: idSchema.nullable(),
        ontologyEnabled: z.boolean(),
        authorityEpoch: z.number().int().nonnegative(),
      })
      .strict(),
    snapshot: runtimeSnapshotSchema,
    request: z.object({ title: text, body: text }).strict().nullable(),
    ticketReview: z
      .object({
        fixed: z
          .object({ items: ticketReviewItemsSchema, scenarios: z.array(ticketReviewScenarioSchema).max(200) })
          .strict()
          .nullable(),
      })
      .strict()
      .optional(),
    decisions: z.array(
      z
        .object({
          title: text,
          body: text,
          verification: z.array(text),
          scope: decisionScopeSchema.optional(),
          originalRequest: z
            .object({
              title: text,
              body: text,
              source: z
                .object({
                  provider: requestProvider,
                  objectId: text,
                  revision: text,
                  url: nullableText,
                })
                .strict(),
            })
            .strict()
            .optional(),
          requiredScenarios: z.array(businessScenarioSchema).optional(),
          owningContracts: z.array(evidenceSchema).optional(),
          adoptionPrerequisites: z.array(decisionAdoptionSchema.extend({ digest: text })).optional(),
        })
        .strict()
    ),
    ontology,
    analysis: analysisInput.nullable().optional(),
    review: runtimeReviewEvidenceSchema.optional(),
    reviewGuidance: reviewAssessmentSchema.optional(),
    previousOntology: ontologyData.extend({ id: idSchema, sourceSha: sourceCommit }).nullable().optional(),
    previousFailure: nullableText,
    repairEvidence: z
      .object({
        round: z.number().int().nonnegative(),
        checks: z
          .array(z.object({ name: text, status: z.enum(['failed', 'unknown']), summary: text }).strict())
          .max(30),
        scenarios: z
          .array(
            z
              .object({
                id: idSchema,
                status: z.enum(['failed', 'unknown']),
                input: text,
                expectedOutcome: text,
                probe: z
                  .object({
                    base: z.enum(['passed', 'failed', 'unknown']),
                    candidate: z.enum(['passed', 'failed', 'unknown']),
                    output: z.string().max(4000),
                  })
                  .strict()
                  .nullable(),
              })
              .strict()
          )
          .max(200),
        reasons: z.array(text).max(200),
      })
      .strict()
      .nullable()
      .optional(),
    evaluationProbes: z.array(evaluationProbeSchema).max(200).optional(),
    evaluationUiTests: z.array(uiTestSchema).max(UI_TESTS_MAX).optional(),
    phase: z.enum(['plan', 'build', 'evaluate']).optional(),
    plan: evaluationPlanSchema.nullable().optional(),
    evaluationFeedback: z.string().max(8000).nullable().optional(),
    planRejection: z.string().max(8000).nullable().optional(),
    returnedDecision: z
      .object({ ownerPath: text, action: z.enum(['request_changes', 'reject']), opinion: text })
      .strict()
      .nullable()
      .optional(),
    previousBaseline: z
      .object({
        coverage: z.array(baselineCandidate.shape.coverage.element.extend({ digest: text.optional() })),
        changes: z.array(inputChange),
        conflicts: z.array(text),
        summary: text,
      })
      .strict()
      .nullable()
      .optional(),
    factoryVerification: factoryVerificationInputSchema.optional(),
    providerLimits: z.object({ commitFiles: z.number().int().positive() }).strict().nullable().optional(),
  })
  .strict() satisfies z.ZodType<WorkInput>

/** The object body is verified byte-for-byte before this schema is evaluated. */
export const runtimeInputSchema = z.discriminatedUnion('kind', [
  z.object({ kind: z.literal('perform'), work: runtimeWorkInputSchema }).strict(),
  /** One pull request's four-perspective review against the active rubric; it never sees a credential. */
  z
    .object({
      kind: z.literal('assess'),
      snapshot: runtimeSnapshotSchema,
      pull,
      rubric: tierRubricSchema.nullable(),
      ontology,
      request: z.object({ title: text, body: text }).strict().nullable(),
      behaviors: z
        .array(
          z
            .object({
              scenarioId: idSchema,
              criterion: text,
              expectedOutcome: text,
              unexecuted: z.boolean().optional(),
            })
            .strict()
        )
        .max(200),
      remainingMs: activeMs,
    })
    .strict(),
  /** The registered development checks for one fixed head, run network-free like a change round's checks. */
  z
    .object({
      kind: z.literal('check'),
      snapshot: runtimeSnapshotSchema,
      checks: z.array(checkSchema).min(1).max(30),
      tools: factoryToolsSchema.optional(),
      toolsTimeoutMs: within(FACTORY_HOOK_TIMEOUT_MS).optional(),
      remainingMs: activeMs,
    })
    .strict(),
])

const uiSideRun = z
  .object({
    ran: z.boolean(),
    reason: z
      .enum([
        'preparation_failed',
        'not_ready',
        'seed_failed',
        'seed_timed_out',
        'browser_failed',
        'timed_out',
        'time_exhausted',
      ])
      .nullable(),
    preparation: z
      .object({
        status: hookResultStatusSchema,
        durationMs: z.number().int().nonnegative(),
      })
      .strict()
      .nullable(),
    log: z.string().max(2000),
    browser: z.string().max(200).nullable(),
  })
  .strict()
const uiTestRun = z
  .object({
    status: z.enum(['passed', 'failed', 'not_run']),
    reason: z.enum(['side_not_run', 'time_exhausted', 'login_failed']).nullable(),
    steps: z
      .array(
        z
          .object({
            phase: z.enum(['login', 'test']),
            status: z.enum(['passed', 'failed', 'skipped']),
            durationMs: z.number().int().min(0).max(600_000),
            failure: z
              .enum(['not_found', 'ambiguous', 'timeout', 'mismatch', 'navigation', 'unavailable'])
              .nullable(),
            observed: z.string().max(500).nullable(),
            screen: z
              .object({
                status: z.enum(['captured', 'omitted', 'failed']),
                digest: digest.nullable(),
                path: z.string().max(500).nullable(),
              })
              .strict()
              .nullable(),
          })
          .strict()
      )
      .max(UI_TEST_STEPS_MAX + UI_LOGIN_STEPS_MAX),
  })
  .strict()

export const runtimeWorkResultSchema = z
  .object({
    businessAssessment: businessAssessmentSchema.optional(),
    plan: planOutputSchema.optional(),
    candidate: candidateSchema,
    model: z.string().min(1).max(200),
    toolVersion: z.string().min(1).max(200),
    usage,
    rateLimits: rateLimits.optional(),
    hooks: z.array(hookResultSchema).max(5).optional(),
    interrupted: z.boolean().optional(),
    stalled: z.boolean().optional(),
    stalledProcess: z.enum(['modifying', 'planning', 'evaluating']).optional(),
    isolationViolated: z.boolean().optional(),
    workspace: z
      .object({
        state: z.enum(['off', 'reused', 'created', 'rebuilt']),
        reason: z.enum(['missing', 'mismatch', 'base_changed', 'unavailable']).optional(),
      })
      .strict()
      .optional(),
    screens: z
      .array(
        z
          .object({
            route: z.string().min(1).max(500),
            side: z.enum(['base', 'candidate']),
            status: z.enum(['captured', 'failed']),
            png: z
              .string()
              .max(PREVIEW_MAX_BYTES * 2)
              .optional(),
            digest: digest.optional(),
            reason: z.string().max(500).optional(),
          })
          .strict()
      )
      .max(10)
      .optional(),
    /** The UI test lane's report: review evidence beside the screens, never inside the business assessment. */
    uiReport: z
      .object({
        planRevision: z.number().int().positive(),
        status: z.enum(['ran', 'skipped']),
        skipReason: z
          .enum(['no_tests', 'scenario_failed', 'unproven', 'not_run', 'time_exhausted'])
          .nullable(),
        sides: z.object({ base: uiSideRun, candidate: uiSideRun }).strict().nullable(),
        tests: z.array(uiTestSchema).max(UI_TESTS_MAX),
        refused: z
          .array(
            z
              .object({
                file: z.string().max(100),
                scenarioId: idSchema.nullable(),
                reason: z.enum([
                  'unsafe_path',
                  'over_limit',
                  'malformed',
                  'unknown_scenario',
                  'duplicate',
                  'unknown_account',
                  'no_login',
                  'too_many_screenshots',
                  'probe_file',
                ]),
              })
              .strict()
          )
          .max(20),
        results: z
          .array(
            z
              .object({ scenarioId: idSchema, digest: textSchema, base: uiTestRun, candidate: uiTestRun })
              .strict()
          )
          .max(UI_TESTS_MAX),
        screens: z
          .array(z.object({ digest, png: z.string().max(UI_SCREEN_BASE64_MAX) }).strict())
          .max(UI_SCREENS_MAX),
      })
      .strict()
      .optional(),
    workflowObservations: z.array(runtimeWorkflowObservationSchema).optional(),
    factoryVerification: factoryVerificationOutputSchema.optional(),
  })
  .strict() satisfies z.ZodType<WorkResult>

export const runtimeReviewResultSchema = z
  .object({
    review: pullReviewSchema,
    model: z.string().min(1).max(200),
    toolVersion: z.string().min(1).max(200),
    usage,
  })
  .strict() satisfies z.ZodType<ReviewTaskResult>
export const runtimeCheckResultSchema = z
  .object({ checks: z.array(checkResult).max(30), hooks: z.array(hookResultSchema).max(1).optional() })
  .strict() satisfies z.ZodType<CheckTaskResult>
/** Exactly one result shape per input kind; strict objects keep the shapes from parsing as each other. */
export const runtimeResultSchema = z.union([
  runtimeWorkResultSchema,
  runtimeReviewResultSchema,
  runtimeCheckResultSchema,
])

/** The most bytes one call's record takes once it keeps no messages, its model name at full length included. */
export const MODEL_CALL_RECORD_MAX_BYTES = 1_536
/**
 * The most calls one round reports: the records of that many, without messages, fill at most half of an
 * output. Messages are what give way within the output's limit; a call never does.
 */
export const MODEL_CALLS_MAX = Math.floor(RUNTIME_OUTPUT_MAX_BYTES / 2 / MODEL_CALL_RECORD_MAX_BYTES)
/**
 * Bounds of the message metadata the trusted model gateway records for one round. A call records the request
 * messages it added and its response messages, at most `MODEL_CALL_MESSAGES_MAX` of each, the latest. No
 * message text, tool argument or tool answer is recorded, only its length. A patch-style tool call lists at
 * most `MODEL_CHANGED_FILES_MAX` files, each path at most `MODEL_PATH_MAX` characters; a file past either
 * bound is only counted, as no path is ever cut.
 */
export const MODEL_CALL_MESSAGES_MAX = 16
export const MODEL_MESSAGE_PARTS_MAX = 16
export const MODEL_CHANGED_FILES_MAX = 64
export const MODEL_PATH_MAX = 1_000
const modelName = z.string().max(200)
const modelLength = z.number().int().nonnegative().safe()
const modelPath = z.string().min(1).max(MODEL_PATH_MAX)
export const modelMessageSchema = z
  .object({
    role: z.enum(['system', 'user', 'assistant', 'tool']),
    parts: z
      .array(
        z.discriminatedUnion('type', [
          z.object({ type: z.literal('text'), length: modelLength }).strict(),
          z
            .object({
              type: z.literal('tool_call'),
              id: modelName.nullable(),
              name: modelName,
              length: modelLength,
              files: z
                .array(
                  z
                    .object({
                      path: modelPath,
                      change: z.enum(['add', 'update', 'delete']),
                      movedTo: modelPath.optional(),
                      added: modelLength,
                      removed: modelLength,
                    })
                    .strict()
                )
                .min(1)
                .max(MODEL_CHANGED_FILES_MAX)
                .optional(),
              omittedFiles: z.number().int().positive().safe().optional(),
            })
            .strict(),
          z
            .object({
              type: z.literal('tool_call_response'),
              id: modelName.nullable(),
              length: modelLength,
              exitCode: z.number().int().min(-2_147_483_648).max(4_294_967_295).optional(),
            })
            .strict(),
        ])
      )
      .min(1)
      .max(MODEL_MESSAGE_PARTS_MAX),
  })
  .strict() satisfies z.ZodType<ModelMessage>
export const modelCallSchema = z
  .object({
    model: z.string().min(1).max(200),
    startedAt: timestamp,
    durationMs: z.number().int().nonnegative().max(RUNTIME_MAX_ACTIVE_MS),
    inputTokens: tokens.nullable(),
    outputTokens: tokens.nullable(),
    input: z.array(modelMessageSchema).max(MODEL_CALL_MESSAGES_MAX),
    output: z.array(modelMessageSchema).max(MODEL_CALL_MESSAGES_MAX),
    failed: z.boolean(),
    messagesOmitted: z.literal(true).optional(),
    earlier: z
      .object({
        call: z
          .number()
          .int()
          .nonnegative()
          .max(MODEL_CALLS_MAX - 1),
        messages: z.number().int().positive().safe(),
      })
      .strict()
      .optional(),
    dropped: z.number().int().positive().safe().optional(),
  })
  .strict()
  .refine((call) => !call.messagesOmitted || (!call.input.length && !call.output.length))
  .meta({
    if: { properties: { messagesOmitted: { const: true } }, required: ['messagesOmitted'] },
    then: { properties: { input: { maxItems: 0 }, output: { maxItems: 0 } } },
  }) satisfies z.ZodType<ModelCall>
/** A call's earlier messages are in a call before it in the same round. */
export const modelCallsSchema = z
  .array(modelCallSchema)
  .max(MODEL_CALLS_MAX)
  .refine((calls) => calls.every((call, index) => !call.earlier || call.earlier.call < index))
  .meta({ 'x-milo-rules': ['earlierCalls'] })

export const runtimeOutputSchema = z
  .object({
    version: z.literal(1),
    workId,
    inputDigest: digest,
    revision,
    activeMs: z.number().int().nonnegative().safe(),
    terminated: z.literal(true),
    result: runtimeResultSchema.nullable(),
    error: runtimeErrorSchema.nullable(),
    /** The round's model calls, recorded by the trusted model gateway; absent when it recorded none. */
    modelCalls: modelCallsSchema.optional(),
  })
  .strict()
  .refine((value) => value.result !== null || value.error !== null)
  .meta({
    not: { properties: { result: { type: 'null' }, error: { type: 'null' } }, required: ['result', 'error'] },
  })

export type RuntimeProbe = z.infer<typeof runtimeProbeSchema>
export type RuntimeInput = z.input<typeof runtimeInputSchema>
export type RuntimeErrorCode = z.infer<typeof runtimeErrorSchema>
export type RuntimeOutput = z.input<typeof runtimeOutputSchema>
export type RuntimeResult = WorkResult | ReviewTaskResult | CheckTaskResult

/** Caller and Runtime share these exact keys; a grant cannot point at a sibling job. */
export function runtimeObjectKey(id: string, kind: 'input' | 'output'): string {
  return `jobs/${workId.parse(id)}/${kind}.json`
}

/** The candidate schema of one kind of work. */
const candidateSchemaOf = (kind: CandidateResult['kind']) =>
  candidateSchema.options.find((option) => option.shape.kind.value === kind)!

/** What a workflow step answers: the candidate of its kind, or none yet, and the artifacts it wrote. */
export const workflowStepAnswerSchemaOf = (kind: CandidateResult['kind']) =>
  z
    .object({
      candidate: candidateSchemaOf(kind).nullable(),
      artifacts: z.array(z.object({ id: idSchema, summary: textSchema }).strict()),
    })
    .strict()

/**
 * Every schema a model answers in, by the name its contract document has: each answer the runner asks Codex for.
 * The documents are the JSON Schema the model receives (see modelAnswerSchema).
 */
export function modelAnswerSchemas(): Map<string, z.ZodType> {
  const answers = new Map<string, z.ZodType>([
    ['planOutput', planOutputSchema],
    ['evaluationProbesOutput', evaluationProbesOutputSchema],
    ['evaluationVerdict', evaluationVerdictSchema],
    ['pullReview', pullReviewSchema],
  ])
  for (const option of candidateSchema.options) {
    const kind = option.shape.kind.value
    answers.set(`candidate-${kind}`, option)
    answers.set(`workflowStep-${kind}`, workflowStepAnswerSchemaOf(kind))
  }
  return answers
}
