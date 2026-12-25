// `pnpm local [--app] <docker compose arguments>` runs Docker Compose on compose.yaml for the local installation.
// Without `--app` it is the development services `pnpm dev` works with: DynamoDB Local, the object store and the
// development Code Runtime. With `--app` it adds the `app` profile, the full local stack in containers
// (`pnpm local:app`): the table and bucket preparation, the API, the console and the worker, on the same build as
// the runtime.
import { execFileSync, spawn } from 'node:child_process'
import { once } from 'node:events'
import { existsSync, lstatSync, readFileSync, writeFileSync } from 'node:fs'
import { join } from 'node:path'
import { requireArm64 } from './architecture.mjs'
import {
  DEVELOPMENT_COMMANDS,
  LOCAL_APP_COMMANDS,
  buildDevelopmentExecutables,
  executablesRevision,
} from './cloud/build-go.mjs'
import { toolsCheckout } from './tools-lock.mjs'

/** `.env` values, for the settings this wrapper reads itself. */
function localSettings(): Record<string, string> {
  if (!existsSync('.env')) return {}
  return Object.fromEntries(
    readFileSync('.env', 'utf8')
      .split('\n')
      .map((line) => /^([A-Z0-9_]+)=(.*)$/.exec(line.trim()))
      .filter((match): match is RegExpExecArray => match !== null)
      .map((match) => [match[1]!, match[2]!])
  )
}

const settings = localSettings()
const setting = (name: string) => process.env[name] ?? settings[name]
const app = process.argv[2] === '--app'
const args = process.argv.slice(app ? 3 : 2)
const builds = ['up', 'build', 'run', 'create'].includes(args[0] ?? '')
/** The private files the full stack's containers mount; `pnpm run setup` creates each. */
const PRIVATE_FILES = ['data-key', 'runtime-token', 'admin-token', 'model-secret.json']
if (app && builds) {
  requireArm64()
  // Only whether each is a regular file is read, never what it holds; a missing one would be mounted as nothing.
  const missing = PRIVATE_FILES.filter((name) => {
    try {
      return !lstatSync(join('.milo', name)).isFile()
    } catch {
      return true
    }
  })
  if (missing.length > 0)
    throw new Error(`Missing .milo/${missing.join(', .milo/')}; run pnpm run setup first`)
}
// A Bedrock-backed local runtime gets the caller's current short-lived credentials and a Region, written only
// for its supervisor. They expire with the session; running `pnpm local up` again refreshes them.
if (args[0] === 'up' && setting('MILO_MODEL_PROVIDER') === 'bedrock-runtime') {
  const credentials = execFileSync('aws', ['configure', 'export-credentials', '--format', 'env-no-export'], {
    encoding: 'utf8',
    stdio: ['ignore', 'pipe', 'inherit'],
  })
  // The model's Region is the installation's choice; without one the caller's AWS CLI Region is used.
  const region =
    setting('MILO_MODEL_REGION') ||
    execFileSync('aws', ['configure', 'get', 'region'], { encoding: 'utf8' }).trim()
  if (!region) throw new Error('Set MILO_MODEL_REGION or an AWS CLI Region for the Bedrock-backed runtime')
  writeFileSync('.milo/runtime-aws.env', `${credentials}AWS_REGION=${region}\n`, { mode: 0o600 })
}

// The local images take their Go executables from the working tree, built here with the release's settings and
// flags; a command that may build an image gets them current first. The full stack also takes the built console,
// built as `pnpm build` builds it (the console resolves @milo/core to its built output), and binds its control
// services to this build's runtime: the runtime image's revision and the revision the API and the worker expect
// are both the digest of these executables, so a runtime of another build refuses them.
let revision: string | undefined
if (builds) {
  const executables = buildDevelopmentExecutables(undefined, app ? LOCAL_APP_COMMANDS : DEVELOPMENT_COMMANDS)
  if (app) {
    execFileSync('pnpm', ['exec', 'tsc', '-b', 'packages/core'], { stdio: 'inherit' })
    execFileSync('pnpm', ['--filter', '@milo/web', 'build'], { stdio: 'inherit' })
    revision = executablesRevision(executables)
  }
}

// Hosts whose Docker profile stops bubblewrap opt into the runtime-only override.
const files =
  setting('MILO_LOCAL_SANDBOX') === 'unconfined'
    ? ['-f', 'compose.yaml', '-f', 'compose.unconfined.yaml']
    : []
// Match private bind-mounted credentials to the current local user without changing their permissions. The
// runtime image takes the locked tools' checkout as its `milo-tools` build context.
const child = spawn('docker', ['compose', ...files, ...args], {
  stdio: 'inherit',
  env: {
    ...process.env,
    MILO_TOOLS_CONTEXT: toolsCheckout(),
    MILO_LOCAL_UID: process.env.MILO_LOCAL_UID ?? String(process.getuid?.() ?? 1000),
    MILO_LOCAL_GID: process.env.MILO_LOCAL_GID ?? String(process.getgid?.() ?? 1000),
    ...(app ? { COMPOSE_PROFILES: 'app' } : {}),
    ...(revision ? { MILO_LOCAL_REVISION: revision } : {}),
  },
})
const [code] = await once(child, 'exit')
process.exitCode = typeof code === 'number' ? code : 1
