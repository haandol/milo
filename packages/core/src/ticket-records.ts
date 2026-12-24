import { z } from 'zod'
import type { TicketSnapshot, TicketStage, TicketStatus } from './model.js'
import { incomingEventSchema } from './schemas.js'

const NAME_MAX = 200
const LABELS_MAX = 100

/**
 * Ticket metadata an event or a refresh carries: provider input, bounded and never authority. Labels arrive
 * as the provider spells them; the intake normalizes them before they are stored.
 */
export const ticketMetadataSchema = z
  .object({
    identifier: z.string().min(1).max(NAME_MAX).nullable(),
    state: z.string().min(1).max(NAME_MAX).nullable(),
    labels: z.array(z.string().max(NAME_MAX)).max(LABELS_MAX),
    priority: z.number().int().min(-1_000_000).max(1_000_000).nullable(),
    createdAt: z.number().finite().nonnegative().nullable(),
  })
  .strict() satisfies z.ZodType<Omit<TicketSnapshot, 'observedAt'>>

/** A normalized incoming event with the optional ticket metadata of ticket providers. */
export const ticketEventSchema = incomingEventSchema.extend({ ticket: ticketMetadataSchema.optional() })

/**
 * The ticket status record with what reconciliation needs to tell Milo's own transitions from a person's:
 * the provider state Milo's last confirmed transition wrote, and a transition being sent right now.
 */
export type TicketStatusRecord = TicketStatus & {
  writtenState?: string | null
  /**
   * Recorded before a stage's first attempt is sent; a retry keeps its time. `targets` are the provider states
   * the attempts were sent towards, as the connector named each right before sending. Cleared by a confirmed
   * write of that stage or by a refusal of a first attempt; a write without a stage leaves it. A refresh waits
   * for it a bounded while from its time.
   */
  writing?: { stage: TicketStage; at: number; targets?: string[] } | null
  /**
   * The write-back that holds the ticket while it writes it, taken by a conditional write before anything is sent
   * and cleared when that write records its outcome: one writer per ticket at a time, across processes.
   */
  writer?: { id: string; at: number } | null
}
