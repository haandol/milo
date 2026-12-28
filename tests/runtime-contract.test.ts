import { createHash } from 'node:crypto'
import { describe, expect, it } from 'vitest'
import type { WorkInput } from '@milo/core'
import { runtimeControlSchema, runtimeInputSchema, runtimeObjectKey } from '@milo/runner'

// The Code Runtime's behaviour is tested in its Go packages (server/internal/runtime); these cases test the
// TypeScript contract definition the JSON Schema documents and the Go types are generated from (`bun run contracts`).
const digest = (text: string | Buffer) => createHash('sha256').update(text).digest('hex')
const revision = 'a'.repeat(40)

function input(kind: WorkInput['run']['kind'] = 'change', remainingMs = 5_000): WorkInput {
  const now = Date.now()
  const entity = {
    id: 'fixture-work',
    projectId: 'fixture-project',
    revision: 1,
    createdAt: now,
    updatedAt: now,
  }
  const profile = {
    ...entity,
    name: 'Fixture',
    checks: [
      {
        name: 'actual answer',
        command: [
          process.execPath,
          '-e',
          'if(require("node:fs").readFileSync("answer.txt","utf8")!=="after")process.exit(1)',
        ],
      },
    ],
    requiredCi: [],
    limits: { activeMs: remainingMs, rounds: 3 },
    stages: [kind],
    harnessInstructions: '',
    extensions: [],
    compatible: true,
    validated: true,
    parentId: null,
  }
  return {
    run: {
      ...entity,
      kind,
      requestId: null,
      logicalKey: 'fixture',
      actorId: 'user',
      originalActorId: 'user',
      resumedBy: [],
      status: 'running',
      stage: kind,
      reason: null,
      sourceSha: revision,
      baselineId: null,
      ontologyId: null,
      profile,
      decisionIds: [],
      decisionRevisions: [],
      basis: 'fixture',
      activeMs: 0,
      rounds: 1,
      activeSince: now,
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
    remainingMs,
    project: {
      ...entity,
      id: 'fixture-project',
      name: 'Fixture',
      status: 'active',
      profileId: profile.id,
      baselineId: null,
      ontologyEnabled: false,
      authorityEpoch: 1,
    },
    snapshot: {
      sha: revision,
      complete: true,
      files: [
        {
          path: 'answer.txt',
          content: 'before',
          digest: digest('before'),
          encoding: 'utf8',
          kind: 'text',
          reason: null,
          mode: '100644',
        },
      ],
    },
    request: { title: 'Update answer', body: 'Change before to after.' },
    decisions: [],
    ontology: null,
    previousFailure: null,
  }
}

describe('runtime contract definition', () => {
  it("names a job's objects by its exact job key only", () => {
    expect(runtimeObjectKey('work-001', 'output')).toBe('jobs/work-001/output.json')
    expect(() => runtimeObjectKey('../sibling', 'input')).toThrow()
  })

  it('validates the assess payload independently and rejects authority-bearing extras', () => {
    const data = {
      kind: 'assess',
      snapshot: input().snapshot,
      remainingMs: 500,
      ontology: null,
      rubric: null,
      request: null,
      behaviors: [],
      pull: {
        remoteId: '1',
        url: 'https://example.test/pull/1',
        branch: 'topic',
        baseBranch: 'main',
        headSha: revision,
        baseSha: 'b'.repeat(40),
        state: 'open',
        draft: false,
        title: 'Docs',
        files: [],
        complete: true,
        labels: [],
        checks: [],
        approvalsSatisfied: null,
        protectionSatisfied: null,
        conflict: null,
        mergeQueued: false,
      },
    }
    expect(runtimeInputSchema.safeParse(data).success).toBe(true)
    expect(runtimeInputSchema.safeParse({ ...data, grants: { secret: 'forbidden' } }).success).toBe(false)
    expect(
      runtimeControlSchema.safeParse({
        version: 1,
        operation: 'status',
        workId: 'w',
        expectedRevision: revision,
      }).success
    ).toBe(false)
  })

  it('preserves profiles with more than 30 checks and SHA-256 source commits', () => {
    const work = input()
    work.run.profile.checks = Array.from({ length: 40 }, (_, index) => ({
      name: `check-${index}`,
      command: ['true'],
    }))
    work.run.sourceSha = work.snapshot.sha = 'b'.repeat(64)
    const parsed = runtimeInputSchema.parse({ kind: 'perform', work })
    expect(parsed).toMatchObject({ work: { snapshot: { sha: 'b'.repeat(64) } } })
    if (parsed.kind !== 'perform') throw new Error('Expected perform input')
    expect(parsed.work.run.profile.checks).toHaveLength(40)
    expect(
      runtimeControlSchema.safeParse({ version: 1, operation: 'probe', expectedRevision: 'b'.repeat(64) })
        .success
    ).toBe(false)
  })
})
