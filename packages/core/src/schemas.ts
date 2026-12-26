import { z } from 'zod'
import { CODECOMMIT_ORIGIN, EXTERNAL_ID, ROLE_ARN } from './source-providers.js'
import { REQUEST_STATEMENT_PATH } from './request-answers.js'
import { FAILURE_CAUSES } from './causes.js'
import { ticketReviewOutputSchema } from './ticket-review.js'
import type { ReviewAssessment, ReviewImpact } from './evolution.js'
import type {
  BusinessAssessment,
  BusinessModel,
  BusinessScenario,
  ContractDiscrepancy,
  DecisionScope,
  DevelopmentCheck,
  EvaluationPlan,
  EvaluationProbe,
  EvaluationVerdict,
  Evidence,
  FileChange,
  IncomingEvent,
  Limits,
  PlannedScenario,
  PlanOutput,
  ProbeReceipt,
  ScenarioVerification,
  UiAssert,
  UiStep,
  UiTarget,
  UiTest,
  UiValue,
  WorkScope,
  WorkUnit,
} from './model.js'
import { CHECK_KINDS, CHECK_TIMEOUT_MS, UI_KEYS } from './model.js'
import type { CandidateResult } from './ports.js'

export const MAX_TEXT_LENGTH = 100_000
export const DEFAULT_LIMITS = { activeMs: 240 * 60 * 1000, rounds: 20 } as const
/** The total tokens an allowance without its own token limit may record. */
export const DEFAULT_TOKEN_LIMIT = 40_000_000
/** The most total tokens a limit may allow: the service capacity, never an unbounded allowance. */
export const MAX_TOKEN_LIMIT = 200_000_000
export const MAX_CONCURRENCY = 50
/** A model process that writes nothing for this long is stalled, and its round stops. */
export const STALL_MS = 5 * 60 * 1000
export const TERMINATION_GRACE_MS = 30_000
export const textSchema = z.string().min(1).max(MAX_TEXT_LENGTH)
/**
 * The contract form of text that must still say something once surrounding whitespace is ignored: an
 * ECMAScript `\S` is a character `trim` keeps.
 */
export const NOT_BLANK = { allOf: [{ pattern: '\\S' }] }
/**
 * The keywords a schema's metadata adds to state its contract rules in JSON Schema (see `pnpm contracts`): a
 * rule's JSON Schema form, or the names of rules implemented in code.
 */
export const CONTRACT_RULE_KEYWORDS = [
  'x-milo-rules',
  'if',
  'then',
  'else',
  'not',
  'allOf',
  'maxProperties',
  'propertyNames',
] as const

/** The largest `maxLength` a model's structured output takes; the provider refuses a schema with a larger one. */
const MAX_ANSWER_SCHEMA_LENGTH = 10_000

/**
 * The JSON Schema a model answers in: the schema's shape and value constraints without the contract rules its
 * metadata adds and the length limits over MAX_ANSWER_SCHEMA_LENGTH, which a model's structured output does not
 * take. The answer is parsed with the full schema.
 */
export function modelAnswerSchema(schema: z.ZodType): Record<string, unknown> {
  return z.toJSONSchema(schema, {
    override: ({ zodSchema, jsonSchema }) => {
      const meta = z.globalRegistry.get(zodSchema as unknown as z.ZodType) as
        Record<string, unknown> | undefined
      if (meta)
        for (const keyword of CONTRACT_RULE_KEYWORDS)
          if (keyword in meta) delete (jsonSchema as Record<string, unknown>)[keyword]
      if ((jsonSchema.maxLength ?? 0) > MAX_ANSWER_SCHEMA_LENGTH) delete jsonSchema.maxLength
    },
  }) as Record<string, unknown>
}
/** Text that must still say something once surrounding whitespace is ignored. */
const scopeTextSchema = textSchema.refine((value) => value.trim().length > 0).meta(NOT_BLANK)
export const idSchema = z.string().min(1).max(200)
const subtaskKeySchema = z.string().regex(/^[a-z0-9][a-z0-9-]{0,39}$/)
/**
 * The contract form of a relative repository path: not absolute, no backslash, no empty, `.` or `..` segment,
 * and no control character.
 */
const RELATIVE_PATH = String.raw`^(?![\s\S]*\\)(?!\/)(?![\s\S]*\/\/)(?![\s\S]*\/$)(?!(?:[\s\S]*\/)?\.\.?(?:\/|$))[^\x00-\x1f]+$`
export const pathSchema = z
  .string()
  .min(1)
  .max(2000)
  .refine(
    (value) =>
      !value.startsWith('/') &&
      !value.includes('\\') &&
      !value.split('/').some((part) => part === '..' || part === '.' || part === '') &&
      [...value].every((character) => character.charCodeAt(0) >= 32),
    'Relative repository path required'
  )
  .meta({ allOf: [{ pattern: RELATIVE_PATH }] })
/** Evidence cites a repository file or the fixed request statement; changes accept repository paths only. */
export const evidenceSchema = z
  .object({
    path: z.union([pathSchema, z.literal(REQUEST_STATEMENT_PATH)]),
    digest: textSchema,
    quote: z.string().max(4000),
  })
  .strict() satisfies z.ZodType<Evidence>
export const changeSchema = z
  .object({
    path: pathSchema,
    content: z.string().max(4_000_000).nullable(),
    encoding: z.enum(['utf8', 'base64']),
    executable: z.boolean().default(false),
  })
  .strict() satisfies z.ZodType<FileChange>
export const limitsSchema = z
  .object({
    activeMs: z.number().int().positive().finite(),
    rounds: z.number().int().positive().finite(),
    tokens: z.number().int().min(1).max(MAX_TOKEN_LIMIT).optional(),
  })
  .strict() satisfies z.ZodType<Limits>
/** What a registered check verifies; see `CHECK_KINDS`. */
export const checkKindSchema = z.enum(CHECK_KINDS)
export const checkSchema = z
  .object({
    name: z.string().min(1).max(200),
    command: z.array(z.string().max(4000)).min(1).max(100),
    kind: checkKindSchema.optional(),
    timeoutMs: z.number().int().min(CHECK_TIMEOUT_MS.min).max(CHECK_TIMEOUT_MS.max).optional(),
  })
  .strict() satisfies z.ZodType<DevelopmentCheck>
const projectCommonShape = {
  name: z.string().min(1).max(200),
  origin: z.url(),
  branch: z.string().min(1).max(200),
  checks: z.array(checkSchema).max(30),
  requiredCi: z.array(z.string().min(1).max(200)).max(100),
  ontologyEnabled: z.boolean().default(true),
}
export const roleDelegationShape = {
  roleArn: z.string().max(2048).regex(ROLE_ARN),
  externalId: z.string().regex(EXTERNAL_ID).optional(),
}
/** New connections select GitHub (token) or CodeCommit (delegated role); GitLab is rejected. */
export const projectInputSchema = z.discriminatedUnion('provider', [
  z
    .object({
      ...projectCommonShape,
      provider: z.literal('github'),
      repository: z.string().min(1).max(500),
      token: z.string().min(1).max(8000),
    })
    .strict(),
  z
    .object({
      ...projectCommonShape,
      provider: z.literal('codecommit'),
      origin: z.string().regex(CODECOMMIT_ORIGIN),
      repository: z
        .string()
        .min(1)
        .max(100)
        .regex(/^[\w.-]+$/),
      ...roleDelegationShape,
    })
    .strict(),
])
export const requestInputSchema = z
  .object({ title: z.string().min(1).max(300), body: textSchema, assigneeId: idSchema.nullable().optional() })
  .strict()
export const incomingEventSchema = z
  .object({
    objectId: z.string().min(1).max(2000),
    revision: z.string().min(1).max(1000),
    occurredAt: z.number().finite().nonnegative(),
    kind: z.enum(['created', 'updated', 'closed', 'alarm', 'recovered', 'removed']),
    title: z.string().min(1).max(1000),
    body: z.string().max(MAX_TEXT_LENGTH),
    url: z
      .url()
      .refine((value) => {
        // The URL check above reports a value that is not a URL; this rule only judges one that is.
        const url = URL.parse(value)
        return url !== null && url.protocol === 'https:' && !url.username && !url.password
      })
      .meta({ 'x-milo-rules': ['httpsWithoutCredentials'] })
      .nullable(),
  })
  .strict() satisfies z.ZodType<IncomingEvent>
const sourceVerdictSchema = z.enum(['stated', 'inferred', 'conflicting', 'unconfirmed'])
const businessElementSchema = z
  .object({
    id: idSchema,
    name: scopeTextSchema,
    meaning: scopeTextSchema,
    evidence: z.array(evidenceSchema),
    sourceVerdict: sourceVerdictSchema,
  })
  .strict()
const businessContractElementSchema = businessElementSchema.extend({
  contextId: idSchema,
  realizations: z.array(evidenceSchema),
  unresolvedReason: textSchema.nullable(),
})
const modelCoverageSchema = z
  .object({
    status: z.enum(['complete', 'not_applicable', 'unknown']),
    reason: textSchema,
    evidence: z.array(evidenceSchema),
  })
  .strict()
export const businessModelSchema = z
  .object({
    contexts: z.array(businessElementSchema.extend({ responsibility: scopeTextSchema })),
    rules: z.array(businessContractElementSchema.extend({ stepIds: z.array(idSchema) })),
    steps: z.array(
      businessContractElementSchema.extend({
        processId: idSchema,
        inputs: z.array(textSchema).min(1),
        outputs: z.array(textSchema).min(1),
        predecessors: z.array(idSchema),
        ruleIds: z.array(idSchema),
      })
    ),
    handoffs: z.array(
      businessContractElementSchema.extend({
        fromStepId: idSchema,
        toStepId: idSchema,
        eventId: idSchema,
        policyId: idSchema,
        condition: scopeTextSchema,
      })
    ),
    coverage: z
      .object({
        contexts: modelCoverageSchema,
        rules: modelCoverageSchema,
        flows: modelCoverageSchema,
        handoffs: modelCoverageSchema,
      })
      .strict(),
  })
  .strict() satisfies z.ZodType<BusinessModel>
export const workUnitSchema = z
  .object({
    id: idSchema,
    contextId: idSchema,
    responsibility: scopeTextSchema,
    ruleIds: z.array(idSchema),
    stepIds: z.array(idSchema),
    handoffIds: z.array(idSchema),
    allowedPaths: z.array(pathSchema),
    realizations: z.array(evidenceSchema),
    preconditions: z.array(
      z.object({ stepId: idSchema, condition: scopeTextSchema, evidence: z.array(evidenceSchema) }).strict()
    ),
    evidence: z.array(evidenceSchema),
    sourceVerdict: sourceVerdictSchema,
  })
  .strict() satisfies z.ZodType<WorkUnit>
/**
 * The shape of a scenario's pre-merge judgment. A blank detail and missing evidence are representable here so
 * that the control service turns an incomplete claim into a question instead of failing the whole analysis.
 */
export const scenarioVerificationSchema = z
  .object({
    source: z.enum(['request', 'supplemented']),
    kind: z.enum(['registered_check', 'new_test', 'required_ci', 'not_checkable']),
    detail: z.string().max(4000),
    evidence: z.array(evidenceSchema),
  })
  .strict() satisfies z.ZodType<ScenarioVerification>
export const businessScenarioSchema = z
  .object({
    id: idSchema,
    source: z.enum(['request', 'supplemented']),
    criterion: scopeTextSchema,
    input: scopeTextSchema,
    expectedOutcome: scopeTextSchema,
    behavior: z.enum(['changed', 'preserved']).optional(),
    ruleIds: z.array(idSchema),
    handoffIds: z.array(idSchema),
    checkRefs: z.array(idSchema),
    evidence: z.array(evidenceSchema),
    verification: scenarioVerificationSchema,
  })
  .strict() satisfies z.ZodType<BusinessScenario>
export const workScopeSchema = businessModelSchema.extend({
  basis: z.enum(['ontology', 'source']),
  concepts: z.array(
    businessElementSchema.extend({
      contextId: idSchema,
      importance: z.enum(['low', 'medium', 'high', 'unknown']),
    })
  ),
  workUnits: z.array(workUnitSchema),
  sharedScope: z.array(
    z
      .object({
        id: idSchema,
        responsibility: scopeTextSchema,
        contextIds: z.array(idSchema),
        ruleIds: z.array(idSchema),
        allowedPaths: z.array(pathSchema),
        evidence: z.array(evidenceSchema),
        sourceVerdict: sourceVerdictSchema,
      })
      .strict()
  ),
  scenarios: z.array(businessScenarioSchema),
  importanceEvidence: z.array(evidenceSchema),
  uncertainties: z.array(textSchema),
}) satisfies z.ZodType<WorkScope>
export const contractDiscrepancySchema = z
  .object({
    scenarioId: idSchema,
    ruleIds: z.array(idSchema),
    expected: scopeTextSchema,
    actual: scopeTextSchema,
    contract: z.array(evidenceSchema),
    evidence: z.array(evidenceSchema),
  })
  .strict() satisfies z.ZodType<ContractDiscrepancy>
export const decisionScopeSchema = z
  .object({
    contextIds: z.array(idSchema).min(1),
    ruleIds: z.array(idSchema).min(1),
    handoffIds: z.array(idSchema),
    scenarioIds: z.array(idSchema).min(1),
    owner: z
      .object({
        path: pathSchema
          .refine((path) => /^docs\/adr\/.+\.md$/.test(path))
          .meta({ allOf: [{ pattern: RELATIVE_PATH }, { pattern: String.raw`^docs\/adr\/.+\.md$` }] }),
        question: scopeTextSchema,
        boundary: scopeTextSchema,
        mode: z.enum(['reuse', 'amend', 'new', 'branch']),
        rationale: scopeTextSchema.nullable(),
        branchOf: pathSchema.nullable(),
      })
      .strict(),
  })
  .strict() satisfies z.ZodType<DecisionScope>
export const decisionAdoptionSchema = z
  .object({
    kind: z.enum(['ontology', 'profile']),
    id: idSchema,
    revision: z.number().int().positive(),
    impact: scopeTextSchema,
  })
  .strict()
/** A probe file path inside the evaluation directory, never outside it. */
export const probePathSchema = pathSchema
  .refine(
    (path) => path.startsWith('.milo-evaluation/') && path.length > '.milo-evaluation/'.length,
    'Probe files belong to the evaluation directory.'
  )
  .meta({ allOf: [{ pattern: RELATIVE_PATH }, { pattern: String.raw`^\.milo-evaluation\/[\s\S]` }] })
const probeCommand = z.array(z.string().min(1).max(1000)).min(1).max(50)
/** An evaluator's first output for a plan revision: the probes it wrote from the plan alone, named by path. */
export const evaluationProbesOutputSchema = z
  .object({
    probes: z
      .array(
        z
          .object({
            scenarioId: idSchema,
            paths: z.array(probePathSchema).min(1).max(10),
            command: probeCommand,
          })
          .strict()
      )
      .max(200),
  })
  .strict()
export const evaluationProbeSchema = z
  .object({
    scenarioId: idSchema,
    files: z
      .array(z.object({ path: probePathSchema, content: z.string().max(200_000) }).strict())
      .min(1)
      .max(10),
    command: probeCommand,
  })
  .strict() satisfies z.ZodType<EvaluationProbe>
const probeOutcomeSchema = z
  .object({
    status: z.enum(['passed', 'failed', 'unknown']),
    exitCode: z.number().int().nullable(),
    output: z.string().max(4000),
  })
  .strict()
export const probeReceiptSchema = z
  .object({
    scenarioId: idSchema,
    digest: textSchema,
    base: probeOutcomeSchema,
    candidate: probeOutcomeSchema,
  })
  .strict() satisfies z.ZodType<ProbeReceipt>
/** The most UI tests one evaluation runs: one per scenario, the rest refused. */
export const UI_TESTS_MAX = 5
/** The most steps one UI test takes, the administrator's login steps not counted. */
export const UI_TEST_STEPS_MAX = 30
/** The most screenshot steps one UI test takes; a failed step's own capture is not one. */
export const UI_TEST_SHOTS_MAX = 3
/** The most steps the runner's declared login takes before a test signed in as an account. */
export const UI_LOGIN_STEPS_MAX = 5
/** An absolute path within the app, such as `/orders?status=open`: never a scheme, a host or a port. */
export const ROUTE_PATTERN = /^\/[A-Za-z0-9._~!$&'()*+,;=:@%/?#-]*$/
/**
 * A test account's name: lowercase letters, digits and `-`, starting with a letter. `constructor` is refused, as an
 * object key it would name a prototype member.
 */
export const UI_ACCOUNT_NAME = /^(?!constructor$)[a-z][a-z0-9-]{0,31}$/
const uiRoute = z.string().max(500).regex(ROUTE_PATTERN, 'a route is an absolute path such as /orders')
const uiName = z.string().min(1).max(200)
const uiAccountName = z
  .string()
  .regex(UI_ACCOUNT_NAME, 'an account name is lowercase letters, digits and "-"')
/** The element a UI step operates or checks; the page's own markup is never a selector here. */
export const uiTargetSchema = z.discriminatedUnion('by', [
  z
    .object({
      by: z.literal('role'),
      role: z.string().regex(/^[a-z]{1,40}$/),
      name: uiName,
    })
    .strict(),
  z.object({ by: z.literal('name'), name: uiName }).strict(),
  z
    .object({
      by: z.literal('testId'),
      testId: z.string().regex(/^[A-Za-z0-9_.:-]{1,100}$/),
    })
    .strict(),
]) satisfies z.ZodType<UiTarget>
export const uiAssertSchema = z.discriminatedUnion('kind', [
  z.object({ kind: z.enum(['visible', 'hidden']), target: uiTargetSchema }).strict(),
  z.object({ kind: z.literal('text'), text: z.string().min(1).max(1000) }).strict(),
  z.object({ kind: z.literal('path'), route: uiRoute }).strict(),
]) satisfies z.ZodType<UiAssert>
/** A fill step's value: a text, or a test account's field by name, put in by the runner as it runs the step. */
export const uiValueSchema = z.discriminatedUnion('from', [
  z.object({ from: z.literal('text'), text: z.string().min(1).max(1000) }).strict(),
  z
    .object({
      from: z.literal('account'),
      account: uiAccountName,
      field: z.enum(['username', 'password']),
    })
    .strict(),
]) satisfies z.ZodType<UiValue>
/** One declared UI step: no step runs code in the page, and a route never leaves the app. */
export const uiStepSchema = z.discriminatedUnion('action', [
  z.object({ action: z.literal('goto'), route: uiRoute }).strict(),
  z.object({ action: z.literal('click'), target: uiTargetSchema }).strict(),
  z.object({ action: z.literal('fill'), target: uiTargetSchema, value: uiValueSchema }).strict(),
  z.object({ action: z.literal('press'), key: z.enum(UI_KEYS) }).strict(),
  z
    .object({
      action: z.literal('waitFor'),
      target: uiTargetSchema,
      state: z.enum(['visible', 'hidden']),
    })
    .strict(),
  z.object({ action: z.literal('expect'), assert: uiAssertSchema }).strict(),
  z.object({ action: z.literal('screenshot'), label: z.string().min(1).max(100) }).strict(),
]) satisfies z.ZodType<UiStep>
/** An evaluator's UI test of one scenario; review evidence that never decides it. */
export const uiTestSchema = z
  .object({
    scenarioId: idSchema,
    account: uiAccountName.optional(),
    steps: z.array(uiStepSchema).min(1).max(UI_TEST_STEPS_MAX),
  })
  .strict() satisfies z.ZodType<UiTest>
/** Bounded public text a plan or an evaluation writes for the next phase; model output, never authority. */
const phaseTextSchema = z.string().trim().min(1).max(8000)
export const plannedScenarioSchema = z
  .object({ scenarioId: idSchema, interface: phaseTextSchema, testMethod: phaseTextSchema })
  .strict() satisfies z.ZodType<PlannedScenario>
/** A plan phase's output: every required scenario's interface and test method, and the scenarios it cannot plan. */
export const planOutputSchema = z
  .object({
    scenarios: z.array(plannedScenarioSchema).max(200),
    notes: z.string().max(8000),
    scenarioProblems: z.array(z.object({ scenarioId: idSchema, reason: phaseTextSchema }).strict()).max(200),
  })
  .strict() satisfies z.ZodType<PlanOutput>
export const evaluationPlanSchema = z
  .object({
    revision: z.number().int().positive(),
    scenarios: z.array(plannedScenarioSchema).max(200),
    notes: z.string().max(8000),
    replanOf: z
      .object({ round: z.number().int().nonnegative(), feedback: phaseTextSchema })
      .strict()
      .optional(),
    createdAt: z.number().finite().nonnegative(),
  })
  .strict() satisfies z.ZodType<EvaluationPlan>
/** The evaluation's choice once its receipts did not prove every scenario. */
export const evaluationVerdictSchema = z
  .object({ next: z.enum(['rebuild', 'replan', 'accept']), feedback: phaseTextSchema })
  .strict() satisfies z.ZodType<EvaluationVerdict>
export const businessAssessmentSchema = z
  .object({
    sourceSha: textSchema,
    scopeDigest: textSchema,
    changeDigest: textSchema,
    checkDigest: textSchema,
    planRevision: z.number().int().positive(),
    probes: z.array(evaluationProbeSchema).max(200),
    receipts: z.array(probeReceiptSchema).max(200),
    verdict: evaluationVerdictSchema.optional(),
  })
  .strict() satisfies z.ZodType<BusinessAssessment>

export const reviewImpactSchema = z
  .object({ status: z.enum(['needed', 'unnecessary', 'unknown']), reason: textSchema })
  .strict() satisfies z.ZodType<ReviewImpact>
export const reviewAssessmentSchema = z
  .object({
    summary: textSchema,
    findings: z.array(
      z
        .object({
          id: idSchema,
          verdict: z.enum(['met', 'violated', 'unknown']),
          summary: textSchema,
          cause: z.enum(FAILURE_CAUSES).optional(),
          causeReason: textSchema.optional(),
          contextIds: z.array(idSchema),
          ruleIds: z.array(idSchema),
          handoffIds: z.array(idSchema),
          scenarioIds: z.array(idSchema),
          evidenceIds: z.array(idSchema).min(1),
        })
        .strict()
    ),
    impacts: z.object({ ontology: reviewImpactSchema, workflow: reviewImpactSchema }).strict(),
    proposals: z.array(
      z
        .object({
          id: idSchema,
          target: z.enum(['ontology', 'profile', 'decision', 'baseline']),
          findingIds: z.array(idSchema).min(1),
          contextIds: z.array(idSchema),
          ruleIds: z.array(idSchema),
          adrPaths: z.array(pathSchema),
          scenarioIds: z.array(idSchema),
          before: textSchema,
          after: textSchema,
          reason: textSchema,
          workflowJson: textSchema.nullable(),
          registeredCheck: textSchema.nullable(),
          noCheckReason: textSchema.nullable(),
          verification: z.array(textSchema).optional(),
        })
        .strict()
    ),
    uncertainties: z.array(textSchema),
  })
  .strict() satisfies z.ZodType<ReviewAssessment>

export const candidateSchema = z.discriminatedUnion('kind', [
  z
    .object({
      kind: z.literal('baseline'),
      summary: textSchema,
      coverage: z.array(
        z
          .object({
            path: pathSchema,
            status: z.enum(['analyzed', 'excluded', 'unknown']),
            reason: textSchema,
          })
          .strict()
      ),
      changes: z.array(changeSchema),
      conflicts: z.array(textSchema),
      toolVersion: textSchema,
    })
    .strict(),
  z
    .object({
      kind: z.literal('ontology'),
      turtle: textSchema,
      businessModel: businessModelSchema.optional(),
      concepts: z.array(
        z
          .object({
            id: idSchema,
            contextId: idSchema.optional(),
            name: textSchema,
            meaning: textSchema,
            importance: z.enum(['low', 'medium', 'high', 'unknown']),
            evidence: z.array(evidenceSchema),
            sourceVerdict: z.enum(['stated', 'inferred', 'conflicting', 'unconfirmed']),
          })
          .strict()
      ),
      relations: z.array(
        z
          .object({
            from: idSchema,
            to: idSchema,
            kind: z.enum(['hasPart', 'refersTo', 'correspondsTo']),
            meaning: textSchema,
            evidence: z.array(evidenceSchema),
            sourceVerdict: z.enum(['stated', 'inferred', 'conflicting', 'unconfirmed']),
          })
          .strict()
      ),
      uncertainties: z.array(textSchema),
      toolVersion: textSchema,
    })
    .strict(),
  z
    .object({
      kind: z.literal('analysis'),
      analysis: z
        .object({
          kind: z.enum(['bug', 'feature', 'contract_change', 'no_change', 'clarification']),
          summary: textSchema,
          affectedPaths: z.array(pathSchema),
          checkCandidates: z.array(textSchema).min(1),
          evidence: z.array(evidenceSchema),
          importance: z.enum(['low', 'medium', 'high', 'unknown']),
          uncertainties: z.array(textSchema),
          contractChanges: z.boolean(),
          workScope: workScopeSchema.optional(),
          discrepancies: z.array(contractDiscrepancySchema).optional(),
          otherRepositories: z.array(scopeTextSchema.max(500)).max(20).optional(),
          // Bounded generously so an oversized split is discarded by the controller, never failing the analysis.
          subtasks: z
            .array(
              z
                .object({
                  key: subtaskKeySchema,
                  title: scopeTextSchema.max(200),
                  goal: scopeTextSchema.max(4000),
                  dependsOn: z.array(subtaskKeySchema).max(20),
                })
                .strict()
            )
            .max(20)
            .optional(),
          discoveries: z
            .array(z.object({ title: scopeTextSchema.max(200), summary: scopeTextSchema.max(4000) }).strict())
            .max(10)
            .optional(),
          // What it says is checked by the control service, so an item claimed but empty becomes a question.
          ticketReview: ticketReviewOutputSchema.optional(),
        })
        .strict(),
    })
    .strict(),
  z
    .object({
      kind: z.literal('decision'),
      title: textSchema,
      body: textSchema,
      verification: z.array(textSchema).min(1),
      prerequisites: z.array(idSchema),
      scope: decisionScopeSchema,
      adoptionPrerequisites: z.array(decisionAdoptionSchema).max(50),
    })
    .strict(),
  z
    .object({
      kind: z.literal('change'),
      changes: z.array(changeSchema),
      checks: z.array(
        z
          .object({
            name: textSchema,
            command: z.array(z.string()),
            exitCode: z.number().int().nullable(),
            status: z.enum(['passed', 'failed', 'unknown']),
            durationMs: z.number().nonnegative(),
            summary: z.string(),
          })
          .strict()
      ),
      summary: textSchema,
      scopeChanged: z.boolean(),
    })
    .strict(),
  z.object({ kind: z.literal('review'), assessment: reviewAssessmentSchema }).strict(),
]) satisfies z.ZodType<CandidateResult>
