import { createHash, generateKeyPairSync, sign } from 'node:crypto'
import { afterEach, beforeAll, describe, expect, it, vi } from 'vitest'
import {
  DEFAULT_LIMITS,
  DEFAULT_TOKEN_LIMIT,
  DEFAULT_METRICS,
  FACTORY_HOOK_TIMEOUT_MS,
  FACTORY_LOOP_PATH,
  FACTORY_PATH,
  FACTORY_POLL_MS,
  FACTORY_READ_TIMEOUT_MS,
  FACTORY_RETRY_BACKOFF_MS,
  FACTORY_STALL_MS,
  FACTORY_TURN_TIMEOUT_MS,
  FACTORY_TURNS,
  type FileChange,
  type Profile,
  type Project,
  type Membership,
  type User,
} from '@milo/core'
import { AGENT_HEADER } from '../plugins/milo/scripts/lib/milo-api.mjs'
import { buildDefinitionParser, parseFactoryDefinition } from './support/definition-parser.js'
import { buildFixtureServer, fixtureServer, type FixtureServer } from './support/fixture-server.js'
import { SERVER_BUILD_TIMEOUT_MS } from './support/server-binary.js'
import { OPERATING_REGION, cleanTemporary, filesUnder, repository, testIo } from './support/setup-plugin.js'

/** The header the API reads the installation agent's token from (`AGENT_TOKEN_HEADER` of the server's gateway). */
const AGENT_TOKEN_HEADER = 'x-milo-agent-token'
/** The server's hash: SHA-256 (hex) of a string, or of the JSON of any other value. */
const hash = (value: unknown) =>
  createHash('sha256')
    .update(typeof value === 'string' ? value : JSON.stringify(value))
    .digest('hex')

const ISSUER = 'https://cognito-idp.ap-northeast-2.amazonaws.com/ap-northeast-2_Pool'
const PUBLIC_URL = 'https://milo.example.test'
const AGENT_SUBJECT = 'agent-subject'
const AGENT_ID = hash({ issuer: ISSUER, sub: AGENT_SUBJECT })
const keys = generateKeyPairSync('rsa', { modulusLength: 2048 })
const encoded = (value: unknown) => Buffer.from(JSON.stringify(value)).toString('base64url')
/** The ID token Cognito's admin-password authentication gives the agent's dedicated client. */
function agentToken() {
  const now = Math.floor(Date.now() / 1000)
  const input =
    encoded({ alg: 'RS256', kid: 'k' }) +
    '.' +
    encoded({
      iss: ISSUER,
      aud: 'agent-client',
      sub: AGENT_SUBJECT,
      token_use: 'id',
      iat: now,
      exp: now + 900,
    })
  return input + '.' + sign('RSA-SHA256', Buffer.from(input), keys.privateKey).toString('base64url')
}
/** The Cognito sign-in of the fixture server: the agent's client and subject, and the pool's key set. */
const COGNITO = JSON.stringify({
  issuer: ISSUER,
  clientId: 'browser-client',
  domain: 'https://milo.auth.example.test',
  publicUrl: PUBLIC_URL,
  agentClientId: 'agent-client',
  agentSubject: AGENT_SUBJECT,
  jwks: { keys: [{ ...keys.publicKey.export({ format: 'jwk' }), kid: 'k', alg: 'RS256', use: 'sig' }] },
})

// A test waits on git, the fixture server and the database, longer beside other work, so the per-test limit only has to
// catch a hang.
vi.setConfig({ testTimeout: 60_000 })

beforeAll(() => {
  buildFixtureServer()
  buildDefinitionParser()
}, SERVER_BUILD_TIMEOUT_MS)

const opened: FixtureServer[] = []
afterEach(async () => {
  await Promise.all(opened.splice(0).map((item) => item.close()))
  cleanTemporary()
})

/** Reads of what Milo and the provider hold, through the fixture server's controls. */
function reads(f: FixtureServer) {
  const records = async <T>(kind: string, projectId?: string) =>
    (await f.control<{ records: T[] }>('records', { kind, ...(projectId ? { projectId } : {}) })).records
  const record = async <T>(kind: string, id: string) =>
    (await f.control<{ record: T | null }>('records', { kind, id })).record
  const source = async () =>
    await f.control<{
      publishCount: number
      mergeCount: number
      lastPublish: { changes: FileChange[] | null }
    }>('source-state')
  /** A request to the API as the given headers send it. */
  const api = async (
    path: string,
    init: { method?: string; headers?: Record<string, string>; body?: string } = {}
  ) => await fetch(f.url + path, { method: init.method ?? 'GET', headers: init.headers, body: init.body })
  return { records, record, source, api }
}

const SECRETS = {
  GITHUB_TOKEN: 'source-secret-token-0123456789',
  TRACKER_TOKEN: 'tracker-secret-token-0123456789',
}
const FILES = {
  'package.json': JSON.stringify({ scripts: { test: 'node --test', lint: 'eslint .' } }),
  'pnpm-lock.yaml': 'lockfileVersion: 9.0\n',
  '.nvmrc': '24.13.0\n',
}

/** What the skill reads of a project's state. */
type State = {
  runs: { kind: string; status: string; stage: string }[]
  factoryDefinitions: { goal: string; status: string; profileId: string | null }[]
}

/** The installation, a GitHub repository and the skill's helper, with Milo's real API behind the installation address. */
async function onboarding({ person = true } = {}) {
  const f = await fixtureServer({ MILO_FIXTURE_COGNITO: COGNITO })
  opened.push(f)
  // Milo's isolation passes `test` and excludes `lint`, which needs the network.
  await f.control('verification', { mode: 'lint-excluded' })
  // The provider's default branch, also as its publication builds on it: its harness names the drafted commands.
  await f.control('base-files', { files: { 'AGENTS.md': 'Run pnpm test and pnpm run lint.\n' } })
  const operator = person
    ? (await f.control<{ user: User }>('add-user', { id: 'ops@example.test' })).user
    : null
  const repo = await repository(FILES, { remoteUrl: 'https://github.com/team/agent.git' })
  let change: ((state: State) => void) | null = null
  /** From now on Milo's answers about a project's state are changed this way, for what the fixture cannot arrange. */
  const answerState = (next: (state: State) => void) => void (change = next)
  const t = testIo({
    env: SECRETS,
    gh: (args) => {
      if (args[0] === 'auth') return { code: 0, stdout: '' }
      const path = args.at(-1)!
      if (path.includes('/pulls?'))
        return { code: 0, stdout: JSON.stringify([{ head: { sha: 'c'.repeat(40) } }]) }
      return {
        code: 0,
        stdout: JSON.stringify({
          check_runs: [{ name: 'build', status: 'completed', conclusion: 'success' }],
        }),
      }
    },
    fetch: async (url, init = {}) => {
      if (url === 'https://api.github.com/repos/team/agent/labels?per_page=100')
        return Response.json([{ name: 'milo' }])
      const target = new URL(url)
      if (target.origin !== PUBLIC_URL) throw new Error('unexpected request ' + url)
      const answer = await fetch(f.url + target.pathname + target.search, {
        method: init.method ?? 'GET',
        headers: init.headers as Record<string, string>,
        body: typeof init.body === 'string' ? init.body : undefined,
      })
      let text = await answer.text()
      if (change && target.pathname.endsWith('/state')) {
        const state = JSON.parse(text) as State
        change(state)
        text = JSON.stringify(state)
      }
      return new Response(text || null, {
        status: answer.status,
        headers: { 'content-type': 'application/json' },
      })
    },
    // Time passing is Milo's own work: its clock moves on, so its once-a-minute observation of the branch runs
    // again, the baseline runs and the default branch is observed.
    sleep: async () => {
      await f.control('advance', { ms: 61_000 })
    },
  })
  t.aws.install(OPERATING_REGION)
  t.aws.idToken = agentToken()
  const cli = (...argv: string[]) =>
    t.run(
      ...argv,
      '--repo',
      repo.dir,
      '--region',
      OPERATING_REGION,
      '--operator',
      'ops@example.test',
      '--source-token-env',
      'GITHUB_TOKEN',
      '--tracker',
      'github',
      '--tracker-scope',
      'team/agent',
      '--tracker-token-env',
      'TRACKER_TOKEN'
    )
  /** Plans the step and applies exactly that plan. */
  const confirmed = async (step: string, ...argv: string[]) => {
    const { plan } = await cli('milo', step, '--plan', ...argv)
    return await cli('milo', step, '--apply', '--confirmed', plan!.digest!, ...argv)
  }
  const miloRequests = () => t.requests.filter((request) => request.url.startsWith(PUBLIC_URL))
  const writes = () =>
    miloRequests()
      .filter((request) => request.method !== 'GET')
      .map(
        (request) =>
          `${request.method} ${new URL(request.url).pathname.replace(/\/(projects|baselines|profiles|members)\/[^/]+/g, '/$1/:id')}`
      )
  return { f, ...reads(f), t, cli, confirmed, answerState, repo, operator, miloRequests, writes }
}

/** A person's project of the repository, created by the operator as a management screen creates it. */
async function createProject(api: ReturnType<typeof reads>['api']): Promise<Project> {
  const answer = await api('/api/projects', {
    method: 'POST',
    headers: { authorization: 'Bearer test-admin-token', 'content-type': 'application/json' },
    body: JSON.stringify({
      name: 'Person project',
      provider: 'github',
      origin: 'https://api.github.com',
      repository: 'team/agent',
      branch: 'main',
      token: 'fixture-source-secret',
      checks: [{ name: 'test', command: ['node', '--test'] }],
      requiredCi: ['test'],
      ontologyEnabled: false,
    }),
  })
  expect(answer.status).toBe(201)
  return (await answer.json()) as Project
}

describe('the installation agent client', () => {
  it('sets a project up in the onboarding order, publishes the verified definition and activates it after a person merges', async () => {
    const { f, records, record, source, t, cli, operator, miloRequests, writes } = await onboarding()
    await cli('preflight')
    const plan = await cli('milo', 'setup', '--plan')
    expect(plan.ok).toBe(true)
    expect(plan.plan!.changes.map((change) => change.action)).toEqual([
      'create-project',
      'connect-tracker',
      'submit-draft',
      'start-baseline',
      'assign-admin',
    ])
    expect(writes()).toEqual([])

    const applied = await cli('milo', 'setup', '--apply', '--confirmed', plan.plan!.digest!)
    expect(applied.failure).toBeNull()
    const [project] = await records<Project>('projects')
    expect(project!.connection).toMatchObject({
      provider: 'github',
      repository: 'team/agent',
      branch: 'main',
    })
    expect((await record<Profile>('profiles', project!.profileId))!.requiredCi).toEqual(['build'])
    expect(await record<Membership>('memberships', hash(project!.id + ':' + operator!.id))).toMatchObject({
      role: 'admin',
    })

    const waited = await cli('milo', 'wait')
    expect(waited.failure).toBeNull()
    expect(waited.result.baseline).toMatchObject({
      run: { status: 'completed' },
      verification: {
        status: 'verified',
        checks: [
          { name: 'test', status: 'passed', reason: null },
          { name: 'lint', status: 'excluded', reason: 'network' },
        ],
      },
    })
    expect((waited.result.baseline as { candidate: { changes: string[] } }).candidate.changes).toContain(
      FACTORY_PATH
    )

    const publication = await cli('milo', 'publish', '--plan')
    expect(publication.plan!.changes.map((change) => change.action)).toEqual(['publish-init-pr'])
    const published = await cli('milo', 'publish', '--apply', '--confirmed', publication.plan!.digest!)
    expect(published.failure).toBeNull()
    const provider = await source()
    expect(provider.publishCount).toBe(1)
    // The initialization PR carries both definitions with every defaulted key at Milo's default: the product
    // loop's with an empty body, so the project's instructions stay as they are, and the factory loop's as Milo's own.
    const sent = (path: string) => {
      const change = provider.lastPublish.changes!.find((item) => item.path === path)!
      return change.encoding === 'base64'
        ? Buffer.from(change.content!, 'base64').toString('utf8')
        : change.content
    }
    const drafted = parseFactoryDefinition(sent(FACTORY_PATH)!)
    if ('problems' in drafted) throw new Error(drafted.problems.join(' '))
    expect(drafted.body).toBe('')
    expect(drafted.definition).toMatchObject({
      limits: {
        rounds: DEFAULT_LIMITS.rounds,
        activeMinutes: DEFAULT_LIMITS.activeMs / 60_000,
        tokens: DEFAULT_TOKEN_LIMIT,
      },
      polling: { interval_ms: FACTORY_POLL_MS.default },
      agent: { max_turns: FACTORY_TURNS.default, max_retry_backoff_ms: FACTORY_RETRY_BACKOFF_MS.default },
      codex: {
        stall_timeout_ms: FACTORY_STALL_MS.default,
        turn_timeout_ms: FACTORY_TURN_TIMEOUT_MS.default,
        read_timeout_ms: FACTORY_READ_TIMEOUT_MS.default,
      },
      // The draft installs dependencies, so its hook gets the range's maximum (projects/onboarding).
      hooks: { timeout_ms: FACTORY_HOOK_TIMEOUT_MS.max },
      metrics: {
        goal: DEFAULT_METRICS.goal,
        tension: DEFAULT_METRICS.tension,
        window_days: DEFAULT_METRICS.windowDays,
      },
    })
    const { factoryLoopDefinition } = await f.control<{ factoryLoopDefinition: string }>('defaults')
    expect(sent(FACTORY_LOOP_PATH)).toBe(factoryLoopDefinition)
    expect(published.remaining.map((item) => item.id)).toContain('merge_init_pr')
    // A session that ends before the merge says so in its report, whatever was read after publishing.
    expect((await cli('milo', 'status')).failure).toBeNull()
    const pending = await cli('report')
    expect(pending.remaining.map((item) => item.id)).toContain('merge_init_pr')
    expect(pending.result.changed).toContainEqual(expect.objectContaining({ action: 'publish-init-pr' }))

    // A person merges the initialization PR at the provider; the skill runs again.
    await f.control('merge-pull', { projectId: project!.id })
    await cli('preflight')
    const finish = await cli('milo', 'finish', '--plan')
    expect(finish.plan!.changes.map((change) => change.action)).toEqual([
      'adopt-baseline',
      'activate-profile',
    ])
    const finished = await cli('milo', 'finish', '--apply', '--confirmed', finish.plan!.digest!)
    expect(finished.failure).toBeNull()
    // The session's report: what it changed, what is left to people and where the installation is.
    const report = await cli('report')
    expect(report.result.changed).toEqual([
      expect.objectContaining({ step: 'milo finish', action: 'adopt-baseline' }),
      expect.objectContaining({ step: 'milo finish', action: 'activate-profile' }),
    ])
    expect(report.result.address).toBe(PUBLIC_URL)
    const left = report.remaining.map((item) => item.id)
    expect(left).toEqual(expect.arrayContaining(['people_reviewers', 'people_decisions']))
    expect(left).not.toContain('merge_init_pr')
    // People do that work on a screen of their own, which their agent builds from the specification.
    expect(report.remaining.find((item) => item.id === 'people_reviewers')!.text).toContain('SPEC.md')
    const definition = (
      await f.control<{ record: { profileId: string; commit: string } }>('records', {
        kind: 'factoryDefinitions',
        definition: project!.id,
      })
    ).record
    const active = (await record<Project>('projects', project!.id))!
    expect(active.baselineId).not.toBeNull()
    expect(active.profileId).toBe(definition.profileId)
    expect((await record<Profile>('profiles', active.profileId))!.source).toMatchObject({
      path: FACTORY_PATH,
      commit: definition.commit,
    })

    // The calls follow the onboarding flow, and none merges anything.
    expect(writes()).toEqual([
      'POST /api/projects',
      'POST /api/projects/:id/event-connections',
      'PUT /api/projects/:id/factory-draft',
      'POST /api/projects/:id/runs',
      'PUT /api/projects/:id/members/:id',
      'POST /api/projects/:id/baselines/:id/publish',
      'POST /api/projects/:id/baselines/:id/adopt',
      'POST /api/projects/:id/profiles/:id/activate',
    ])
    expect(miloRequests().some((request) => /merge/.test(request.url))).toBe(false)
    expect((await source()).mergeCount).toBe(0)
    // The token travels in the agent header alone: no other header, URL or body has it.
    for (const request of miloRequests()) {
      expect(request.headers[AGENT_HEADER]).toBe(t.aws.idToken)
      expect(Object.keys(request.headers).filter((name) => request.headers[name] === t.aws.idToken)).toEqual([
        AGENT_HEADER,
      ])
      expect(request.headers.authorization).toBeUndefined()
      expect(request.url).not.toContain(t.aws.idToken)
      expect(request.body ?? '').not.toContain(t.aws.idToken)
      // A request with a body states the body's SHA-256, which CloudFront signs for the API; one without, none.
      expect(request.headers['x-amz-content-sha256']).toBe(request.body ? hash(request.body) : undefined)
    }
    expect(AGENT_HEADER).toBe(AGENT_TOKEN_HEADER)
    // Milo recorded the agent as the actor of its changes.
    const actions = (
      await f.control<{ entries: { actorId: string; action: string }[] }>('history', {
        projectId: project!.id,
      })
    ).entries
      .filter((entry) => entry.actorId === AGENT_ID)
      .map((entry) => entry.action)
    for (const action of [
      'project.created',
      'event_connection.created',
      'factory_draft.saved',
      'run.queued',
      'membership.changed',
      'baseline.adopted',
      'profile.activated',
    ])
      expect(actions).toContain(action)

    // No secret reached the output, a command's arguments or a file the run left behind.
    const secrets = [...Object.values(SECRETS), t.aws.idToken, t.aws.agentPassword, t.aws.agentTotp]
    for (const secret of secrets) {
      expect(t.printed()).not.toContain(secret)
      expect(t.calls.some((call) => call.args.join(' ').includes(secret))).toBe(false)
      for (const file of [...filesUnder(t.home), ...filesUnder(t.tmp)])
        expect(file.text).not.toContain(secret)
    }
    // The agent password and its TOTP code reached the CLI only through private files that are gone.
    expect(new Set(t.aws.files.map((file) => file.operation))).toEqual(
      new Set(['admin-initiate-auth', 'admin-respond-to-auth-challenge'])
    )
    expect(filesUnder(t.tmp)).toEqual([])

    // A rerun reuses the project and its connection and makes nothing new.
    await cli('preflight')
    const again = await cli('milo', 'setup', '--plan')
    expect(again.plan!.changes).toEqual([])
    expect(await records('projects')).toHaveLength(1)
    expect(await records('eventConnections', project!.id)).toHaveLength(1)
  })

  it('reports a capability Milo could not confirm as remaining work and leaves the judgement as it is', async () => {
    const { f, records, cli } = await onboarding()
    await f.control('can-merge', { value: false })
    const plan = await cli('milo', 'setup', '--plan')
    const applied = await cli('milo', 'setup', '--apply', '--confirmed', plan.plan!.digest!)
    expect(applied.failure).toBeNull()
    expect(applied.remaining.map((item) => item.id)).toContain('capability_merge')
    const [project] = await records<Project>('projects')
    expect(project!.connection.capabilities.merge).toBe(false)
  })

  it('leaves making the operator an administrator to a rerun when they have not signed in yet', async () => {
    const { cli } = await onboarding({ person: false })
    const plan = await cli('milo', 'setup', '--plan')
    const applied = await cli('milo', 'setup', '--apply', '--confirmed', plan.plan!.digest!)
    expect(applied.failure).toBeNull()
    expect(applied.changed.map((change) => change.action)).not.toContain('assign-admin')
    expect(applied.remaining.map((item) => item.id)).toContain('operator_sign_in')
  })

  it('creates no second project when a person’s project connects the repository, visible or not', async () => {
    const hidden = await onboarding()
    const person = await createProject(hidden.api)
    const plan = await hidden.cli('milo', 'setup', '--plan')
    const refused = await hidden.cli('milo', 'setup', '--apply', '--confirmed', plan.plan!.digest!)
    expect(refused.failure).toMatchObject({ category: 'project_owned_by_person' })
    expect(await hidden.records('projects')).toEqual([expect.objectContaining({ id: person.id })])
    expect(refused.remaining.map((item) => item.id)).toContain('after_failure')

    const visible = await onboarding()
    const theirs = await createProject(visible.api)
    // The person made the agent a viewer of their project.
    expect(
      (await visible.api('/api/session', { headers: { [AGENT_TOKEN_HEADER]: agentToken() } })).status
    ).toBe(200)
    expect(
      (
        await visible.api(`/api/projects/${theirs.id}/members/${encodeURIComponent(AGENT_ID)}`, {
          method: 'PUT',
          headers: { authorization: 'Bearer test-admin-token', 'content-type': 'application/json' },
          body: JSON.stringify({ role: 'viewer' }),
        })
      ).ok
    ).toBe(true)
    const blocked = await visible.cli('milo', 'setup', '--plan')
    expect(blocked.plan).toMatchObject({ digest: null, blocked: { category: 'project_owned_by_person' } })
    expect((await visible.cli('milo', 'setup', '--apply', '--confirmed', 'x')).failure).toMatchObject({
      category: 'project_owned_by_person',
    })
    expect(visible.writes()).toEqual([])
    expect(await visible.records('projects')).toHaveLength(1)
  })

  it('publishes and adopts nothing once the baseline verification failed', async () => {
    const { f, source, cli, writes } = await onboarding()
    await f.control('verification', { mode: 'other-digest' })
    await cli('preflight')
    const plan = await cli('milo', 'setup', '--plan')
    expect((await cli('milo', 'setup', '--apply', '--confirmed', plan.plan!.digest!)).failure).toBeNull()
    const waited = await cli('milo', 'wait')
    expect(waited.failure).toMatchObject({ category: 'baseline_verification_failed' })
    const publication = await cli('milo', 'publish', '--plan')
    expect(publication.plan).toMatchObject({
      digest: null,
      blocked: { category: 'baseline_verification_failed' },
    })
    const refused = await cli('milo', 'publish', '--apply', '--confirmed', 'x')
    expect(refused.failure).toMatchObject({ category: 'earlier_step_failed' })
    expect((await cli('milo', 'finish', '--apply', '--confirmed', 'x')).failure).toMatchObject({
      category: 'earlier_step_failed',
    })
    expect((await source()).publishCount).toBe(0)
    expect(writes().filter((write) => /publish|adopt|activate/.test(write))).toEqual([])
  })

  it('publishes, adopts and activates nothing once the baseline run ended without a result', async () => {
    const { cli, confirmed, answerState, writes } = await onboarding()
    expect((await confirmed('setup')).failure).toBeNull()
    const before = writes()
    for (const [status, stage] of [
      ['failed', 'model_output_rejected'],
      // The run reached its time or token limit.
      ['failed', 'budget_exhausted'],
      ['unknown', 'termination_unknown'],
    ] as const) {
      answerState(({ runs }) => {
        Object.assign(
          runs.find((run) => run.kind === 'baseline')!,
          { status, stage }
        )
      })
      await cli('preflight')
      for (const step of ['publish', 'finish'])
        expect((await cli('milo', step, '--plan')).plan).toMatchObject({
          digest: null,
          blocked: { category: 'baseline_failed' },
        })
      expect((await cli('milo', 'wait')).failure).toMatchObject({ category: 'baseline_failed' })
      for (const step of ['publish', 'finish'])
        expect((await cli('milo', step, '--apply', '--confirmed', 'x')).failure).toMatchObject({
          category: 'earlier_step_failed',
        })
    }
    expect(writes()).toEqual(before)
  })

  it('changes nothing in Milo once the installation agent could not sign in', async () => {
    const { t, cli, records, writes } = await onboarding()
    await cli('preflight')
    const { digest } = (await cli('milo', 'setup', '--plan')).plan!
    t.aws.fail = (service) => (service === 'cognito-idp' ? 'NotAuthorizedException' : null)
    const refused = await cli('milo', 'setup', '--apply', '--confirmed', digest!)
    expect(refused.failure).toMatchObject({ category: 'agent_auth_failed' })
    // A later step of the session stays refused even when the agent could sign in again.
    t.aws.fail = () => null
    const later = await cli('milo', 'setup', '--apply', '--confirmed', digest!)
    expect(later.failure).toMatchObject({ category: 'earlier_step_failed' })
    expect(writes()).toEqual([])
    expect(await records('projects')).toEqual([])
  })

  it('activates no profile when Milo found an error in the merged definition', async () => {
    const { f, records, cli, confirmed, answerState, writes } = await onboarding()
    await confirmed('setup')
    await cli('milo', 'wait')
    await confirmed('publish')
    const [before] = await records<Project>('projects')
    await f.control('merge-pull', { projectId: before!.id })
    answerState(({ factoryDefinitions }) => {
      for (const definition of factoryDefinitions)
        if (definition.goal === 'product' && definition.status === 'proposed')
          Object.assign(definition, { status: 'invalid', profileId: null })
    })
    await cli('preflight')
    expect((await confirmed('finish')).failure).toMatchObject({ category: 'definition_invalid' })
    expect((await cli('milo', 'finish', '--apply', '--confirmed', 'x')).failure).toMatchObject({
      category: 'earlier_step_failed',
    })
    expect(writes().filter((write) => write.includes('/profiles/'))).toEqual([])
    const [after] = await records<Project>('projects')
    expect(after!.profileId).toBe(before!.profileId)
  })

  it('connects the repository to the installation of the namespace it is given and sends the default one nothing', async () => {
    const { t, confirmed, records, miloRequests } = await onboarding()
    const other = 'https://default.example.test'
    t.aws.install(OPERATING_REGION, { outputs: { PublicUrl: other } })
    t.aws.install(OPERATING_REGION, { namespace: 'team-a' })
    const applied = await confirmed('setup', '--namespace', 'team-a')
    expect(applied.failure).toBeNull()
    expect(await records('projects')).toHaveLength(1)
    expect(miloRequests()).not.toEqual([])
    expect(t.requests.filter((request) => request.url.startsWith(other))).toEqual([])
  })
})
