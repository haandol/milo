import { createHash } from 'node:crypto'
import { describe, expect, it } from 'vitest'
import type { BusinessScenario, EvaluationPlan, WorkInput } from '@milo/core'
import { RUNTIME_CODEX_VERSION, runtimeInputSchema, runtimeWorkResultSchema } from '@milo/runner'

// The change run phases themselves (plan, build, evaluation and their stalls) are the Go runtime's, tested in
// server/internal/runtime/runner/phases_test.go. This file keeps the cases of the TypeScript contract definition
// of the phase work and its result, which the contract documents and the Go types are generated from.

const digest = (value: string) => createHash('sha256').update(value).digest('hex')
const sha = 'b'.repeat(40)
const file = (path: string, content: string) => ({
  path,
  content,
  digest: digest(content),
  encoding: 'utf8' as const,
  kind: 'text' as const,
  reason: null,
  mode: '100644' as const,
})
const balanceCheck = { name: 'balance', command: [process.execPath, '-e', 'process.exit(0)'] }
const scenarios: BusinessScenario[] = [
  {
    id: 'balance-after',
    source: 'request',
    criterion: 'The balance reads after.',
    input: 'Read the balance.',
    expectedOutcome: 'after',
    behavior: 'changed',
    ruleIds: [],
    handoffIds: [],
    checkRefs: [balanceCheck.name],
    evidence: [{ path: 'ledger/balance.txt', digest: digest('before'), quote: 'before' }],
    verification: {
      source: 'supplemented',
      kind: 'registered_check',
      detail: balanceCheck.name,
      evidence: [{ path: 'ledger/balance.txt', digest: digest('before'), quote: 'before' }],
    },
  },
  {
    id: 'notes-kept',
    source: 'supplemented',
    criterion: 'The ledger notes stay as they are.',
    input: 'Read the notes.',
    expectedOutcome: 'The notes are unchanged.',
    behavior: 'preserved',
    ruleIds: [],
    handoffIds: [],
    checkRefs: [],
    evidence: [],
    verification: {
      source: 'supplemented',
      kind: 'new_test',
      detail: 'The file ledger/notes.md',
      evidence: [{ path: 'ledger/notes.md', digest: digest('notes'), quote: 'notes' }],
    },
  },
]
const plan: EvaluationPlan = {
  revision: 2,
  scenarios: [
    {
      scenarioId: 'balance-after',
      interface: 'The file ledger/balance.txt holds the balance as plain text.',
      testMethod: 'Read ledger/balance.txt with node:fs and compare it to after.',
    },
    {
      scenarioId: 'notes-kept',
      interface: 'The file ledger/notes.md keeps its text.',
      testMethod: 'Read ledger/notes.md with node:fs and compare it to notes.',
    },
  ],
  notes: 'Both scenarios read plain files; no dependency is needed.',
  createdAt: 1,
}
/** The build phase work of a change run whose build changes the balance from before to after. */
function work(): WorkInput {
  const entity = { id: 'phase-work', projectId: 'project', revision: 1, createdAt: 1, updatedAt: 1 }
  return {
    run: {
      ...entity,
      kind: 'change',
      requestId: 'request-1',
      logicalKey: 'phases',
      actorId: 'actor',
      originalActorId: 'actor',
      resumedBy: [],
      status: 'running',
      stage: 'change',
      reason: null,
      sourceSha: sha,
      baselineId: 'baseline',
      ontologyId: null,
      profile: {
        ...entity,
        id: 'profile',
        name: 'Phases',
        checks: [balanceCheck],
        requiredCi: [],
        limits: { activeMs: 60_000, rounds: 3 },
        stages: ['change'],
        harnessInstructions: '',
        extensions: [],
        compatible: true,
        validated: true,
        parentId: null,
        // A modifying round would run these before Codex; the plan and evaluation phases never do.
        factory: { hooks: { afterCreate: 'touch hook-ran', beforeRun: 'touch hook-ran' } },
      },
      decisionIds: [],
      decisionRevisions: [],
      basis: 'fixture',
      activeMs: 0,
      rounds: 0,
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
      name: 'Phases',
      status: 'active',
      profileId: 'profile',
      baselineId: 'baseline',
      ontologyEnabled: false,
      authorityEpoch: 1,
    },
    snapshot: {
      sha,
      complete: true,
      files: [
        file('ledger/balance.txt', 'before'),
        file('ledger/notes.md', 'notes'),
        file('ledger/hidden.md', 'REPOSITORY-ONLY-TEXT'),
      ],
    },
    request: { title: 'Change the balance', body: 'REQUEST-BODY-MARKER' },
    // The runner only reads the frozen scope's scenarios.
    analysis: { workScope: { scenarios: structuredClone(scenarios) } } as unknown as WorkInput['analysis'],
    decisions: [
      { title: 'DECISION-TITLE-MARKER', body: 'DECISION-BODY-MARKER', verification: ['VERIFICATION-MARKER'] },
    ],
    ontology: null,
    previousFailure: null,
    phase: 'build',
    plan: structuredClone(plan),
  }
}

describe('the wire contract of change run phases', () => {
  it('carries the phase, the adopted plan and the evaluation feedback, and returns a plan', () => {
    // The runtime contract needs a complete analysis; this one has none.
    const input = { ...work(), analysis: null, evaluationFeedback: 'Store after, not before.' }
    expect(runtimeInputSchema.parse({ kind: 'perform', work: input })).toMatchObject({
      work: { phase: 'build', plan, evaluationFeedback: 'Store after, not before.' },
    })
    expect(() => runtimeInputSchema.parse({ kind: 'perform', work: { ...input, phase: 'review' } })).toThrow()
    expect(() =>
      runtimeInputSchema.parse({ kind: 'perform', work: { ...input, evaluationFeedback: 'x'.repeat(8001) } })
    ).toThrow()
    const planned = {
      candidate: { kind: 'change', changes: [], checks: [], summary: 'Planned.', scopeChanged: false },
      plan: { scenarios: plan.scenarios, notes: '', scenarioProblems: [] },
      model: 'fixture-model',
      toolVersion: RUNTIME_CODEX_VERSION,
      usage: null,
      stalled: true,
      stalledProcess: 'planning',
    }
    expect(runtimeWorkResultSchema.parse(planned)).toMatchObject({ plan: planned.plan })
  })
})
