import { z } from 'zod'
import { type Entity, type ScenarioVerificationKind } from './model.js'

/**
 * The label Milo puts on a ticket whose current content passed its review. It is what a person sees and filters
 * by, and with the ticket review section it is what a lost review record is recovered from; it never decides alone.
 */
export const TICKET_REVIEW_LABEL = 'milo-ticket-reviewed'

/** What a ticket must state, intent and goal, and what the review may supplement from them, KPI and tension metric. */
export type TicketReviewItemKey = 'intent' | 'goal' | 'kpi' | 'tension'
/** The items only the requester can give: a review never invents them, and a ticket without them does not pass. */
export type TicketReviewRequiredItem = 'intent' | 'goal'
/**
 * One item of a review: what the ticket states (`ticket`), or what the review supplemented from the stated intent
 * and goal (`supplemented`). The intent and goal are only ever the ticket's own.
 */
export interface TicketReviewItem {
  text: string
  source: 'ticket' | 'supplemented'
}
export type TicketReviewItems = Record<TicketReviewItemKey, TicketReviewItem | null>
/**
 * One required scenario of a review: a success condition of the ticket with its pre-merge check method, as the
 * analysis that reviewed the ticket accepted it. `source` says whether the ticket states it or the review
 * supplemented it from the intent and goal.
 */
export interface TicketReviewScenario {
  id: string
  criterion: string
  input: string
  expectedOutcome: string
  behavior: 'changed' | 'preserved' | null
  source: 'request' | 'supplemented'
  /** The pre-merge check method, and whether the ticket states it or the review supplemented it. */
  verification: { source: 'request' | 'supplemented'; kind: ScenarioVerificationKind; detail: string }
}
export type TicketReviewStatus = 'passed' | 'failed'

/**
 * The review of one ticket content: one record per logical request and content digest, so the same content is
 * reviewed once whichever input revision carries it. A record is written with its verdict, and its verdict,
 * items and scenarios never change; changed content is another record. Two things are added later: Milo's
 * confirmation of its label on a pass, and the withdrawal once a person took that label off. Only a withdrawn
 * record is written again, by the review that withdrawal started.
 */
export interface TicketReview extends Entity {
  logicalKey: string
  connectionId: string
  objectId: string
  /** The digest of the reviewed content: the ticket's title and its body without Milo's ticket review section. */
  digest: string
  status: TicketReviewStatus
  items: TicketReviewItems
  /** The success conditions with their check methods; plan, build and evaluation work from these. */
  scenarios: TicketReviewScenario[]
  /** The required items the ticket does not state, in item order; empty for a pass. */
  missing: TicketReviewRequiredItem[]
  /** What the requester has to answer by editing the ticket; empty for a pass. */
  questions: string[]
  /**
   * Where the verdict came from: the analysis that reviewed the content, or the ticket's own review section,
   * once Milo had no record of it.
   */
  basis: 'analysis' | 'ticket'
  /** The analysis run that reviewed the content; null when the verdict was recovered from the ticket. */
  runId: string | null
  /**
   * When Milo confirmed its ticket review label on the ticket for this pass: its label write succeeded, or the
   * label was on the ticket the pass was recovered from. Only a confirmed label gates the ticket — edits while
   * it is on are recorded but not used, and its absence on a later read is a person taking it off. A refused or
   * unclear write confirms nothing and is written again.
   */
  labelConfirmedAt?: number | null
  /**
   * When a person took the confirmed label off: the verdict no longer stands for the content, which is reviewed
   * again even when it is unchanged. A withdrawn record counts as no record.
   */
  withdrawnAt?: number | null
}

/**
 * What the analysis of a ticket request reports for its review. Intent and goal are present only when the ticket
 * states them; KPI and tension metric come from the ticket, are supplemented from the intent and goal, or are
 * none. The control service decides the verdict from this, never the model.
 */
const statedOutput = z.object({ present: z.boolean(), text: z.string().max(4000) }).strict()
const derivedOutput = z
  .object({ source: z.enum(['ticket', 'supplemented', 'none']), text: z.string().max(4000) })
  .strict()
export const ticketReviewOutputSchema = z
  .object({ intent: statedOutput, goal: statedOutput, kpi: derivedOutput, tension: derivedOutput })
  .strict()
export type TicketReviewOutput = z.infer<typeof ticketReviewOutputSchema>
/**
 * What a ticket review section says, read back only to recover a review whose record Milo lost: the verdict, the
 * seal and the machine-readable record of its items and scenarios, null when the section carries none. The seal
 * binds the reviewed content's digest, the verdict, that record and the ticket under the installation's own key,
 * so only a section Milo wrote for this very content, verdict, record and ticket is taken back.
 */
export interface TicketReviewSection {
  status: TicketReviewStatus
  seal: string
  payload: string | null
}

const reviewText = z.string().max(100_000)
const itemSchema = z.object({ text: reviewText.min(1), source: z.enum(['ticket', 'supplemented']) }).strict()
/** A review's items and one of its scenarios as Milo carries them: in a section's record and in a fixed review. */
export const ticketReviewItemsSchema = z
  .object({
    intent: itemSchema.nullable(),
    goal: itemSchema.nullable(),
    kpi: itemSchema.nullable(),
    tension: itemSchema.nullable(),
  })
  .strict() satisfies z.ZodType<TicketReviewItems>
export const ticketReviewScenarioSchema = z
  .object({
    id: z.string().min(1).max(200),
    criterion: reviewText,
    input: reviewText,
    expectedOutcome: reviewText,
    behavior: z.enum(['changed', 'preserved']).nullable(),
    source: z.enum(['request', 'supplemented']),
    verification: z
      .object({
        source: z.enum(['request', 'supplemented']),
        kind: z.enum(['registered_check', 'new_test', 'required_ci', 'not_checkable']),
        detail: reviewText,
      })
      .strict(),
  })
  .strict() satisfies z.ZodType<TicketReviewScenario>
