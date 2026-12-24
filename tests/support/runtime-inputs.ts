import type { WorkInput } from '@milo/core'
import { RUNTIME_CODEX_VERSION, type RuntimeProbe } from '@milo/runner'
import { toolsLock } from '../../scripts/tools-lock.mjs'

/** The runtime image revision the contract instances name. */
export const imageRevision = 'a'.repeat(40)
export const probeReply: RuntimeProbe = {
  version: 1,
  revision: imageRevision,
  model: 'fixture-model',
  error: null,
  readiness: {
    runtime: true,
    codex: RUNTIME_CODEX_VERSION,
    adrWriter: toolsLock().version,
    ontologyWriter: toolsLock().version,
    modelConfigured: true,
  },
}
export function workInput(kind: WorkInput['run']['kind'] = 'change', remainingMs = 60_000): WorkInput {
  const entity = { id: 'run', projectId: 'project', revision: 1, createdAt: 1, updatedAt: 1 }
  const profile = {
    ...entity,
    name: 'Fixture',
    checks: [],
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
      actorId: 'actor',
      originalActorId: 'actor',
      resumedBy: [],
      status: 'running',
      stage: kind,
      reason: null,
      sourceSha: imageRevision,
      baselineId: null,
      ontologyId: null,
      profile,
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
    },
    remainingMs,
    project: {
      ...entity,
      id: 'project',
      name: 'Fixture',
      status: 'active',
      profileId: profile.id,
      baselineId: null,
      ontologyEnabled: false,
      authorityEpoch: 1,
    },
    snapshot: { sha: imageRevision, complete: true, files: [] },
    request: { title: 'Fixture', body: 'Fixed request' },
    decisions: [],
    ontology: null,
    previousFailure: null,
  }
}
