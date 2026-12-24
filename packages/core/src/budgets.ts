import { invariant } from './errors.js'
import type { Limits, Run } from './model.js'
import { DEFAULT_TOKEN_LIMIT } from './schemas.js'

/**
 * The allowance a run draws on: its own, or for a run that records none, the one its request shares across
 * phases and retries, or else the one of its project, kind and source version. The console reads it by the Go
 * server's rule (server/internal/domain/budget).
 */
export function runBudget(run: Run): NonNullable<Run['budget']> {
  return (
    run.budget ?? {
      id: run.requestId ? `request:${run.requestId}` : `source:${run.projectId}:${run.kind}:${run.sourceSha}`,
      limits: run.profile.limits,
    }
  )
}

/** Sum actual contributions, including live time. Missing usage never becomes a fresh allowance. */
export function budgetUsage(runs: Run[], run: Run, now: number): { activeMs: number; rounds: number } {
  const budget = runBudget(run)
  let activeMs = 0,
    rounds = 0
  for (const member of runs) {
    if (member.projectId !== run.projectId || runBudget(member).id !== budget.id) continue
    invariant(
      Number.isFinite(member.activeMs) &&
        member.activeMs >= 0 &&
        Number.isInteger(member.rounds) &&
        member.rounds >= 0 &&
        (member.activeSince === null || Number.isFinite(member.activeSince)),
      'budget_exhausted'
    )
    activeMs += member.activeMs + (member.activeSince === null ? 0 : Math.max(0, now - member.activeSince))
    rounds += member.rounds
  }
  return { activeMs, rounds }
}

/** The total tokens limits allow: their own token limit, or the product default. */
export const tokenLimit = (limits: Limits) => limits.tokens ?? DEFAULT_TOKEN_LIMIT

/**
 * The total tokens the runs sharing a run's allowance recorded, as the Go server counts them: each run's reported
 * total, or its input and output; null when a run produced a model result whose usage is not on record, which never
 * counts as none.
 */
export function budgetTokens(runs: Run[], run: Run): number | null {
  const budget = runBudget(run)
  let tokens = 0
  for (const member of runs) {
    if (member.projectId !== run.projectId || runBudget(member).id !== budget.id) continue
    if (member.usage === null) {
      if (member.model !== null || member.toolVersion !== null) return null
      continue
    }
    tokens += member.usage.totalTokens ?? member.usage.inputTokens + member.usage.outputTokens
  }
  return tokens
}
