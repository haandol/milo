import { z } from 'zod'
import type { Entity } from './model.js'

/**
 * When a project's pattern review runs on its own: every day, week or month at a local time in an IANA time
 * zone. It is the `schedule` of the project's active factory loop definition; a project has none until an
 * administrator activates a definition that names one.
 */
export interface PatternSchedule {
  unit: 'day' | 'week' | 'month'
  /** Local time of day, `HH:MM`. */
  time: string
  timezone: string
  /** For `week`: 0 is Sunday, 6 is Saturday. */
  weekday?: number
  /** For `month`: 1 to 28, so every month has the day. */
  monthDay?: number
  /** When the administrator activated the definition naming it; no slot before this runs. */
  setAt: number
}

/**
 * One period of a project's pattern review, recorded whether or not a model ran. `evaluating`: the reviews of
 * the period's ended requests are running; the period ends once they all have, also while an earlier
 * improvement is still in progress. `nothing`: no request ended and no earlier finding carries over, so no
 * model was called. `collected`: requests ended or earlier findings carry over, but no cause recurred in
 * enough different requests with findings not yet reviewed; they carry over. `started`: one pattern review
 * of every recurring cause began. `waiting`: an earlier improvement was still in progress, so the period's
 * findings were collected and no pattern review started.
 */
export interface PatternPeriod extends Entity {
  /** `schedule`: a slot of the schedule. `administrator`: an administrator started it apart from the schedule. */
  trigger: 'schedule' | 'administrator'
  /** The previous period's end, or null for the first one. */
  from: number | null
  to: number
  /** Requests whose work ended within the period. */
  requestIds: string[]
  outcome: 'evaluating' | 'nothing' | 'collected' | 'started' | 'waiting'
  /** The reviews of ended requests this period ran, so every ended request is evaluated. */
  evaluated: string[]
  /** Reviews of ended requests their allowance or admission did not let run; they stay unjudged. */
  unevaluated: string[]
  /** Why each of those reviews could not run. */
  unevaluatedReasons?: Record<string, string>
  /**
   * Findings of the period's ended requests that the pattern left out, and why: a cause whose remedy is not
   * the execution method, or a finding an improvement in progress or activated already held.
   */
  excluded?: {
    reviewId: string
    findingId: string
    requestId: string
    cause: import('./causes.js').FailureCause
    reason: string
  }[]
  /** The revision of each review this period asked for; a review revised since is evaluated again. */
  evaluatedRevisions?: Record<string, number>
  /** The pattern review the period started. */
  reviewId: string | null
  /** How each activated improvement batch has done since its activation. */
  recurrences?: ImprovementRecurrence[]
  /**
   * Evaluation-inaccurate findings the period sent to the administrator's evaluation-case review, each with
   * the kept evaluation cases of its request it concerns. The administrator decides whether to archive them.
   */
  evaluationReviews?: {
    reviewId: string
    findingId: string
    requestId: string
    summary: string
    scenarioIds: string[]
    caseIds: string[]
  }[]
}

/** Measures of the requests merged within one window; null where they cannot be established. */
export interface PeriodMeasure {
  mergedRequests: number
  /** Rounds a merged request took on average. */
  roundsPerMerged: number | null
  /**
   * The share of merged requests whose required external CI passed on the first head Milo published,
   * without a Milo re-run or repair, among those where that can be established; null when none can.
   */
  ciFirstPass: number | null
  /** Merged requests whose first CI result cannot be established; they are left out of the share. */
  ciUnknown?: number
  /** The factory loop's tension pair over the same window, its own work counted into the cost. */
  tension: import('./factory.js').TensionMeasure
}

/**
 * An activated batch since its activation: for each of its points, the different requests in which that
 * point's cause was found again; the measures of the same-length windows before and after activation, the
 * one after ending when the batch's definition stopped being the active profile; and, while it still is and
 * once some point's cause recurred in at least two different requests, the profile the batch replaced as the
 * rollback an administrator may activate.
 */
export interface ImprovementRecurrence {
  evolutionId: string
  /**
   * `adopted` while the batch's definition is the active profile; `rolled_back` once the profile it
   * replaced was activated again; `superseded` once another profile was activated in its place.
   */
  state: 'adopted' | 'rolled_back' | 'superseded'
  /** When the batch's definition stopped being the active profile, which ends the window after activation. */
  deactivatedAt: number | null
  /** Each point of the batch with the different requests in which its own cause recurred. */
  points: { pointId: string; cause: import('./causes.js').FailureCause; requestIds: string[] }[]
  rollbackProfileId: string | null
  before: PeriodMeasure
  after: PeriodMeasure
}

/** The `schedule` an factory loop definition names, as its front matter writes it. */
export const patternScheduleSchema = z
  .object({
    unit: z.enum(['day', 'week', 'month']),
    time: z.string().regex(/^([01]\d|2[0-3]):[0-5]\d$/),
    timezone: z.string().min(1).max(64),
    weekday: z.number().int().min(0).max(6).optional(),
    monthDay: z.number().int().min(1).max(28).optional(),
  })
  .strict()
  .superRefine((value, context) => {
    if (!validTimeZone(value.timezone))
      context.addIssue({ code: 'custom', path: ['timezone'], message: 'Unknown time zone.' })
    if ((value.unit === 'week') !== (value.weekday !== undefined))
      context.addIssue({
        code: 'custom',
        path: ['weekday'],
        message: 'A weekly schedule names exactly its weekday.',
      })
    if ((value.unit === 'month') !== (value.monthDay !== undefined))
      context.addIssue({
        code: 'custom',
        path: ['monthDay'],
        message: 'A monthly schedule names exactly its day.',
      })
  })
  .meta({
    allOf: [
      {
        if: { properties: { unit: { const: 'week' } } },
        then: { required: ['weekday'] },
        else: { not: { required: ['weekday'] } },
      },
      {
        if: { properties: { unit: { const: 'month' } } },
        then: { required: ['monthDay'] },
        else: { not: { required: ['monthDay'] } },
      },
    ],
    'x-milo-rules': ['timeZone'],
  })

function validTimeZone(zone: string): boolean {
  try {
    new Intl.DateTimeFormat('en-US', { timeZone: zone })
    return true
  } catch {
    return false
  }
}
