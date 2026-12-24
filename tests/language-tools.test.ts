import { createHash } from 'node:crypto'
import { describe, expect, it } from 'vitest'
import { defaultWorkflow, type DevelopmentCheck, type FactorySettings, type WorkInput } from '@milo/core'
import { discardDeadlineMs, runtimeInputSchema, type RuntimeInput } from '@milo/runner'

// The runtime's installation and use of the declared tools is tested with the Go runtime
// (server/internal/runtime/languagetools, runner and sandbox); these cases hold the contract the API checks.
const digest = (value: string) => createHash('sha256').update(value).digest('hex')

const file = (path: string, content: string) => ({
  path,
  content,
  digest: digest(content),
  encoding: 'utf8' as const,
  kind: 'text' as const,
  reason: null,
  mode: '100644' as const,
})

/** A check that passes only when the declared tool `fakepy` is found on PATH and runs. */
const toolCheck: DevelopmentCheck = {
  name: 'runs with the declared tool',
  command: ['fakepy', '-e', 'process.exit(0)'],
}

function work(
  factory: FactorySettings,
  options: { checks?: DevelopmentCheck[]; files?: Record<string, string> } = {}
): WorkInput {
  const checks = options.checks ?? [toolCheck]
  const entity = { id: 'tools-work', projectId: 'project', revision: 1, createdAt: 1, updatedAt: 1 }
  const files = options.files ?? { 'answer.txt': 'before' }
  return {
    run: {
      ...entity,
      kind: 'change',
      requestId: null,
      logicalKey: 'tools',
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
        name: 'Tools',
        checks,
        requiredCi: [],
        limits: { activeMs: 60_000, rounds: 3 },
        stages: ['change'],
        harnessInstructions: '',
        extensions: [],
        compatible: true,
        validated: true,
        parentId: null,
        workflow: defaultWorkflow(['change'], checks),
        factory,
      },
      decisionIds: [],
      decisionRevisions: [],
      basis: 'fixture',
      activeMs: 0,
      rounds: 1,
      activeSince: 1,
      cancelRequested: false,
      predecessorId: null,
      changes: [],
      checks: [],
      attempts: [],
      model: null,
      toolVersion: null,
      usage: null,
      resultId: null,
      execution: { stallMs: 300_000, readTimeoutMs: 5_000, maxTurns: 1 },
    },
    remainingMs: 60_000,
    project: {
      ...entity,
      id: 'project',
      name: 'Tools',
      status: 'active',
      profileId: 'profile',
      baselineId: 'baseline',
      ontologyEnabled: false,
      authorityEpoch: 1,
    },
    snapshot: {
      sha: 'a'.repeat(40),
      complete: true,
      files: Object.entries(files).map(([path, content]) => file(path, content)),
    },
    request: { title: 'Change the answer', body: 'Write after.' },
    decisions: [],
    ontology: null,
    previousFailure: null,
  }
}

describe('declared language tools in the runner input', () => {
  it('reach the runner with the adopted profile, and a definition outside the mise registry never does', () => {
    const tools = { python: '3.13', java: 'temurin-21' }
    const parsed = runtimeInputSchema.parse({ kind: 'perform', work: work({ tools }) })
    if (parsed.kind !== 'perform') throw new Error('perform expected')
    expect(parsed.work.run.profile.factory?.tools).toEqual(tools)
    for (const refused of [{ 'asdf:python': '3.13' }, { python: 'latest' }] as Record<string, string>[])
      expect(runtimeInputSchema.safeParse({ kind: 'perform', work: work({ tools: refused }) }).success).toBe(
        false
      )
  })
})

describe('declared language tools in a head re-check', () => {
  const recheck = (tools: Record<string, string>): RuntimeInput => ({
    kind: 'check',
    snapshot: work({}).snapshot,
    checks: [toolCheck],
    tools,
    remainingMs: 60_000,
  })

  it('accepts a re-check that declares registry tools as it is', () => {
    const input = recheck({ fakepy: '3.13' })
    expect(runtimeInputSchema.parse(input)).toEqual(input)
  })

  it('refuses a re-check that declares a tool outside the mise registry', () => {
    expect(runtimeInputSchema.safeParse(recheck({ 'asdf:python': '3.13' })).success).toBe(false)
  })
})

describe('declared language tools for the before_remove hook of an ended request', () => {
  it('lets the removal take the installation’s time as well as the hook’s', () => {
    const script = 'fakepy > removed-with.txt'
    expect(discardDeadlineMs({ script, timeoutMs: 10_000, tools: { fakepy: '3.13' } })).toBe(
      discardDeadlineMs({ script, timeoutMs: 10_000 }) + 10_000
    )
  })
})
