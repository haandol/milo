// `bun run local:bedrock` prepares a local installation whose only AWS service is Amazon Bedrock: it checks, with
// read-only calls, that the caller's AWS credentials reach the work model's inference profile in its Region and
// that the host can start the local services, then sets only the Bedrock keys of `.env`
// (MILO_MODEL_PROVIDER, MILO_MODEL and, when `--region` is given, MILO_MODEL_REGION) and prints what it changed
// and the next steps. Every other setting, secret and token is left as it is; a failed check changes nothing.
// It never changes host settings or AWS resources.
import { execFile, spawnSync } from 'node:child_process'
import { existsSync, readFileSync, writeFileSync } from 'node:fs'
import { join, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { parseArgs, parseEnv } from 'node:util'
import { DEFAULT_MODEL, OPENAI_PROFILE } from '../packages/infra/src/config.js'
import { GO_VERSION } from './cloud/build-go.mjs'
import { REGION_NAME } from './cloud/common.mjs'
import { inferenceProfileProblem } from './cloud/deploy/checks.mjs'
import { toolsCheckout } from './tools-lock.mjs'

/** Runs a program without a shell and answers its standard output; rejects with `stderr` when it fails. */
export type Run = (program: string, args: readonly string[]) => Promise<string>

export interface BootstrapOptions {
  /** The repository root, which holds `.env`, `.milo/` and `tools.lock.json`. */
  root: string
  /** The inference profile to use; the configured one, else the harness default, when absent. */
  model?: string
  /** The model's Region; the configured MILO_MODEL_REGION, else the AWS CLI's Region, when absent. */
  region?: string
  /** Report the checks and the changes without writing `.env`. */
  dryRun?: boolean
  run: Run
  /** A host kernel setting under `/proc/sys`, such as `kernel/apparmor_restrict_unprivileged_userns`. */
  kernel: (name: string) => string | undefined
  platform: NodeJS.Platform
}

export type Status = 'ok' | 'warn' | 'fail'
export interface Check {
  name: string
  status: Status
  detail: string
}
export interface Change {
  key: string
  from: string | undefined
  to: string
}
export interface Bootstrap {
  checks: Check[]
  changes: Change[]
  /** Whether no check failed. */
  passed: boolean
  /** Whether this was a dry run, which never writes `.env`. */
  dryRun: boolean
  /** Whether `.env` was written: every check passed, something changed and this was no dry run. */
  written: boolean
  model: string
  region: string
  /** When the copied credentials expire, as the AWS CLI reports it; absent for credentials without one. */
  expires?: string
}

/** A `go1.<minor>[.<patch>]` version as its minor and patch numbers; zero for an unreadable version. */
function goRelease(version: string): [number, number] {
  const match = /^go1\.(\d+)(?:\.(\d+))?/.exec(version)
  return [Number(match?.[1] ?? 0), Number(match?.[2] ?? 0)]
}

/** The Go release the runtime is built with, from the release toolchain (`GO_VERSION`, server/go.mod's). */
const GO_RELEASE = goRelease(GO_VERSION)

/** The `.env` values, by key; empty when there is no `.env`. */
function settings(root: string): Record<string, string | undefined> {
  const path = join(root, '.env')
  return existsSync(path) ? parseEnv(readFileSync(path, 'utf8')) : {}
}

/** The last non-empty line a failed command wrote to its standard error, cut short. */
function reason(error: unknown): string {
  const text = String((error as { stderr?: unknown }).stderr ?? (error as Error).message ?? '')
  const line =
    text
      .split('\n')
      .map((part) => part.trim())
      .filter(Boolean)
      .at(-1) ?? 'failed'
  return line.length > 200 ? line.slice(0, 200) + '…' : line
}

/**
 * The model's Region as `bun run local up` reads it for the Bedrock-backed runtime: MILO_MODEL_REGION, else the
 * AWS CLI's Region (`aws configure get region`); empty when neither is set.
 */
export async function modelRegion(configured: string | undefined, run: Run): Promise<string> {
  if (configured) return configured
  return (await run('aws', ['configure', 'get', 'region']).catch(() => '')).trim()
}

/** `.env` with `values` set in place: an existing key's first line is rewritten, a missing key appended. */
export function updateSettings(text: string, values: Record<string, string>): string {
  const lines = text.length === 0 ? [] : text.replace(/\n$/, '').split('\n')
  for (const [key, value] of Object.entries(values)) {
    const index = lines.findIndex((line) => line.trimStart().startsWith(`${key}=`))
    if (index === -1) lines.push(`${key}=${value}`)
    else lines[index] = `${key}=${value}`
  }
  return lines.join('\n') + '\n'
}

/** The host's external reads, started before the checks that report them. */
interface HostReads {
  /** `go env GOVERSION`; undefined when it fails. */
  go: Promise<string | undefined>
  /** `docker info`; the error when it fails. */
  docker: Promise<unknown>
}

async function hostChecks(
  options: BootstrapOptions,
  configured: Record<string, string | undefined>,
  reads: HostReads
) {
  const { root, run, kernel, platform } = options
  const checks: Check[] = []
  checks.push(
    existsSync(join(root, '.env'))
      ? { name: 'Local settings', status: 'ok', detail: '.env exists' }
      : { name: 'Local settings', status: 'fail', detail: 'no .env: use bun run setup first' }
  )
  // The runtime image takes the checkout of the locked writer plugins as a named build context.
  const tools = toolsCheckout(root)
  checks.push(
    existsSync(tools)
      ? { name: 'Pinned tools', status: 'ok', detail: tools }
      : { name: 'Pinned tools', status: 'fail', detail: `${tools} is missing: use bun run tools:prepare` }
  )
  // `bun run local up` builds the runtime's Go executables before it builds the image.
  const go = await reads.go
  // server/go.mod requires this release, so an older local toolchain cannot build the runtime.
  const [minor, patch] = goRelease(go?.trim() ?? '')
  checks.push(
    minor > GO_RELEASE[0] || (minor === GO_RELEASE[0] && patch >= GO_RELEASE[1])
      ? { name: 'Go', status: 'ok', detail: go!.trim() }
      : {
          name: 'Go',
          status: 'fail',
          detail: `${go?.trim() || 'not found'}: bun run local:up builds the runtime with ${GO_VERSION.slice(2)}`,
        }
  )
  const docker = await reads.docker
  if (typeof docker !== 'string') {
    checks.push({
      name: 'Docker',
      status: 'fail',
      detail: `the Docker engine is not reachable: ${reason(docker)}`,
    })
    return checks
  }
  const [architecture = '', os = '', security = '[]'] = docker.trim().split('|')
  const compose = await run('docker', ['compose', 'version', '--short']).catch(() => undefined)
  checks.push(
    compose
      ? { name: 'Docker', status: 'ok', detail: `${os}/${architecture} engine, Compose ${compose.trim()}` }
      : { name: 'Docker', status: 'fail', detail: 'Docker Compose v2 (docker compose) is not available' }
  )
  if (!['arm64', 'aarch64'].includes(architecture))
    checks.push({
      name: 'ARM64 images',
      status: 'warn',
      detail:
        `the engine is ${architecture || 'of an unknown architecture'}; the Code Runtime image is linux/arm64 and ` +
        'runs here only through ARM64 emulation, which Milo does not support for builds and verification',
    })
  const sandbox = configured.MILO_LOCAL_SANDBOX === 'unconfined'
  if (security.includes('name=apparmor') && !sandbox)
    checks.push({
      name: 'Docker AppArmor',
      status: 'warn',
      detail:
        "Docker's AppArmor profile stops bubblewrap's mounts in the runtime container: set " +
        'MILO_LOCAL_SANDBOX=unconfined in .env so bun run local adds compose.unconfined.yaml to the runtime only',
    })
  if (platform !== 'linux') {
    checks.push({
      name: 'User namespaces',
      status: 'ok',
      detail: `not read on ${platform}: the Docker VM's kernel decides; bun run test:runtime shows it`,
    })
    return checks
  }
  const blocked: string[] = []
  if (kernel('kernel/apparmor_restrict_unprivileged_userns') === '1')
    blocked.push('kernel.apparmor_restrict_unprivileged_userns=1')
  if (kernel('kernel/unprivileged_userns_clone') === '0') blocked.push('kernel.unprivileged_userns_clone=0')
  if (kernel('user/max_user_namespaces') === '0') blocked.push('user.max_user_namespaces=0')
  checks.push(
    blocked.length === 0
      ? {
          name: 'User namespaces',
          status: 'ok',
          detail: 'the host kernel allows unprivileged user namespaces',
        }
      : {
          name: 'User namespaces',
          status: 'warn',
          detail:
            `${blocked.join(', ')} stops the runtime's isolated checks (readiness tool_unavailable). ` +
            'This command never changes host settings: an administrator allows them ' +
            '(for example sysctl -w kernel.apparmor_restrict_unprivileged_userns=0) and sets ' +
            'MILO_LOCAL_SANDBOX=unconfined in .env (docs/development.md)',
        }
  )
  return checks
}

/** Run the checks and, when every one passes, set the Bedrock keys of `.env`. */
export async function bootstrapBedrock(options: BootstrapOptions): Promise<Bootstrap> {
  const { root, run } = options
  const configured = settings(root)
  const aws = async (...parts: string[]) =>
    JSON.parse((await run('aws', [...parts, '--output', 'json'])) || 'null')
  // The independent reads run at once; each check still reports in its place, and the model's own check waits
  // for its Region.
  const reads: HostReads = {
    go: run('go', ['env', 'GOVERSION']).catch(() => undefined),
    docker: run('docker', [
      'info',
      '--format',
      '{{.Architecture}}|{{.OSType}}|{{json .SecurityOptions}}',
    ]).catch((error: unknown) => error),
  }
  const identityRead = aws('sts', 'get-caller-identity').catch((error: unknown) => error)
  const exportedRead = aws('configure', 'export-credentials', '--format', 'process').catch(() => undefined)
  const regionRead = (async () => options.region ?? (await modelRegion(configured.MILO_MODEL_REGION, run)))()
  const checks = await hostChecks(options, configured, reads)

  const identity = await identityRead
  checks.push(
    identity && typeof identity === 'object' && 'Arn' in identity
      ? {
          name: 'AWS credentials',
          status: 'ok',
          detail: `${(identity as { Arn: string }).Arn} in account ${(identity as { Account: string }).Account}`,
        }
      : {
          name: 'AWS credentials',
          status: 'fail',
          detail: `sts get-caller-identity failed: ${reason(identity)}`,
        }
  )
  // `bun run local up` copies these credentials for the runtime's supervisor; only the expiry is read here.
  let expires: string | undefined
  const exported = await exportedRead
  if (exported && typeof exported === 'object') {
    expires = typeof exported.Expiration === 'string' ? exported.Expiration : undefined
    checks.push({
      name: 'Credential copy',
      status: 'ok',
      detail: expires
        ? `bun run local:up can copy them; they expire at ${expires}`
        : 'bun run local:up can copy them; the AWS CLI reports no expiry',
    })
  } else
    checks.push({
      name: 'Credential copy',
      status: 'fail',
      detail:
        'aws configure export-credentials failed: bun run local:up needs AWS CLI v2 to copy these credentials',
    })

  const region = await regionRead
  const model =
    options.model ??
    (OPENAI_PROFILE.test(configured.MILO_MODEL ?? '') ? configured.MILO_MODEL! : DEFAULT_MODEL)
  const regionValid = REGION_NAME.test(region)
  const modelValid = OPENAI_PROFILE.test(model)
  if (!regionValid)
    checks.push({
      name: 'Model Region',
      status: 'fail',
      detail: region
        ? `${region} is not an AWS Region`
        : 'no Region: pass --region, or set MILO_MODEL_REGION or an AWS CLI Region',
    })
  if (!modelValid)
    checks.push({
      name: 'Model',
      status: 'fail',
      detail: `${model} is not a Bedrock inference profile of an OpenAI model, such as ${DEFAULT_MODEL}`,
    })
  if (regionValid && modelValid) {
    const problem = await inferenceProfileProblem({ aws, region, model })
    checks.push(
      problem
        ? {
            name: 'Model',
            status: 'fail',
            detail:
              `${region} cannot serve ${problem}, or these credentials cannot confirm it ` +
              '(bedrock:GetInferenceProfile): choose another --model or --region',
          }
        : { name: 'Model', status: 'ok', detail: `${model} is active in ${region}` }
    )
  }

  const wanted: Record<string, string> = { MILO_MODEL_PROVIDER: 'bedrock-runtime', MILO_MODEL: model }
  if (options.region !== undefined) wanted.MILO_MODEL_REGION = options.region
  const changes = Object.entries(wanted)
    .filter(([key, value]) => configured[key] !== value)
    .map(([key, to]) => ({ key, from: configured[key], to }))
  const passed = checks.every((check) => check.status !== 'fail')
  const dryRun = Boolean(options.dryRun)
  const written = passed && changes.length > 0 && !dryRun
  if (written) {
    const path = join(root, '.env')
    writeFileSync(path, updateSettings(readFileSync(path, 'utf8'), wanted))
  }
  return { checks, changes, passed, dryRun, written, model, region, expires }
}

/** The report of a bootstrap: each check, what changed or would change, and the next steps. */
export function report(result: Bootstrap): string {
  const { passed } = result
  const mark = { ok: 'ok  ', warn: 'warn', fail: 'FAIL' } as const
  const lines = result.checks.map((check) => `${mark[check.status]}  ${check.name}: ${check.detail}`)
  const shown = (value: string | undefined) => (value ? value : '(unset)')
  lines.push('')
  if (result.changes.length === 0) lines.push('.env already selects this Bedrock model; nothing changed.')
  else {
    const verb = result.written ? 'Changed' : 'Would change'
    lines.push(`${verb} in .env (no other setting, secret or token):`)
    for (const change of result.changes) lines.push(`  ${change.key}: ${shown(change.from)} -> ${change.to}`)
    if (!result.written)
      lines.push(result.dryRun && passed ? '  (dry run: .env was not written)' : '  .env was not written.')
  }
  if (!passed) {
    lines.push('', 'Fix the FAIL lines and run this command again; nothing was changed.')
    return lines.join('\n') + '\n'
  }
  lines.push('', 'Next:')
  if (!result.written && result.changes.length > 0) lines.push('  Run this command again without --dry-run.')
  lines.push(
    '  bun run local:up   # DynamoDB Local, the object store, the Code Runtime; copies the current AWS credentials for it',
    '  bun run dev        # Go API and local Worker',
    '  (or bun run local:app alone: all of these as containers, docs/local.md)',
    '  Have your own screen built from SPEC.md, or let the installation plugin prepare a repository; the token is in .milo/admin-token.',
    '  Connect a GitHub or CodeCommit test repository, never a production one, and create a request.',
    '  A CodeCommit repository needs its origins in MILO_PROVIDER_ORIGINS (docs/local.md).'
  )
  if (result.expires)
    lines.push(
      `  The credentials expire at ${result.expires}; use bun run local:up (or bun run local:app) again after that.`
    )
  return lines.join('\n') + '\n'
}

/** Runs a program with the AWS CLI's pager off, answering its standard output. */
const run: Run = (program, args) =>
  new Promise((done, fail) => {
    execFile(
      program,
      args,
      { encoding: 'utf8', timeout: 60_000, env: { ...process.env, AWS_PAGER: '' } },
      (error, stdout, stderr) => (error ? fail(Object.assign(error, { stderr })) : done(stdout))
    )
  })

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const { values } = parseArgs({
    options: {
      model: { type: 'string' },
      region: { type: 'string' },
      'dry-run': { type: 'boolean', default: false },
      up: { type: 'boolean', default: false },
    },
  })
  const root = fileURLToPath(new URL('..', import.meta.url))
  const dryRun = values['dry-run']
  const result = await bootstrapBedrock({
    root,
    model: values.model,
    region: values.region,
    dryRun,
    run,
    kernel: (name) => {
      try {
        return readFileSync(`/proc/sys/${name}`, 'utf8').trim()
      } catch {
        return undefined
      }
    },
    platform: process.platform,
  })
  process.stdout.write(report(result))
  if (!result.passed) process.exitCode = 1
  else if (values.up && !dryRun)
    process.exitCode = spawnSync('bun', ['run', 'local:up'], { cwd: root, stdio: 'inherit' }).status ?? 1
}
