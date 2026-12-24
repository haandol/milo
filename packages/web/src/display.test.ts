import { describe, expect, it } from 'vitest'
import type { Run } from '@milo/core'
import { formatUsd, requestCost } from './display.js'

/** A run of the request with only what the request's cost reads. */
function run(fields: Partial<Run>): Run {
  return {
    requestId: 'request-1',
    status: 'completed',
    activeMs: 0,
    usage: null,
    ...fields,
  } as Run
}

const prices = { inputPerMillion: 2, cachedInputPerMillion: 0.5, outputPerMillion: 8, runtimePerHour: 0.36 }

describe('a request cost', () => {
  it('adds up the amounts its runs ended with, their tokens and active time', () => {
    const cost = requestCost(
      [
        run({
          usage: { inputTokens: 100, outputTokens: 10, cachedInputTokens: 40 },
          activeMs: 60_000,
          costEstimate: { usd: 0.25, prices, at: 1 },
        }),
        run({
          usage: { inputTokens: 50, outputTokens: 5 },
          activeMs: 30_000,
          costEstimate: { usd: 0.5, prices, at: 2 },
        }),
        run({ requestId: 'request-2', costEstimate: { usd: 9, prices, at: 3 } }),
      ],
      'request-1'
    )
    expect(cost).toEqual({
      usd: 0.75,
      unpriced: 0,
      inputTokens: 150,
      cachedInputTokens: 40,
      outputTokens: 15,
      activeMs: 90_000,
      runs: 2,
    })
    expect(formatUsd(cost.usd!)).toBe('$0.7500')
  })

  it('counts the ended runs that had no price and leaves running ones out of the amount', () => {
    const cost = requestCost(
      [
        run({ status: 'cancelled', usage: { inputTokens: 1, outputTokens: 1 } }),
        run({ status: 'running', activeMs: 5 }),
      ],
      'request-1'
    )
    expect(cost.usd).toBeNull()
    expect(cost.unpriced).toBe(1)
    expect(cost.runs).toBe(2)
    const mixed = requestCost(
      [run({ costEstimate: { usd: 0.1, prices, at: 1 } }), run({ status: 'failed' })],
      'request-1'
    )
    expect([mixed.usd, mixed.unpriced]).toEqual([0.1, 1])
  })
})
