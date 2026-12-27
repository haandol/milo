import { z } from 'zod'
import type { CheckResult, DevelopmentCheck, TaskKind } from './model.js'
import { NOT_BLANK, checkSchema, evidenceSchema, idSchema, pathSchema, textSchema } from './schemas.js'

const stageSchema = z.enum(['baseline', 'ontology', 'analysis', 'decision', 'change', 'review'])
const preconditionSchema = z.enum([
  'current_authority',
  'fixed_basis',
  'current_merge_policy',
  'cumulative_budget',
  'adopted_baseline',
  'ontology_enabled',
  'analyzed_request',
  'approval_on_new_contract',
  'registered_development_checks',
])
const stopRuleSchema = z.enum([
  'authority_lost',
  'project_inactive',
  'cancelled',
  'basis_changed',
  'budget_exhausted',
  'termination_unknown',
  'outcome_unknown',
  'approval_missing',
  'check_failed',
  'scope_changed',
])
const revisionReferenceSchema = z.object({ id: idSchema, revision: z.number().int().positive() }).strict()

/** Observable work contracts only; guards name controller obligations and confer no authority. */
export const workflowSchema = z
  .object({
    entries: z.array(z.object({ stage: stageSchema, stepId: idSchema }).strict()),
    steps: z.array(
      z
        .object({
          id: idSchema,
          stage: stageSchema,
          purpose: textSchema.refine((value) => value.trim().length > 0).meta(NOT_BLANK),
          responsibility: textSchema.refine((value) => value.trim().length > 0).meta(NOT_BLANK),
          inputs: z.array(idSchema).min(1),
          outputs: z.array(idSchema).min(1),
          preconditions: z.array(preconditionSchema),
          requiredChecks: z.array(checkSchema),
          stopRules: z.array(stopRuleSchema),
          contextIds: z.array(idSchema),
          ruleIds: z.array(idSchema),
          adrPaths: z.array(pathSchema),
          decisionIds: z.array(idSchema),
        })
        .strict()
    ),
    handoffs: z.array(
      z.object({ from: idSchema, to: idSchema, artifacts: z.array(idSchema).min(1) }).strict()
    ),
    references: z
      .object({
        baseline: revisionReferenceSchema.extend({ sourceSha: idSchema }),
        ontology: revisionReferenceSchema.optional(),
        contextIds: z.array(idSchema),
        ruleIds: z.array(idSchema),
        adrs: z.array(evidenceSchema),
        decisions: z.array(revisionReferenceSchema.extend({ digest: textSchema })),
      })
      .strict()
      .optional(),
  })
  .strict()

export type WorkflowDefinition = z.infer<typeof workflowSchema>
export type WorkflowStep = WorkflowDefinition['steps'][number]
type Step = WorkflowStep
type Preconditions = Step['preconditions']
type StopRules = Step['stopRules']

const commonInputs = ['fixed_source', 'fixed_profile']
const commonPreconditions: Preconditions = [
  'current_authority',
  'fixed_basis',
  'current_merge_policy',
  'cumulative_budget',
]
const commonStops: StopRules = [
  'authority_lost',
  'project_inactive',
  'cancelled',
  'basis_changed',
  'budget_exhausted',
  'termination_unknown',
  'outcome_unknown',
]
const stageContracts: Record<
  TaskKind,
  Pick<Step, 'purpose' | 'responsibility' | 'inputs' | 'outputs' | 'preconditions' | 'stopRules'>
> = {
  baseline: {
    purpose: '기존 결정과 개발 지침을 검토 가능한 기준선 후보로 보존한다.',
    responsibility: '고정한 소스 전체의 검토 범위와 기준선 후보를 반환한다.',
    inputs: commonInputs,
    outputs: ['baseline_candidate', 'coverage'],
    preconditions: [],
    stopRules: [],
  },
  ontology: {
    purpose: '채택된 기준선의 업무 의미를 근거가 있는 모델 후보로 전달한다.',
    responsibility: '고정한 기준선과 소스에 대응하는 온톨로지 후보와 근거를 반환한다.',
    inputs: [...commonInputs, 'adopted_baseline'],
    outputs: ['ontology_candidate', 'source_evidence'],
    preconditions: ['adopted_baseline', 'ontology_enabled'],
    stopRules: [],
  },
  analysis: {
    purpose: '요청과 기존 계약의 차이를 분류하고 확인할 범위를 전달한다.',
    responsibility: '고정 요청의 분석 결과와 소스 근거, 검사 후보를 반환한다.',
    inputs: [...commonInputs, 'adopted_baseline', 'fixed_request', 'fixed_ontology'],
    outputs: ['analysis', 'source_evidence', 'check_candidates'],
    preconditions: ['adopted_baseline'],
    stopRules: [],
  },
  decision: {
    purpose: '새 계약이나 계약 변경을 사용자가 검토할 결정 후보로 만든다.',
    responsibility: '분석에 대응하는 결정 후보와 관찰 기준, 선행 결정 참조를 반환한다.',
    inputs: [...commonInputs, 'adopted_baseline', 'fixed_request', 'fixed_ontology', 'fixed_analysis'],
    outputs: ['decision_candidate', 'verification', 'prerequisites'],
    preconditions: ['adopted_baseline', 'analyzed_request'],
    stopRules: [],
  },
  change: {
    purpose: '승인된 범위의 실제 변경과 같은 변경에서 실행한 개발 검사 결과를 전달한다.',
    responsibility: '고정 분석과 필요한 결정 승인을 확인하고 변경 후보, 검사 결과와 범위 결과를 반환한다.',
    inputs: [
      ...commonInputs,
      'adopted_baseline',
      'fixed_request',
      'fixed_ontology',
      'fixed_analysis',
      'decision_approvals',
    ],
    outputs: ['change_candidate', 'development_check_results', 'change_scope'],
    preconditions: [
      'adopted_baseline',
      'analyzed_request',
      'approval_on_new_contract',
      'registered_development_checks',
    ],
    stopRules: ['approval_missing', 'check_failed', 'scope_changed'],
  },
  review: {
    purpose: '고정 실행의 관찰 근거를 검토하고 의미 변경 후보를 반환한다.',
    responsibility: '업무 경계와 인계·검사·중단을 대조하며 어떤 대상도 승인하지 않는다.',
    inputs: [...commonInputs, 'fixed_review'],
    outputs: ['review_candidate'],
    preconditions: [],
    stopRules: [],
  },
}

/** Each entry describes one finite task iteration. Retry admission and cumulative limits stay with the controller. */
export function defaultWorkflow(
  stages: readonly TaskKind[],
  checks: readonly DevelopmentCheck[]
): WorkflowDefinition {
  return {
    entries: stages.map((stage) => ({ stage, stepId: stage })),
    steps: stages.map((stage) => ({
      ...structuredClone(stageContracts[stage]),
      id: stage,
      stage,
      preconditions: [...commonPreconditions, ...stageContracts[stage].preconditions],
      stopRules: [...commonStops, ...stageContracts[stage].stopRules],
      requiredChecks: stage === 'change' ? structuredClone([...checks]) : [],
      contextIds: [],
      ruleIds: [],
      adrPaths: [],
      decisionIds: [],
    })),
    handoffs: [],
  }
}

/** The controller records actual available artifacts and executed checks, never a model's claimed workflow trace. */
export interface WorkflowObservation {
  stepId: string
  inputs: readonly string[]
  outputs: readonly string[]
  checks: readonly CheckResult[]
  /** The values the step received and produced, by the digests the trusted runner computed; absent in older records. */
  inputArtifacts?: readonly ArtifactBinding[]
  outputArtifacts?: readonly ArtifactBinding[]
  /** The digest of the source tree the step's checks ran on. */
  sourceDigest?: string
}

export interface ArtifactBinding {
  id: string
  digest: string
}
