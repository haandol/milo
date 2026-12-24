import { z } from 'zod'
import type { DiffFile, Evidence, Importance, VerificationStrength } from './model.js'
import { evidenceSchema, idSchema, pathSchema, textSchema } from './schemas.js'

/**
 * A review tier is the amount of human review a Milo pull request needs before it is merged: `low` merges
 * without a human approval, `medium` needs one reviewer and `high` two. A tier is never itself an approval.
 */
export type ReviewTier = 'low' | 'medium' | 'high'
/** One perspective's judgment; `unknown` means no evidence-backed judgment exists and always reads as high. */
export type PerspectiveTier = ReviewTier | 'unknown'
export const REVIEW_PERSPECTIVES = ['business', 'complexity', 'novelty', 'verification'] as const
/** Business importance, complexity, difference from existing code and verification evidence. */
export type ReviewPerspective = (typeof REVIEW_PERSPECTIVES)[number]
/**
 * Categories that make a pull request high whatever any rubric or perspective says: permissions,
 * authentication and secrets; execution instructions and harness; CI and check configuration; automation
 * policies and tier rubrics; decision contracts; infrastructure and deployment; storage migrations.
 */
export const FIXED_CATEGORIES = [
  'permissions',
  'instructions',
  'ci',
  'policy',
  'contracts',
  'infrastructure',
  'storage',
] as const
export type FixedCategory = (typeof FIXED_CATEGORIES)[number]

export interface TierBound {
  maxLines: number
  maxFiles: number
  /** Distinct business boundaries the change touches. */
  maxContexts: number
}
/**
 * A category of repetitive change that may merge without a human approval. Every condition must hold;
 * a rubric without any fast lane never judges a pull request low.
 */
export interface FastLane {
  name: string
  maxLines: number
  maxFiles: number
  allowedPaths: string[]
  excludedPaths: string[]
  purpose: string
  maxImportance: 'low'
  requiresOntology: boolean
  /** The kind of change the lane covers; only a matching change can be new-code `low`. */
  changeType: string
  /**
   * The impact a change in the lane may have, as the review reports it; any other effect keeps the change
   * out of the lane. State, concurrency and storage changes are never allowed, whatever a lane states.
   */
  allowedEffects: LaneEffect[]
}
/** Effects a fast lane may allow; state, concurrency and storage changes never merge without a person. */
export const LANE_EFFECTS = ['documentation', 'interface', 'runtime'] as const
export type LaneEffect = (typeof LANE_EFFECTS)[number]
/**
 * The active criteria an administrator validated. Rubrics may add escalations but never relax the fixed
 * categories, the weakening rule or the human floor, so none of those appear here as options.
 */
export interface TierRubric {
  business: { coreContexts: string[]; coreRules: string[] }
  complexity: { low: TierBound; medium: TierBound }
  /** Repository locations per fixed category; an empty list states explicitly that none exists. */
  fixedPaths: Record<FixedCategory, string[]>
  extraHigh: { name: string; paths: string[] }[]
  fastLanes: FastLane[]
}
/** The review task revision a judgment or a rubric validation used. */
export interface ReviewRevision {
  profileId: string
  profileRevision: number
  model: string
}

const boundSchema = z
  .object({
    maxLines: z.number().int().nonnegative().finite(),
    maxFiles: z.number().int().nonnegative().finite(),
    maxContexts: z.number().int().nonnegative().finite(),
  })
  .strict()
const globSchema = z.string().min(1).max(1000)
export const fastLaneSchema = z
  .object({
    name: z.string().min(1).max(200),
    maxLines: z.number().int().positive().finite(),
    maxFiles: z.number().int().positive().finite(),
    allowedPaths: z.array(globSchema).min(1).max(100),
    excludedPaths: z.array(globSchema).max(100),
    purpose: z.string().min(1).max(4000),
    maxImportance: z.literal('low'),
    requiresOntology: z.boolean(),
    changeType: z.string().min(1).max(500),
    allowedEffects: z.array(z.enum(LANE_EFFECTS)).max(LANE_EFFECTS.length),
  })
  .strict() satisfies z.ZodType<FastLane>
/** A rubric names a location list for every fixed category; a missing category is an incomplete rubric. */
export const tierRubricSchema = z
  .object({
    business: z
      .object({ coreContexts: z.array(idSchema).max(200), coreRules: z.array(idSchema).max(500) })
      .strict(),
    complexity: z.object({ low: boundSchema, medium: boundSchema }).strict(),
    fixedPaths: z
      .object(
        Object.fromEntries(FIXED_CATEGORIES.map((category) => [category, z.array(globSchema).max(100)])) as {
          [K in FixedCategory]: z.ZodArray<typeof globSchema>
        }
      )
      .strict(),
    extraHigh: z
      .array(
        z.object({ name: z.string().min(1).max(200), paths: z.array(globSchema).min(1).max(100) }).strict()
      )
      .max(50),
    fastLanes: z.array(fastLaneSchema).max(20),
  })
  .strict() satisfies z.ZodType<TierRubric>

/** The review task's judgment of one perspective with the locations and reasons it rests on. */
export interface PerspectiveReview {
  perspective: ReviewPerspective
  tier: PerspectiveTier
  reasons: string[]
  evidence: Evidence[]
}
/** A location at the fixed base commit that the review says the change follows. */
export interface SimilarLocation {
  path: string
  startLine: number
  endLine: number
  reason: string
}
/**
 * A suspected defect that needs fixing; it keeps the pull request above low and is shown to reviewers, unless the
 * control service confirms the review's claim that it is pre-existing: already at the fixed base commit, and not
 * added, worsened or newly reached by the change. A confirmed pre-existing defect changes no tier; it is shown
 * apart and becomes discovered work. `title` and `preExisting` are absent on defects recorded before they existed,
 * which count as the change's own.
 */
export interface ReviewDefect {
  summary: string
  path: string | null
  evidence: Evidence[]
  title?: string
  preExisting?: boolean
}
export type ReviewEffect = 'state' | 'concurrency' | 'storage' | 'interface' | 'documentation' | 'runtime'
/**
 * The review task's candidate output. It is evidence for the conditions of the active rubric only: it cannot
 * change a rubric, a fixed category, a required approval count or a floor, and it never approves a merge.
 */
export interface PullReview {
  perspectives: PerspectiveReview[]
  similar: SimilarLocation[]
  fixedCategories: { category: FixedCategory; reason: string; evidence: Evidence[] }[]
  newStructure: boolean | null
  newIntegration: boolean | null
  /**
   * Whether the change adds an external dependency in any form, also one no registered declaration format
   * records; true makes the novelty perspective high whatever the control service's facts say.
   */
  newDependency: boolean | null
  weakening: { weakens: boolean | null; reasons: string[]; evidence: Evidence[] }
  defects: ReviewDefect[]
  importance: Importance
  importanceEvidence: Evidence[]
  effects: ReviewEffect[]
  fastLane: {
    name: string
    purposeMatches: boolean | null
    changeTypeMatches: boolean | null
    reason: string
  } | null
  uncertainties: string[]
}
const reasonSchema = z.string().min(1).max(4000)
/** Strict review output: unknown fields, other tiers or authority-bearing extras are rejected, not coerced. */
export const pullReviewSchema = z
  .object({
    perspectives: z
      .array(
        z
          .object({
            perspective: z.enum(REVIEW_PERSPECTIVES),
            tier: z.enum(['low', 'medium', 'high', 'unknown']),
            reasons: z.array(reasonSchema).max(20),
            evidence: z.array(evidenceSchema).max(50),
          })
          .strict()
      )
      .max(8),
    similar: z
      .array(
        z
          .object({
            path: pathSchema,
            startLine: z.number().int().positive(),
            endLine: z.number().int().positive(),
            reason: reasonSchema,
          })
          .strict()
      )
      .max(20),
    fixedCategories: z
      .array(
        z
          .object({
            category: z.enum(FIXED_CATEGORIES),
            reason: reasonSchema,
            evidence: z.array(evidenceSchema).max(20),
          })
          .strict()
      )
      .max(20),
    newStructure: z.boolean().nullable(),
    newIntegration: z.boolean().nullable(),
    newDependency: z.boolean().nullable(),
    weakening: z
      .object({
        weakens: z.boolean().nullable(),
        reasons: z.array(reasonSchema).max(20),
        evidence: z.array(evidenceSchema).max(20),
      })
      .strict(),
    defects: z
      .array(
        z
          .object({
            summary: reasonSchema,
            path: pathSchema.nullable(),
            evidence: z.array(evidenceSchema).max(20),
            title: z.string().min(1).max(200),
            preExisting: z.boolean(),
          })
          .strict()
      )
      .max(50),
    importance: z.enum(['low', 'medium', 'high', 'unknown']),
    importanceEvidence: z.array(evidenceSchema).max(20),
    effects: z
      .array(z.enum(['state', 'concurrency', 'storage', 'interface', 'documentation', 'runtime']))
      .max(6),
    fastLane: z
      .object({
        name: z.string().min(1).max(200),
        purposeMatches: z.boolean().nullable(),
        changeTypeMatches: z.boolean().nullable(),
        reason: reasonSchema,
      })
      .strict()
      .nullable(),
    uncertainties: z.array(textSchema).max(50),
  })
  .strict() satisfies z.ZodType<PullReview>

/**
 * What the control service established itself from the actual diff, the fixed base and head, the adopted
 * model or decision mapping and the request's run. Nothing here comes from a review claim except the
 * verification result of locations the review cited.
 */
export interface TierFacts {
  /** The actual diff was read completely; otherwise every diff-based perspective stays unknown. */
  complete: boolean
  /**
   * Why the control service could not read the base or head snapshot. The diff is then incomplete, every
   * diff-based perspective stays unknown with this reason, and the next pass judges the same state again.
   */
  unread?: string
  /** Actual added plus deleted lines. */
  lines: number
  files: number
  paths: string[]
  /** Renamed, binary, generated or unreadable files, kept as separate characteristics instead of 0 lines. */
  special: { path: string; kind: DiffFile['kind'] }[]
  /**
   * The test files the change adds that the base commit lacks, check configuration excluded, with their lines.
   * A build that changes code must add one, so a fast lane's allowed paths and size and the complexity bounds
   * do not count them; a lane's excluded paths and the fixed categories still do.
   */
  addedTests?: { paths: string[]; lines: number }
  fixed: { category: FixedCategory; paths: string[] }[]
  extraHigh: { name: string; paths: string[] }[]
  /**
   * External dependencies added to a manifest; `unknown` names the declaration files that could not be
   * compared and the code files that bring in external code without one.
   */
  dependencies: { added: string[]; unknown: string[] }
  /** Package or service units the change creates that the base commit does not have. */
  newPaths: string[]
  boundaries: {
    contexts: string[]
    rules: string[]
    /** Changed files no adopted-model or decision evidence maps to a business boundary. */
    unmapped: string[]
    /** Highest importance of the touched elements; unknown when any touched element states none. */
    importance: Importance
    /**
     * The adopted meaning is unconfirmed, for example while the model waits for its re-evaluation. The
     * importance then stays unknown: no review claim can establish it.
     */
    unconfirmed?: boolean
    source: 'ontology' | 'source' | null
  }
  /**
   * The review's similar-implementation citations. Each package or service unit the change touches needs a
   * citation that lies in that same unit at the base; a file outside every package is a unit by each business
   * boundary it maps to, or by itself when it maps to none, and needs a citation of that boundary. `units`
   * holds each unit's outcome: a verified citation, only citations the control service could not read
   * (`unchecked`), none, or a changed file whose unit the control service could not determine
   * (`undetermined`, named by its path), which no citation verifies.
   */
  similar: {
    verified: SimilarLocation[]
    rejected: { path: string; reason: string }[]
    /** Citations of files the base holds unreadably, or that a base read incompletely may hold. */
    unchecked: { path: string; reason: string }[]
    units: { unit: string; status: 'verified' | 'unchecked' | 'missing' | 'undetermined' }[]
  }
  /**
   * Changed behaviors from the approved request revision and whether this exact change has their results.
   * `unexecuted` names scenarios the evaluation accepted without executed probe evidence. `assumed`
   * marks a rubric validation case, which carries no request scenarios: its changed behavior is judged as
   * having executed evidence, so the fast lanes and the other perspectives are what the validation judges.
   * Live judgments never assume it.
   */
  behaviors: { scenarioIds: string[]; covered: boolean; unexecuted?: string[]; assumed?: boolean }
  /**
   * The project's verification strength when the control service judged: whether the active registered checks
   * hold a static check and a test. It is shown with the verification perspective; once a check declares a kind, a
   * missing static check or test keeps that perspective above low. Absent on facts recorded before it existed.
   */
  verificationStrength?: VerificationStrength
  /**
   * The positions, in the review's `defects`, of the pre-existing defects the control service confirmed: each
   * has a quote, and every quote is in the head's file and in the base commit's file of the same path. A
   * pre-existing claim it could not confirm stays the change's own defect. Absent when none is confirmed and on
   * facts recorded before it existed.
   */
  preExistingDefects?: number[]
  weakening: {
    /** Test files the change deletes or moves out of the test paths: presumed weakening. */
    deletedTests: string[]
    /** Test files whose assertion lines decreased: deterministic weakening no review clears. */
    removedAssertions: string[]
    /**
     * Test files with any deleted or rewritten line, whatever its assertion syntax, and no net decrease of
     * the assertion lines Milo recognises, or whose diff could not be read: presumed weakening until a review
     * clears it with matched evidence.
     */
    changedAssertions?: string[]
    removedChecks: string[]
    /**
     * Every location the review cites as evidence that the change does not weaken is at the fixed base or
     * head with the same digest and quote. Only matched evidence clears the weakening presumption.
     */
    evidenceMatched?: boolean
    /**
     * CI definitions, check scripts and tests that a CI repair round of the pull request changed and the
     * diff still changes. A repair has every reason to remove what fails, so no review clears these.
     */
    repairedChecks?: string[]
  }
  /** The adopted model confirms every touched element for the current base. */
  ontologyReady: boolean
}
/** A human raise. It stays the minimum tier while the pull request is open, across re-reviews and heads. */
export interface TierFloor {
  tier: ReviewTier
  actorId: string
  at: number
}
/** The active rubric revision used for a judgment; null when the project has no active rubric. */
export interface ActiveRubric {
  id: string
  revision: number
  rubric: TierRubric
  /** The review revision the rubric was validated with; a different one cannot judge low. */
  validatedReview: ReviewRevision | null
}
export interface TierInput {
  rubric: ActiveRubric | null
  review: ReviewRevision | null
  facts: TierFacts
  /** Validated review output; null when the review produced none. */
  assessment: PullReview | null
  floor: TierFloor | null
  /** Why the review or the re-check could not start or finish (exhausted, cancelled, stopped). */
  stopped: string | null
}
export interface PerspectiveResult {
  tier: PerspectiveTier
  reasons: string[]
  /** Conditions of the active rubric and the actual values they were compared with. */
  conditions: string[]
  evidence: Evidence[]
}
export interface TierJudgment {
  status: 'judged' | 'stopped'
  /** The synthesized tier before a human floor. */
  judged: ReviewTier
  /** The tier in force: the judged tier raised to the human floor. */
  tier: ReviewTier
  requiredApprovals: 0 | 1 | 2
  perspectives: Record<ReviewPerspective, PerspectiveResult>
  fixed: { category: FixedCategory; paths: string[]; reasons: string[] }[]
  extraHigh: { name: string; paths: string[] }[]
  /** A weakening change is high and never merged by Milo; a person merges it manually. */
  weakening: { weakens: boolean; reasons: string[] }
  defects: ReviewDefect[]
  /** The fast lane whose every condition holds, when the pull request is low. */
  fastLane: string | null
  /** High only because a perspective is unknown. */
  unknownOnly: boolean
  floor: TierFloor | null
  reasons: string[]
  rubric: { id: string; revision: number } | null
  review: ReviewRevision | null
  /**
   * The facts' verification strength, shown to reviewers with why it kept the verification perspective above low,
   * if it did. Absent when the facts have none.
   */
  verificationStrength?: VerificationStrength
  /**
   * The review's pre-existing defects whose every quote the control service found in the head's file and in the
   * base commit's file of the same path. They change no tier, are shown apart from `defects` and become
   * discovered work. Absent when there are none.
   */
  preExistingDefects?: ReviewDefect[]
}

/**
 * The low and medium conditions of the three perspectives a rubric never changes, as `judgeTier` applies
 * them; the activation screen shows them beside the rubric's own complexity bounds.
 */
export const FIXED_PERSPECTIVE_CONDITIONS: Readonly<
  Record<Exclude<ReviewPerspective, 'complexity'>, { name: string; low: string; medium: string }>
> = Object.freeze({
  business: {
    name: '업무 중요도',
    low: '바뀐 파일이 닿는 업무 요소의 채택 모델 중요도가 모두 low (모델이 중요도를 말하지 않으면 근거가 있는 리뷰 중요도)',
    medium:
      '그 중요도가 medium. 기준이 핵심으로 지정한 업무 경계·규칙에 닿으면 high, 업무 경계 근거가 없는 파일이 있으면 미확인',
  },
  novelty: {
    name: '기존 코드와의 차이',
    low: '바로 머지 범주의 허용·제외 경로와 행·파일 수를 실제 차이가 만족하고, 리뷰가 그 범주의 변경 유형과 일치함을 근거와 함께 확인',
    medium:
      '코드를 바꾼 패키지·서비스 단위마다 기준 커밋의 그 단위 안에서 제어 서비스가 확인한 유사 구현을 따름(패키지·서비스 밖 파일은 같은 업무 경계 안의 위치). 새 외부 의존성·새 패키지 경로가 있거나 확인된 유사 구현이 없는 단위가 하나라도 있으면 high',
  },
  verification: {
    name: '검증 근거',
    low: '바뀐 동작의 필수 업무 시나리오가 같은 변경에서 실행 근거로 충족됨',
    medium: '시나리오 결과가 같은 변경에 없거나, 실행 근거 없이 받아들인 시나리오가 있음',
  },
})
