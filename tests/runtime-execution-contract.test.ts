import { createHash } from 'node:crypto'
import { readFileSync } from 'node:fs'
import { describe, expect, it } from 'vitest'
import { defaultWorkflow, type WorkInput, type WorkResult } from '@milo/core'
import { RUNTIME_CODEX_VERSION, runtimeInputSchema, runtimeWorkResultSchema } from '@milo/runner'
import { toolsLock } from '../scripts/tools-lock.mjs'

const digest = (value: string) => createHash('sha256').update(value).digest('hex')
const checks = [{ name: 'tests', command: ['pnpm', 'test'] }]

function work(): WorkInput {
  const entity = { id: 'contract-work', projectId: 'project', revision: 2, createdAt: 1, updatedAt: 2 }
  return {
    run: {
      ...entity,
      kind: 'change',
      requestId: null,
      logicalKey: 'contract',
      actorId: 'actor',
      originalActorId: 'actor',
      resumedBy: [],
      status: 'running',
      stage: 'change',
      reason: null,
      sourceSha: 'a'.repeat(40),
      baselineId: 'baseline',
      ontologyId: null,
      profile: {
        ...entity,
        id: 'profile',
        name: 'Adopted definition',
        checks,
        requiredCi: [],
        limits: { activeMs: 60_000, rounds: 3 },
        stages: ['change'],
        harnessInstructions: 'Rendered prompt template.',
        extensions: [],
        compatible: true,
        validated: true,
        parentId: null,
        workflow: defaultWorkflow(['change'], checks),
        source: { path: 'MILO.md', commit: 'b'.repeat(40), digest: digest('definition') },
        factory: {
          agent: { maxTurns: 12 },
          hooks: { afterCreate: 'pnpm install --frozen-lockfile', beforeRemove: 'true', timeoutMs: 120_000 },
          preview: { command: ['pnpm', 'preview'], port: 4173, routes: ['/'] },
        },
      },
      decisionIds: [],
      decisionRevisions: [],
      basis: 'fixture',
      activeMs: 1_000,
      rounds: 2,
      activeSince: 1,
      cancelRequested: false,
      predecessorId: null,
      changes: [],
      checks: [],
      attempts: [],
      model: 'fixture-model',
      toolVersion: RUNTIME_CODEX_VERSION,
      usage: { inputTokens: 120, outputTokens: 30, totalTokens: 150, turns: 3 },
      rateLimits: {
        observedAt: 1_800_000_000_000,
        windows: [
          { name: 'codex.primary', usedPercent: 42, windowMinutes: 300, resetsAt: 1_800_000_100_000 },
        ],
      },
      retry: null,
      execution: { stallMs: 300_000, readTimeoutMs: 5_000, maxTurns: 12 },
      screens: [{ screenId: 'screen-1', route: '/', side: 'candidate', status: 'captured', reason: null }],
      resultId: null,
    },
    remainingMs: 60_000,
    project: {
      ...entity,
      id: 'project',
      name: 'Contract',
      status: 'active',
      profileId: 'profile',
      baselineId: 'baseline',
      ontologyEnabled: false,
      authorityEpoch: 1,
    },
    snapshot: { sha: 'a'.repeat(40), complete: true, files: [] },
    request: { title: 'Change', body: 'Change it.' },
    decisions: [],
    ontology: null,
    previousFailure: null,
  }
}

const result: WorkResult = {
  candidate: { kind: 'change', changes: [], checks: [], summary: 'Done.', scopeChanged: false },
  model: 'fixture-model',
  toolVersion: RUNTIME_CODEX_VERSION,
  usage: { inputTokens: 40, outputTokens: 9, totalTokens: 49, turns: 2 },
  rateLimits: {
    observedAt: 1,
    windows: [{ name: 'codex.primary', usedPercent: 10, windowMinutes: null, resetsAt: null }],
  },
  hooks: [
    { hook: 'afterCreate', status: 'passed', durationMs: 1_200, output: 'installed\n' },
    { hook: 'beforeRun', status: 'timed_out', durationMs: 60_000, output: '' },
  ],
}

describe('runtime execution contract', () => {
  it('carries the pinned execution settings, factory hooks and the observed totals to the Code Runtime', () => {
    const input = { kind: 'perform' as const, work: work() }
    expect(runtimeInputSchema.parse(input)).toEqual(input)
    // Work dispatched before these fields existed keeps parsing.
    const historical = work()
    delete historical.run.execution
    delete historical.run.rateLimits
    delete historical.run.profile.factory
    historical.run.usage = { inputTokens: 1, outputTokens: 2 }
    expect(runtimeInputSchema.safeParse({ kind: 'perform', work: historical }).success).toBe(true)
    // A stall time of 0 is how a definition turns quiet-time stall judgement off.
    const unjudged = work()
    unjudged.run.execution!.stallMs = 0
    expect(runtimeInputSchema.safeParse({ kind: 'perform', work: unjudged }).success).toBe(true)
  })

  it.each([
    ['too many turns', (input: WorkInput) => (input.run.execution!.maxTurns = 51)],
    ['no turn', (input: WorkInput) => (input.run.execution!.maxTurns = 0)],
    ['a stall time below a minute', (input: WorkInput) => (input.run.execution!.stallMs = 59_999)],
    ['a negative stall time', (input: WorkInput) => (input.run.execution!.stallMs = -1)],
    ['a stall time above 30 minutes', (input: WorkInput) => (input.run.execution!.stallMs = 1_800_001)],
    ['a response wait above a minute', (input: WorkInput) => (input.run.execution!.readTimeoutMs = 60_001)],
    [
      'an unknown execution field',
      (input: WorkInput) => Object.assign(input.run.execution!, { sandbox: 'off' }),
    ],
    [
      'a hook time above ten minutes',
      (input: WorkInput) => (input.run.profile.factory!.hooks!.timeoutMs = 600_001),
    ],
    [
      'an unknown hook',
      (input: WorkInput) => Object.assign(input.run.profile.factory!.hooks!, { onError: 'curl' }),
    ],
    ['a negative token total', (input: WorkInput) => (input.run.usage!.totalTokens = -1)],
    ['a fractional turn count', (input: WorkInput) => (input.run.usage!.turns = 1.5)],
    [
      'a usage above 100 percent',
      (input: WorkInput) => (input.run.rateLimits!.windows[0]!.usedPercent = 101),
    ],
  ])('rejects %s in the input', (_name, mutate) => {
    const input = work()
    mutate(input)
    expect(runtimeInputSchema.safeParse({ kind: 'perform', work: input }).success).toBe(false)
  })

  it('returns usage totals, turns, rate limits and bounded hook evidence, and nothing more', () => {
    expect(runtimeWorkResultSchema.parse(result)).toEqual(result)
    for (const invalid of [
      { ...result, hooks: [{ ...result.hooks![0]!, output: 'x'.repeat(8 * 1024 + 1) }] },
      { ...result, hooks: [...result.hooks!, ...result.hooks!, ...result.hooks!] },
      { ...result, hooks: [{ ...result.hooks![0]!, hook: 'onError' }] },
      { ...result, hooks: [{ ...result.hooks![0]!, status: 'skipped' }] },
      { ...result, hooks: [{ ...result.hooks![0]!, env: { AWS_SECRET_ACCESS_KEY: 'x' } }] },
      { ...result, usage: { ...result.usage!, turns: -1 } },
      { ...result, usage: { ...result.usage!, reasoningTokens: 3 } },
      {
        ...result,
        rateLimits: { observedAt: 1, windows: [{ name: '', usedPercent: 1, windowMinutes: 1, resetsAt: 1 }] },
      },
      {
        ...result,
        rateLimits: {
          observedAt: 1,
          windows: Array.from({ length: 17 }, (_, index) => ({
            name: `w${index}`,
            usedPercent: 1,
            windowMinutes: 1,
            resetsAt: 1,
          })),
        },
      },
    ])
      expect(runtimeWorkResultSchema.safeParse(invalid).success).toBe(false)
  })

  it('pins one Codex and one writer-tools release across the runtime image, the runner contract and the server', () => {
    // The image installs the CLI and the locked tools, the runner reports them and the runtime admits them; a
    // partial upgrade would build an image whose readiness probe every runtime refuses.
    const read = (path: string) => readFileSync(new URL(`../${path}`, import.meta.url), 'utf8')
    const image = /@openai\/codex\/-\/codex-(\d+\.\d+\.\d+)-linux-arm64\.tgz/.exec(
      read('packages/runner/AgentCore.Dockerfile')
    )?.[1]
    const limits = read('server/crates/cruntime/src/limits.rs')
    expect(`codex-cli ${image}`).toBe(RUNTIME_CODEX_VERSION)
    expect(/^pub const CODEX_VERSION: &str = "([^"]+)";$/m.exec(limits)?.[1]).toBe(RUNTIME_CODEX_VERSION)
    expect(/^pub const TOOL_VERSION: &str = "([^"]+)";$/m.exec(limits)?.[1]).toBe(toolsLock().version)
  })
})
