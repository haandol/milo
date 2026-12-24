import { createHash } from 'node:crypto'
import { describe, expect, it } from 'vitest'
import {
  defaultWorkflow,
  type DevelopmentCheck,
  type FactoryVerificationInput,
  type WorkInput,
} from '@milo/core'
import { runtimeInputSchema } from '@milo/runner'

// How the runtime verifies a factory definition in a baseline run is tested with the Go runtime
// (server/internal/runtime/runner/tools_test.go and server/internal/runtime/factoryverification).
const digest = (value: string) => createHash('sha256').update(value).digest('hex')

const unit: DevelopmentCheck = {
  name: 'unit',
  command: ['fakenode', '-e', 'process.exit(require("node:fs").existsSync("deps/ready")?0:1)'],
}

function baselineWork(verification: Omit<FactoryVerificationInput, 'source' | 'digest'>): WorkInput {
  const entity = { id: 'baseline-run', projectId: 'project', revision: 1, createdAt: 1, updatedAt: 1 }
  const profile = {
    ...entity,
    id: 'profile',
    name: 'Default',
    checks: [],
    requiredCi: [],
    limits: { activeMs: 60_000, rounds: 3 },
    stages: ['baseline' as const],
    harnessInstructions: '',
    extensions: [],
    compatible: true,
    validated: true,
    parentId: null,
    workflow: defaultWorkflow(['baseline'], []),
  }
  return {
    run: {
      ...entity,
      kind: 'baseline',
      requestId: null,
      logicalKey: 'project:baseline',
      actorId: 'admin',
      originalActorId: 'admin',
      resumedBy: [],
      status: 'running',
      stage: 'baseline',
      reason: null,
      sourceSha: 'a'.repeat(40),
      baselineId: null,
      ontologyId: null,
      profile,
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
    },
    remainingMs: 60_000,
    project: {
      ...entity,
      id: 'project',
      name: 'Orders',
      status: 'active',
      profileId: 'profile',
      baselineId: null,
      ontologyEnabled: false,
      authorityEpoch: 1,
    },
    snapshot: {
      sha: 'a'.repeat(40),
      complete: true,
      files: [
        {
          path: 'package.json',
          content: '{}',
          digest: digest('{}'),
          encoding: 'utf8',
          kind: 'text',
          reason: null,
          mode: '100644',
        },
      ],
    },
    request: null,
    decisions: [],
    ontology: null,
    previousFailure: null,
    factoryVerification: { source: 'draft', digest: digest('draft'), ...verification },
  }
}

describe('the runtime contract of a factory definition verification', () => {
  it('reaches the runner through the runtime contract, which refuses a verification of another shape', () => {
    const input = baselineWork({
      tools: { python: '3.13' },
      afterCreate: 'pip install -r requirements.txt',
      checks: [unit],
    })
    const parsed = runtimeInputSchema.parse({ kind: 'perform', work: input })
    if (parsed.kind !== 'perform') throw new Error('perform expected')
    expect(parsed.work.factoryVerification).toEqual(input.factoryVerification)
    for (const refused of [
      { ...input.factoryVerification!, tools: { 'asdf:python': '3.13' } },
      { ...input.factoryVerification!, digest: 'not-a-digest' },
      { ...input.factoryVerification!, approvals: 'skip' },
    ])
      expect(
        runtimeInputSchema.safeParse({ kind: 'perform', work: { ...input, factoryVerification: refused } })
          .success
      ).toBe(false)
  })
})
