import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync, existsSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { basename, join } from 'node:path'
import { afterEach, describe, expect, it } from 'vitest'
import { RUST_VERSION } from '../scripts/cloud/build-server.mjs'
import { bootstrapBedrock, report, updateSettings, type BootstrapOptions } from '../scripts/local-bedrock.js'
import { toolsCheckout } from '../scripts/tools-lock.mjs'

const MODEL = 'global.openai.gpt-6.1-sol'
const OTHER = 'us.openai.gpt-6.1-sol'
const SECRET = 'not-a-real-secret-access-key'
const SETTINGS = `# local settings
MILO_ENVIRONMENT=development
MILO_PORT=4310
MILO_MODEL=
MILO_MODEL_PROVIDER=
MILO_MODEL_REGION=
MILO_LOCAL_SANDBOX=
MILO_PROVIDER_ORIGINS=https://api.github.com,https://api.linear.app
`

const roots: string[] = []
afterEach(() => {
  for (const root of roots.splice(0)) rmSync(root, { recursive: true, force: true })
})

/** A repository root with a tools lock, the checkout of its tools and, unless `settings` is null, `.env`. */
function repository(settings: string | null = SETTINGS): string {
  const root = mkdtempSync(join(tmpdir(), 'milo-local-bedrock-'))
  roots.push(root)
  writeFileSync(join(root, 'tools.lock.json'), JSON.stringify({ version: '1.2.3' }))
  mkdirSync(toolsCheckout(root), { recursive: true })
  if (settings !== null) writeFileSync(join(root, '.env'), settings)
  return root
}

type Answer = string | Error
/** A host whose commands answer from `answers` by program and arguments, recording every call. */
function host(overrides: Record<string, Answer> = {}) {
  const answers: Record<string, Answer> = {
    'rustc --version in server': `rustc ${RUST_VERSION} (0123456789 2026-01-01)\n`,
    'docker info --format {{.Architecture}}|{{.OSType}}|{{json .SecurityOptions}}':
      'aarch64|linux|["name=seccomp,profile=builtin","name=cgroupns"]\n',
    'docker compose version --short': '2.40.0\n',
    'aws sts get-caller-identity --output json': JSON.stringify({
      Account: '000000000000',
      Arn: 'arn:aws:sts::000000000000:assumed-role/developer/session',
    }),
    'aws configure export-credentials --format process --output json': JSON.stringify({
      Version: 1,
      AccessKeyId: 'ASIAEXAMPLE',
      SecretAccessKey: SECRET,
      SessionToken: 'not-a-real-session-token',
      Expiration: '2026-12-08T12:00:00+00:00',
    }),
    'aws configure get region': 'ap-northeast-1\n',
    [`aws bedrock get-inference-profile --inference-profile-identifier ${MODEL} --region ap-northeast-1 --output json`]:
      JSON.stringify({ inferenceProfileId: MODEL, status: 'ACTIVE' }),
    ...overrides,
  }
  const calls: string[] = []
  const run: BootstrapOptions['run'] = async (program, args, cwd) => {
    const call = [program, ...args, ...(cwd ? ['in', basename(cwd)] : [])].join(' ')
    calls.push(call)
    const answer = answers[call] ?? new Error(`unexpected ${call}`)
    if (answer instanceof Error) throw Object.assign(answer, { stderr: answer.message })
    return answer
  }
  return { run, calls }
}

function options(root: string, run: BootstrapOptions['run'], more: Partial<BootstrapOptions> = {}) {
  return { root, run, kernel: () => undefined, platform: 'linux' as const, ...more }
}

const failed = (result: { checks: { status: string; name: string }[] }) =>
  result.checks.filter((check) => check.status === 'fail').map((check) => check.name)

describe('local Bedrock bootstrap', () => {
  it('sets only the Bedrock keys of .env after read-only checks pass, and reports each change', async () => {
    const root = repository()
    const { run, calls } = host()
    const result = await bootstrapBedrock(options(root, run, { model: MODEL }))
    expect(failed(result)).toEqual([])
    expect(result.written).toBe(true)
    expect(readFileSync(join(root, '.env'), 'utf8')).toBe(
      SETTINGS.replace('MILO_MODEL=\n', `MILO_MODEL=${MODEL}\n`).replace(
        'MILO_MODEL_PROVIDER=\n',
        'MILO_MODEL_PROVIDER=bedrock-runtime\n'
      )
    )
    expect(result.changes.map((change) => change.key).sort()).toEqual(['MILO_MODEL', 'MILO_MODEL_PROVIDER'])
    // Every AWS call is a read: the caller's identity, the credentials' expiry, the CLI Region and the profile.
    const awsCalls = calls.filter((call) => call.startsWith('aws '))
    expect(awsCalls.map((call) => call.split(' ').slice(1, 3).join(' ')).sort()).toEqual([
      'bedrock get-inference-profile',
      'configure export-credentials',
      'configure get',
      'sts get-caller-identity',
    ])
    const text = report(result)
    expect(text).toContain('MILO_MODEL_PROVIDER')
    expect(text).toContain('.milo/admin-token')
    expect(text).toContain('2026-12-08T12:00:00+00:00')
    expect(text).not.toContain(SECRET)

    const again = await bootstrapBedrock(options(root, host().run, { model: MODEL }))
    expect(again.changes).toEqual([])
    expect(again.written).toBe(false)
  })

  it('keeps .env byte for byte when the inference profile is inactive or cannot be confirmed', async () => {
    for (const profile of [
      JSON.stringify({ inferenceProfileId: MODEL, status: 'INACTIVE' }),
      new Error('An error occurred (AccessDeniedException) when calling the GetInferenceProfile operation'),
    ]) {
      const root = repository()
      const { run } = host({
        [`aws bedrock get-inference-profile --inference-profile-identifier ${MODEL} --region ap-northeast-1 --output json`]:
          profile,
      })
      const result = await bootstrapBedrock(options(root, run, { model: MODEL }))
      expect(failed(result)).toEqual(['Model'])
      expect(result.written).toBe(false)
      expect(readFileSync(join(root, '.env'), 'utf8')).toBe(SETTINGS)
      expect(report(result)).toContain('nothing was changed')
    }
  })

  it('changes nothing when the credentials, their copy or the Docker engine fail', async () => {
    const cases: [Record<string, Answer>, string][] = [
      [
        { 'aws sts get-caller-identity --output json': new Error('Unable to locate credentials') },
        'AWS credentials',
      ],
      [
        { 'aws configure export-credentials --format process --output json': new Error('Invalid choice') },
        'Credential copy',
      ],
      [
        {
          'docker info --format {{.Architecture}}|{{.OSType}}|{{json .SecurityOptions}}': new Error(
            'Cannot connect to the Docker daemon'
          ),
        },
        'Docker',
      ],
      [{ 'rustc --version in server': new Error('spawn rustc ENOENT') }, 'Rust'],
      // Another release than the declared one, older or newer.
      [{ 'rustc --version in server': 'rustc 1.100.0 (0123456789 2026-01-01)\n' }, 'Rust'],
      [{ 'rustc --version in server': `rustc ${RUST_VERSION}0 (0123456789 2026-01-01)\n` }, 'Rust'],
    ]
    for (const [overrides, name] of cases) {
      const root = repository()
      const result = await bootstrapBedrock(options(root, host(overrides).run, { model: MODEL }))
      expect(failed(result)).toEqual([name])
      expect(readFileSync(join(root, '.env'), 'utf8')).toBe(SETTINGS)
    }
  })

  it('asks for bun run setup and bun run tools:prepare without creating anything', async () => {
    const root = repository(null)
    rmSync(toolsCheckout(root), { recursive: true })
    const result = await bootstrapBedrock(options(root, host().run, { model: MODEL }))
    expect(failed(result).sort()).toEqual(['Local settings', 'Pinned tools'])
    expect(result.written).toBe(false)
    expect(existsSync(join(root, '.env'))).toBe(false)
    expect(report(result)).toMatch(/bun run setup[\s\S]*bun run tools:prepare/)
  })

  it('reports what it would change in a dry run and writes nothing', async () => {
    const root = repository()
    const result = await bootstrapBedrock(options(root, host().run, { model: MODEL, dryRun: true }))
    expect(failed(result)).toEqual([])
    expect(result.written).toBe(false)
    expect(result.changes.length).toBe(2)
    expect(readFileSync(join(root, '.env'), 'utf8')).toBe(SETTINGS)
    expect(report(result)).toContain('without --dry-run')
  })

  it('writes the Region only when one is given, and checks the model where local:up will call it', async () => {
    const root = repository(SETTINGS.replace('MILO_MODEL_REGION=\n', 'MILO_MODEL_REGION=us-east-1\n'))
    const profileIn = (region: string) =>
      `aws bedrock get-inference-profile --inference-profile-identifier ${OTHER} --region ${region} --output json`
    const configured = host({ [profileIn('us-east-1')]: JSON.stringify({ status: 'ACTIVE' }) })
    const result = await bootstrapBedrock(options(root, configured.run, { model: OTHER }))
    expect(failed(result)).toEqual([])
    expect(result.region).toBe('us-east-1')
    expect(configured.calls).not.toContain('aws configure get region')
    expect(result.changes.map((change) => change.key)).not.toContain('MILO_MODEL_REGION')

    const given = host({ [profileIn('us-west-2')]: JSON.stringify({ status: 'ACTIVE' }) })
    const moved = await bootstrapBedrock(options(root, given.run, { model: OTHER, region: 'us-west-2' }))
    expect(failed(moved)).toEqual([])
    expect(readFileSync(join(root, '.env'), 'utf8')).toContain('MILO_MODEL_REGION=us-west-2\n')
    expect(readFileSync(join(root, '.env'), 'utf8')).not.toContain('us-east-1')

    const nowhere = repository()
    const none = await bootstrapBedrock(
      options(nowhere, host({ 'aws configure get region': new Error('') }).run, { model: MODEL })
    )
    expect(failed(none)).toEqual(['Model Region'])
    expect(readFileSync(join(nowhere, '.env'), 'utf8')).toBe(SETTINGS)
  })

  it('replaces a key-based model name with the default profile and rejects a model that is no OpenAI profile', async () => {
    const root = repository(SETTINGS.replace('MILO_MODEL=\n', 'MILO_MODEL=gpt-6.1\n'))
    const result = await bootstrapBedrock(options(root, host().run))
    expect(result.model).toBe(MODEL)
    expect(result.changes).toContainEqual({ key: 'MILO_MODEL', from: 'gpt-6.1', to: MODEL })
    expect(report(result)).toContain(`MILO_MODEL: gpt-6.1 -> ${MODEL}`)

    const other = repository()
    const { run, calls } = host()
    const rejected = await bootstrapBedrock(options(other, run, { model: 'anthropic.claude-model' }))
    expect(failed(rejected)).toEqual(['Model'])
    expect(calls.some((call) => call.includes('get-inference-profile'))).toBe(false)
  })

  it('warns about host limits on the runtime sandbox without changing them', async () => {
    const root = repository()
    const { run, calls } = host({
      'docker info --format {{.Architecture}}|{{.OSType}}|{{json .SecurityOptions}}':
        'x86_64|linux|["name=apparmor","name=seccomp,profile=builtin"]\n',
    })
    const kernel = (name: string) =>
      name === 'kernel/apparmor_restrict_unprivileged_userns' ? '1' : undefined
    const result = await bootstrapBedrock(options(root, run, { model: MODEL, kernel }))
    const warned = result.checks.filter((check) => check.status === 'warn')
    expect(warned.map((check) => check.name).sort()).toEqual([
      'ARM64 images',
      'Docker AppArmor',
      'User namespaces',
    ])
    expect(warned.map((check) => check.detail).join(' ')).toContain('MILO_LOCAL_SANDBOX=unconfined')
    expect(calls.some((call) => call.includes('sysctl'))).toBe(false)
    // Warnings do not stop the Bedrock keys, and an opted-in sandbox drops the Docker AppArmor warning.
    expect(result.written).toBe(true)
    expect(readFileSync(join(root, '.env'), 'utf8')).toContain('MILO_LOCAL_SANDBOX=\n')

    const unconfined = repository(
      SETTINGS.replace('MILO_LOCAL_SANDBOX=\n', 'MILO_LOCAL_SANDBOX=unconfined\n')
    )
    const opted = await bootstrapBedrock(options(unconfined, run, { model: MODEL }))
    expect(opted.checks.map((check) => check.name)).not.toContain('Docker AppArmor')
  })

  it('updates an existing key in place and appends a missing one, leaving other lines as they were', () => {
    expect(
      updateSettings('# note\nA=1\nMILO_MODEL=old\n', { MILO_MODEL: 'new', MILO_MODEL_PROVIDER: 'x' })
    ).toBe('# note\nA=1\nMILO_MODEL=new\nMILO_MODEL_PROVIDER=x\n')
    expect(updateSettings('', { A: '1' })).toBe('A=1\n')
  })
})
