// The `milo` subcommand: what the installation agent does through Milo's API, in the onboarding order —
// connect the project (source, required CI, tracker), submit the draft and start the baseline; read the
// baseline's verification; publish the reviewed initialization PR; and, after a person merged it, adopt the
// baseline and activate exactly the profile candidate Milo made from the merged MILO.md. No call merges.
import { SetupError } from './io.mjs'
import { GITHUB_API } from './installation.mjs'
import { MiloApiError, agentClient } from './milo-api.mjs'
import { delegationExternalId, foundationPrincipals, sourceRoleArn, sourceRoleName } from './source-role.mjs'

export const OPERATIONS = ['setup', 'status', 'wait', 'publish', 'finish']
const CAPABILITIES = ['read', 'publish', 'checks', 'review', 'merge']
const DONE = ['completed', 'failed', 'cancelled', 'unknown', 'awaiting_user', 'awaiting_external']

/** The project the repository becomes. */
export function desiredProject(run, facts, ci) {
  return {
    name: run.options.projectName || facts.name,
    provider: facts.provider,
    origin: facts.provider === 'github' ? GITHUB_API : `https://codecommit.${facts.region}.amazonaws.com`,
    repository: facts.repository,
    branch: facts.branch,
    requiredCi: ci.requiredCi,
  }
}

/** Whether a project's connection is this repository. */
export function sameRepository(connection, desired) {
  if (!connection || connection.provider !== desired.provider) return false
  if (new URL(connection.origin).origin !== new URL(desired.origin).origin) return false
  return desired.provider === 'github'
    ? String(connection.repository).toLowerCase() === desired.repository.toLowerCase()
    : connection.repository === desired.repository
}

const latestBaselineRun = (state) =>
  (state?.runs ?? [])
    .filter((item) => item.kind === 'baseline')
    .sort((a, b) => b.createdAt - a.createdAt)[0] ?? null

/** Whether the project needs a new baseline run: none yet, the latest one failed, or the draft changed. */
export function needsBaseline(state, draft) {
  const latest = latestBaselineRun(state)
  if (!latest) return true
  if (['failed', 'cancelled'].includes(latest.status)) return true
  // A candidate Milo could not complete, or one a later change made stale, is prepared again.
  if (['incomplete', 'stale'].includes(baselineView(state).candidate?.status ?? '')) return true
  return Boolean(draft) && latest.factoryDraft?.digest !== draft.digest
}

/** The baseline as the operator reviews it: the latest run, its candidate and verification, the init PR. */
export function baselineView(state) {
  const latest = latestBaselineRun(state)
  const candidate = latest?.resultId
    ? ((state.baselines ?? []).find((item) => item.id === latest.resultId) ?? null)
    : null
  const pull = candidate?.pullId
    ? ((state.pulls ?? []).find((item) => item.id === candidate.pullId) ?? null)
    : null
  const verification = candidate?.factoryVerification
  return {
    run: latest ? { id: latest.id, status: latest.status, stage: latest.stage } : null,
    candidate: candidate
      ? {
          id: candidate.id,
          revision: candidate.revision,
          status: candidate.status,
          adoptedSha: candidate.adoptedSha,
          changes: (candidate.changes ?? []).map((change) => change.path),
        }
      : null,
    verification: verification
      ? {
          source: verification.source,
          status: verification.status,
          problems: verification.problems ?? [],
          preparation: (verification.preparation ?? []).map((step) => ({
            hook: step.hook,
            status: step.status,
          })),
          checks: (verification.checks ?? []).map((check) => ({
            name: check.name,
            command: check.command,
            status: check.status,
            reason: check.reason,
          })),
          noChecks: Boolean(verification.noChecks),
          candidate: Boolean(verification.candidate),
        }
      : null,
    pull: pull ? { id: pull.id, url: pull.remote?.url ?? null, state: pull.remote?.state ?? null } : null,
  }
}

/** The project's source capabilities Milo could not confirm, as remaining work; the skill never changes them. */
function unconfirmedCapabilities(run, project) {
  const capabilities = project?.connection?.capabilities ?? {}
  const unconfirmed = CAPABILITIES.filter((name) => capabilities[name] !== true)
  for (const name of unconfirmed)
    run.remain(
      `capability_${name}`,
      `Milo has not confirmed the connection's ${name} capability; see the project's connection capabilities (GET /api/projects/{projectId}/state).`
    )
  return { unconfirmed, reasons: capabilities.reasons ?? [] }
}

/** Remaining work only people do, whatever the agent did. */
function peoplesWork(run, address) {
  run.remain(
    'people_reviewers',
    `Register the project's reviewers on your management screen at ${address}; the installation agent cannot. Milo ships no screen: have your agent build one from Milo's SPEC.md and contracts/http/openapi.yaml.`
  )
  run.remain(
    'people_decisions',
    'Request decisions, code work, the ontology, automation policies and the review mode stay with people, on your management screen.'
  )
}

/** The project the agent administers for this repository; a person's project stops the skill. */
async function ownProject(api, desired) {
  const { projects } = await api.get('/projects')
  const same = (projects ?? []).filter((project) => sameRepository(project.connection, desired))
  const foreign = same.filter((project) => project.role !== 'admin')
  if (foreign.length)
    return {
      blocked: {
        category: 'project_owned_by_person',
        message:
          'a Milo project for this repository exists that the installation agent does not administer; the skill creates no second one',
      },
    }
  if (same.length > 1)
    return {
      blocked: {
        category: 'project_ambiguous',
        message: 'more than one Milo project the agent administers connects this repository',
      },
    }
  return { project: same[0] ?? null }
}

async function signedInPerson(api, email) {
  if (!email) return null
  const { users } = await api.get('/users')
  return (
    (users ?? []).find(
      (user) => !user.agent && user.enabled && String(user.name).toLowerCase() === email.toLowerCase()
    ) ?? null
  )
}

const isAdmin = (state, userId) =>
  (state?.members ?? []).some((member) => member.userId === userId && member.role === 'admin')

/** Make the operator an administrator once they have signed in; otherwise leave it as remaining work. */
async function assignAdmin(run, api, projectId, email, address) {
  const person = await signedInPerson(api, email)
  if (!person) {
    run.remain(
      'operator_sign_in',
      `${email} has not signed in to Milo yet: sign in once at ${address}/api/auth/login (the page after it stays empty until you have a management screen), then rerun the setup skill so it makes you an administrator. Until a person administers the project, Milo's own background work for it waits.`
    )
    return
  }
  const state = await api.get(`/projects/${projectId}/state`)
  if (isAdmin(state, person.id)) {
    run.reuse(`administrator ${email}`)
    return
  }
  await api.put(`/projects/${projectId}/members/${person.id}`, { role: 'admin' })
  run.change('assign-admin', `administrator ${email}`, `project ${projectId}`)
}

const settings = (profile) => ({
  name: profile.name,
  checks: profile.checks,
  limits: profile.limits,
  stages: profile.stages,
  harnessInstructions: profile.harnessInstructions,
  extensions: profile.extensions,
  ...(profile.workflow ? { workflow: profile.workflow } : {}),
})

/** The `setup` operation: connect, draft and start the baseline. */
async function setup(run, ctx, api) {
  const { facts, ci, draft, tracker, installation } = ctx
  const desired = desiredProject(run, facts, ci)
  const email = run.options.operator
  /** @type {{ action: string, target: string, detail?: string }[]} */
  const changes = []
  let blocked = null
  let project = null
  let state = null
  if (api) {
    const found = await ownProject(api, desired)
    blocked = found.blocked ?? null
    project = found.project ?? null
    if (project) state = await api.get(`/projects/${project.id}/state`)
  }
  const target = `Milo project ${desired.name}`
  const sourceToken = run.options.sourceTokenEnv ? run.io.env[run.options.sourceTokenEnv] : undefined
  if (!blocked && !project && facts.provider === 'github' && !sourceToken)
    blocked = {
      category: 'secret_missing',
      message:
        'a GitHub project needs the token for its source connection: name its variable with --source-token-env',
    }
  if (!blocked) {
    if (!project)
      changes.push({
        action: 'create-project',
        target,
        detail: `${desired.provider} ${desired.repository} on ${desired.branch}; required CI ${desired.requiredCi.join(', ') || 'none'}; no registered checks`,
      })
    else {
      run.reuse(target, project.id)
      const active = (state.profiles ?? []).find((profile) => profile.id === state.project.profileId)
      const missingCi = desired.requiredCi.filter((name) => !(active?.requiredCi ?? []).includes(name))
      if (missingCi.length)
        changes.push({
          action: 'register-required-ci',
          target,
          detail: `add ${missingCi.join(', ')} through a revision of the active profile that changes nothing else`,
        })
    }
    if (tracker) {
      const connected = (state?.eventConnections ?? []).some(
        (connection) => connection.provider === tracker.provider && connection.scope === tracker.scope
      )
      if (connected) run.reuse(`${tracker.provider} tracker ${tracker.scope}`)
      else
        changes.push({
          action: 'connect-tracker',
          target: `${tracker.provider} tracker ${tracker.scope}`,
          detail: tracker.origin,
        })
    }
    if (draft) {
      if (state?.factoryDraft?.digest === draft.digest)
        run.reuse('factory-definition draft', draft.digest.slice(0, 12))
      else
        changes.push({
          action: 'submit-draft',
          target: 'factory-definition draft',
          detail: `MILO.md draft ${draft.digest.slice(0, 12)}`,
        })
    }
    if (needsBaseline(state, draft))
      changes.push({
        action: 'start-baseline',
        target: 'baseline candidate',
        detail: `Milo verifies ${draft ? 'the draft' : 'MILO.md'} at ${facts.branch} in its isolation`,
      })
    else run.reuse('baseline run', latestBaselineRun(state)?.id)
    if (email) {
      const person = state ? await signedInPerson(api, email) : null
      if (!person || !isAdmin(state, person.id))
        changes.push({
          action: 'assign-admin',
          target: `administrator ${email}`,
          detail: 'once they have signed in to Milo',
        })
    }
  }
  if (blocked) run.remain(blocked.category, blocked.message)
  if (!run.confirm(changes, blocked)) return
  if (!api) throw new SetupError('installation_missing', 'there is no Milo installation in this region yet')
  for (const change of changes) {
    if (change.action === 'create-project') {
      /** @type {Record<string, unknown>} */
      const body = { ...desired, checks: [] }
      if (facts.provider === 'github') {
        const variable = run.options.sourceTokenEnv
        const token = variable ? run.io.env[variable] : undefined
        if (!token)
          throw new SetupError('secret_missing', 'name the GitHub token variable with --source-token-env')
        body.token = token
      } else {
        const principals = foundationPrincipals(installation)
        if (!principals)
          throw new SetupError(
            'installation_missing',
            'the installation has no ApiRoleArn and WorkerRoleArn outputs'
          )
        const name = sourceRoleName(facts.name, run.options.roleName)
        body.roleArn = sourceRoleArn(ctx.identity.partition, ci.account, name)
        body.externalId = await delegationExternalId(run, name, principals)
      }
      try {
        project = await api.post('/projects', body)
      } catch (error) {
        // Milo refuses the agent a second project for a repository that already has one.
        if (error instanceof MiloApiError && error.code === 'conflict')
          throw new SetupError(
            'project_owned_by_person',
            'Milo already has a project for this repository that the installation agent does not administer; nothing was created'
          )
        throw error
      }
      run.change('create-project', target, `${project.id}: ${change.detail}`)
      state = await api.get(`/projects/${project.id}/state`)
    } else if (change.action === 'register-required-ci') {
      const active = state.profiles.find((profile) => profile.id === state.project.profileId)
      const revised = await api.post(`/projects/${project.id}/profiles`, {
        revision: state.project.revision,
        ...settings(active),
        requiredCi: [...new Set([...(active.requiredCi ?? []), ...desired.requiredCi])],
        parentId: active.id,
      })
      const current = await api.get(`/projects/${project.id}/state`)
      await api.post(`/projects/${project.id}/profiles/${revised.id}/activate`, {
        revision: current.project.revision,
      })
      run.change('register-required-ci', target, change.detail)
      state = await api.get(`/projects/${project.id}/state`)
    } else if (change.action === 'connect-tracker') {
      await api.post(`/projects/${project.id}/event-connections`, {
        provider: tracker.provider,
        origin: tracker.origin,
        scope: tracker.scope,
        token: tracker.token,
        ...(tracker.username ? { username: tracker.username } : {}),
      })
      run.change('connect-tracker', change.target, tracker.origin)
    } else if (change.action === 'submit-draft') {
      const current = (await api.get(`/projects/${project.id}/factory-draft`))?.draft
      try {
        await api.put(`/projects/${project.id}/factory-draft`, {
          revision: current?.revision ?? 0,
          text: draft.text,
        })
      } catch (error) {
        if (error instanceof MiloApiError && error.code === 'invalid_input')
          throw new SetupError('draft_refused', error.message)
        throw error
      }
      run.change('submit-draft', change.target, change.detail)
    } else if (change.action === 'start-baseline') {
      const started = await api.post(`/projects/${project.id}/runs`, { kind: 'baseline' })
      run.change('start-baseline', change.target, `run ${started?.id ?? 'queued'}`)
      run.result.baselineRun = started?.id ?? null
    } else if (change.action === 'assign-admin') await assignAdmin(run, api, project.id, email, api.base)
  }
  run.result.project = { id: project?.id ?? null, address: api.base }
  if (project) unconfirmedCapabilities(run, (await api.get(`/projects/${project.id}/state`)).project)
  run.remain('wait_baseline', 'Wait for the baseline with milo wait, then review its verification.')
  peoplesWork(run, api.base)
}

/** The project and its state; the project must exist. */
async function connected(run, ctx, api) {
  const desired = desiredProject(run, ctx.facts, ctx.ci)
  const found = await ownProject(api, desired)
  if (found.blocked) throw new SetupError(found.blocked.category, found.blocked.message)
  if (!found.project)
    throw new SetupError('project_missing', 'the repository has no Milo project yet; run milo setup first')
  const state = await api.get(`/projects/${found.project.id}/state`)
  return { project: found.project, state }
}

/** The verification must be complete before anything is published or adopted. */
function verified(view) {
  if (!view.run) return { category: 'baseline_missing', message: 'no baseline run exists yet' }
  if (['queued', 'running'].includes(view.run.status))
    return { category: 'baseline_running', message: 'the baseline run has not finished' }
  if (['failed', 'cancelled', 'unknown'].includes(view.run.status))
    return {
      category: 'baseline_failed',
      message: `the baseline run ended ${view.run.status} at ${view.run.stage}`,
    }
  if (!view.candidate)
    return {
      category: 'baseline_needs_attention',
      message: `the baseline run is ${view.run.status} at ${view.run.stage} without a candidate`,
    }
  if (view.verification && view.verification.status !== 'verified')
    return {
      category: 'baseline_verification_failed',
      message: `the factory definition verification is ${view.verification.status}`,
    }
  if (['incomplete', 'stale'].includes(view.candidate.status))
    return {
      category: 'baseline_incomplete',
      message: `the baseline candidate is ${view.candidate.status}; see its conflicts in the project state and run the setup skill again`,
    }
  return null
}

/** The `status` and `wait` operations: read the baseline and its verification. */
async function status(run, ctx, api, wait) {
  const deadline = run.io.now() + Number(run.options.timeoutMinutes ?? 8) * 60_000
  for (;;) {
    const { project, state } = await connected(run, ctx, api)
    const view = baselineView(state)
    run.result.project = { id: project.id, name: state.project.name, address: api.base }
    run.result.baseline = view
    run.result.capabilities = unconfirmedCapabilities(run, state.project)
    if (!view.run)
      throw new SetupError('baseline_missing', 'the project has no baseline run; run milo setup first')
    const running = !DONE.includes(view.run.status)
    if (wait && running && run.io.now() < deadline) {
      await run.io.sleep(15_000)
      continue
    }
    if (running) {
      run.remain('wait_baseline', 'The baseline run is still running; run milo wait again.')
      return
    }
    if (view.pull && view.candidate?.status !== 'adopted') awaitMerge(run, view.pull.url)
    const problem = verified(view)
    if (problem) throw new SetupError(problem.category, problem.message)
    if (view.verification?.noChecks)
      run.remain(
        'no_checks',
        'No drafted check passed in Milo’s isolation, so the definition registers none; whether to adopt it is the operator’s decision.'
      )
    return
  }
}

/** The `publish` operation: the reviewed initialization PR, or the adoption of a candidate without changes. */
async function publish(run, ctx, api) {
  const { project, state } = await connected(run, ctx, api)
  const view = baselineView(state)
  run.result.baseline = view
  const problem = verified(view)
  const changes = []
  const candidate = /** @type {any} */ (view.candidate)
  if (!problem && candidate) {
    if (candidate.status === 'adopted') run.reuse(`baseline ${candidate.id}`, 'adopted')
    else if (view.pull) run.reuse(`initialization PR ${view.pull.url}`, view.pull.state)
    else if (candidate.changes.length)
      changes.push({
        action: 'publish-init-pr',
        target: `initialization PR of baseline ${candidate.id}`,
        detail: `manual review; ${candidate.changes.join(', ')}`,
      })
    else
      changes.push({
        action: 'adopt-baseline',
        target: `baseline ${candidate.id}`,
        detail: 'no changes, so there is nothing to merge',
      })
  }
  if (!run.confirm(changes, problem)) return
  for (const change of changes) {
    if (change.action === 'publish-init-pr') {
      const answer = await api.post(`/projects/${project.id}/baselines/${candidate.id}/publish`, {
        revision: candidate.revision,
      })
      const pull = await api.settled(project.id, answer)
      run.change('publish-init-pr', change.target, pull?.remote?.url ?? '')
      run.result.pull = { id: pull?.id ?? null, url: pull?.remote?.url ?? null }
    } else {
      await api.settled(
        project.id,
        await api.post(`/projects/${project.id}/baselines/${candidate.id}/adopt`, {
          revision: candidate.revision,
        })
      )
      run.change('adopt-baseline', change.target, change.detail)
    }
  }
  peoplesWork(run, api.base)
  const pull = run.result.pull ?? view.pull
  if (pull && (!view.candidate || view.candidate.status !== 'adopted')) awaitMerge(run, pull.url)
}

/** The merge is a person's; the skill continues only when run again after it. */
function awaitMerge(run, url) {
  run.remain(
    'merge_init_pr',
    `A person merges the initialization PR ${url ?? ''} at the provider (the skill never merges it), then reruns the setup skill to adopt the baseline and activate the merged MILO.md.`
  )
}

/** Whether `commit`'s MILO.md is the reviewed one, read from the local clone. */
async function sameDefinition(run, commit, expected) {
  if (typeof expected !== 'string') return false
  const text = await run.git(run.options.repo, ['cat-file', 'blob', `${commit}:MILO.md`], {
    allowFailure: true,
  })
  return text === expected
}

/** The `finish` operation, after a person merged the initialization PR. */
async function finish(run, ctx, api) {
  const email = run.options.operator
  let { project, state } = await connected(run, ctx, api)
  const view = baselineView(state)
  run.result.baseline = view
  const problem = verified(view)
  const changes = []
  if (!problem && view.candidate) {
    if (email) {
      const person = await signedInPerson(api, email)
      if (!person || !isAdmin(state, person.id))
        changes.push({
          action: 'assign-admin',
          target: `administrator ${email}`,
          detail: 'once they have signed in to Milo',
        })
    }
    if (view.candidate.status !== 'adopted')
      changes.push({
        action: 'adopt-baseline',
        target: `baseline ${view.candidate.id}`,
        detail: view.pull ? `after its initialization PR ${view.pull.url} was merged` : 'without changes',
      })
    const record = (state.factoryDefinitions ?? []).find((item) => item.goal === 'product')
    if (!(record?.profileId && record.profileId === state.project.profileId))
      changes.push({
        action: 'activate-profile',
        target: 'profile candidate of the merged MILO.md',
        detail: 'exactly the candidate Milo made from the merged definition',
      })
  }
  if (!run.confirm(changes, problem)) return
  for (const change of changes) {
    if (change.action === 'assign-admin') await assignAdmin(run, api, project.id, email, api.base)
    else if (change.action === 'adopt-baseline') {
      const fresh = baselineView(await api.get(`/projects/${project.id}/state`)).candidate
      if (!fresh) throw new SetupError('baseline_missing', 'the baseline candidate is gone')
      try {
        await api.settled(
          project.id,
          await api.post(`/projects/${project.id}/baselines/${fresh.id}/adopt`, { revision: fresh.revision })
        )
      } catch (error) {
        if (error instanceof MiloApiError && error.code === 'not_ready')
          throw new SetupError(
            'init_pr_not_merged',
            'the initialization PR is not merged yet; a person merges it, then the skill runs again'
          )
        throw error
      }
      run.change('adopt-baseline', change.target, change.detail)
    } else if (change.action === 'activate-profile') await activateMerged(run, api, project.id)
  }
  ;({ state } = await connected(run, ctx, api))
  run.result.project = { id: project.id, profileId: state.project.profileId, address: api.base }
  unconfirmedCapabilities(run, state.project)
}

/**
 * Activate the profile candidate Milo recorded for the default branch's MILO.md, and only when that definition
 * is the one the adopted initialization PR merged. Milo observes the branch every minute, so this waits for it.
 */
async function activateMerged(run, api, projectId) {
  const deadline = run.io.now() + Number(run.options.timeoutMinutes ?? 3) * 60_000
  for (;;) {
    const state = await api.get(`/projects/${projectId}/state`)
    const baseline = (state.baselines ?? []).find((item) => item.id === state.project.baselineId)
    const record = (state.factoryDefinitions ?? []).find((item) => item.goal === 'product')
    const reviewed = baseline?.changes?.find((change) => change.path === 'MILO.md')
    if (record?.status === 'invalid')
      throw new SetupError(
        'definition_invalid',
        'Milo found errors in the merged MILO.md, so no profile candidate exists; fix it with a reviewed change'
      )
    const ready =
      baseline?.adoptedSha &&
      record &&
      ['proposed', 'unchanged'].includes(record.status) &&
      record.profileId &&
      (record.commit === baseline.adoptedSha ||
        (reviewed && (await sameDefinition(run, record.commit, reviewed.content))))
    if (ready) {
      const profile = (state.profiles ?? []).find((item) => item.id === record.profileId)
      if (profile?.source?.path !== 'MILO.md' || profile.source.commit !== record.commit)
        throw new SetupError(
          'definition_changed',
          'the profile candidate is not the one made from the merged MILO.md'
        )
      if (state.project.profileId === profile.id) {
        run.reuse(`profile ${profile.id}`, 'already active')
        return
      }
      await api.post(`/projects/${projectId}/profiles/${profile.id}/activate`, {
        revision: state.project.revision,
      })
      run.change('activate-profile', `profile ${profile.id}`, `made from MILO.md at ${record.commit}`)
      return
    }
    if (
      record &&
      baseline?.adoptedSha &&
      record.commit !== baseline.adoptedSha &&
      ['proposed', 'unchanged'].includes(record.status)
    )
      throw new SetupError(
        'definition_changed',
        'MILO.md on the default branch is no longer the one the initialization PR merged; review it on your management screen'
      )
    if (run.io.now() >= deadline) {
      run.remain(
        'activate_profile',
        'Milo has not recorded a profile candidate for the merged MILO.md yet (it reads the branch every minute, under a human administrator); rerun the setup skill shortly.'
      )
      return
    }
    await run.io.sleep(15_000)
  }
}

/**
 * The `milo` subcommand.
 * @param {import('./run.mjs').Run} run
 * @param {any} ctx
 */
export async function miloStep(run, ctx) {
  const operation = run.options.operation
  if (!OPERATIONS.includes(operation))
    throw new SetupError('invalid_input', `milo takes one of ${OPERATIONS.join(', ')}`)
  const api = ctx.installation.exists && ctx.installation.agent ? agentClient(run, ctx.installation) : null
  if (!api && operation !== 'setup') agentClient(run, ctx.installation)
  if (api) run.result.address = api.base
  if (operation === 'setup') return await setup(run, ctx, api)
  if (operation === 'status') return await status(run, ctx, api, false)
  if (operation === 'wait') return await status(run, ctx, api, true)
  if (operation === 'publish') return await publish(run, ctx, api)
  await finish(run, ctx, api)
  peoplesWork(run, api?.base ?? '')
}
