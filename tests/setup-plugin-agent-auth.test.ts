import { createRequire } from 'node:module'
import { afterEach, describe, expect, it } from 'vitest'
import { awsCli } from '../plugins/milo/scripts/lib/io.mjs'
import { AGENT_HEADER, agentClient } from '../plugins/milo/scripts/lib/milo-api.mjs'
import { Run } from '../plugins/milo/scripts/lib/run.mjs'
import { STEP_MS, stepOf, totp } from '../plugins/milo/scripts/lib/totp.mjs'
import { OPERATING_REGION, cleanTemporary, filesUnder, testIo } from './support/setup-plugin.js'

afterEach(cleanTemporary)

const require = createRequire(import.meta.url)
const asset = require('../packages/infra/assets/installation-agent/index.cjs') as {
  totp: (secret: string, ms: number) => string
}

// RFC 6238's SHA-1 vectors: the ASCII key "12345678901234567890" in base32, cut to the six digits Cognito uses.
const RFC_SECRET = 'GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ'
const RFC_VECTORS: [number, string][] = [
  [59, '287082'],
  [1111111109, '081804'],
  [1111111111, '050471'],
  [1234567890, '005924'],
  [2000000000, '279037'],
  [20000000000, '353130'],
]

describe('the agent TOTP code', () => {
  it('is the RFC 6238 six-digit SHA-1 code in the plugin and in the installation step alike', () => {
    for (const [seconds, code] of RFC_VECTORS) {
      expect(totp(RFC_SECRET, seconds * 1000)).toBe(code)
      expect(asset.totp(RFC_SECRET, seconds * 1000)).toBe(code)
    }
    // Lower case and padding name the same key.
    expect(totp(RFC_SECRET.toLowerCase() + '====', 59_000)).toBe('287082')
    expect(() => totp('not base32!', 0)).toThrow()
  })
})

function client() {
  const requests: Record<string, string>[] = []
  const t = testIo({
    fetch: async (_url, init = {}) => {
      requests.push(init.headers as Record<string, string>)
      return requests.length === 1
        ? new Response('{}', { status: 401 })
        : Response.json({ ok: true }, { status: 200 })
    },
  })
  t.aws.install(OPERATING_REGION)
  const run = new Run('milo', {
    io: t.io,
    options: {},
    aws: awsCli(t.io as unknown as Parameters<typeof awsCli>[0]),
    git: null,
  })
  const outputs = t.aws.stacks.get(`${OPERATING_REGION}/MiloPlatform`)!.outputs
  const api = agentClient(run, { exists: true, agent: true, region: OPERATING_REGION, outputs })
  return { t, api, requests }
}

describe('the installation agent sign-in', () => {
  it('answers the TOTP challenge with a code of its secret and never reuses a step’s code', async () => {
    const { t, api, requests } = client()
    // The first token is refused once, so the agent signs in twice: the second waits for the next step.
    expect(await api.get('/projects')).toEqual({ ok: true })
    expect(requests.map((headers) => headers[AGENT_HEADER])).toEqual([t.aws.idToken, t.aws.idToken])
    expect(t.aws.answeredSteps).toHaveLength(2)
    expect(t.aws.answeredSteps[1]).toBe(t.aws.answeredSteps[0]! + 1)
    // Password, TOTP secret and code reached the CLI only through private files that are gone.
    expect(t.aws.files.map((file) => file.operation)).toEqual([
      'admin-initiate-auth',
      'admin-respond-to-auth-challenge',
      'admin-initiate-auth',
      'admin-respond-to-auth-challenge',
    ])
    for (const secret of [t.aws.agentPassword, t.aws.agentTotp]) {
      expect(t.printed()).not.toContain(secret)
      expect(t.calls.some((call) => call.args.join(' ').includes(secret))).toBe(false)
      expect(filesUnder(t.tmp).some((file) => file.text.includes(secret))).toBe(false)
    }
    expect(t.aws.files.some((file) => file.content.includes(t.aws.agentTotp))).toBe(false)
    expect(filesUnder(t.tmp)).toEqual([])
  })

  it('gets no token when its code is not of the TOTP secret Cognito registered', async () => {
    const { t, api, requests } = client()
    t.aws.secrets.set(
      [...t.aws.secrets.keys()][0]!,
      JSON.stringify({ password: t.aws.agentPassword, totp: RFC_SECRET })
    )
    await expect(api.get('/projects')).rejects.toMatchObject({ category: 'agent_auth_failed' })
    expect(t.aws.answeredSteps).toEqual([])
    expect(requests).toEqual([])
  })

  it('signs in with the next step’s code once Cognito refuses a code another command already used', async () => {
    const { t, api } = client()
    const step = stepOf(t.io.now())
    t.aws.answeredSteps.push(step)
    expect(await api.get('/projects')).toEqual({ ok: true })
    // The refused retry signs in again, then the API's one 401 needs a third, each in its own step.
    expect(t.aws.answeredSteps).toEqual([step, step + 1, step + 2])
  })

  it('refuses a secret that holds no TOTP secret before asking Cognito anything', async () => {
    const { t, api } = client()
    t.aws.secrets.set([...t.aws.secrets.keys()][0]!, t.aws.agentPassword)
    await expect(api.get('/projects')).rejects.toMatchObject({ category: 'agent_auth_failed' })
    expect(t.calls.some((call) => call.args.includes('admin-initiate-auth'))).toBe(false)
    expect(t.printed()).not.toContain(t.aws.agentPassword)
  })

  it('waits out the step it already answered rather than sending the same code again', async () => {
    const { t, api } = client()
    // Start one millisecond before a step ends; the retry lands in the next step, not later.
    const start = (stepOf(t.io.now()) + 1) * STEP_MS - 1
    await t.io.sleep(start - t.io.now())
    await api.get('/projects')
    expect(t.aws.answeredSteps).toEqual([stepOf(start), stepOf(start) + 1])
    expect(t.io.now()).toBeLessThan((stepOf(start) + 2) * STEP_MS)
  })
})
