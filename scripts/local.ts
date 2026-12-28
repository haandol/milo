// `bun run local [--app] <docker compose arguments>` runs Docker Compose on compose.yaml for the local installation.
// Without `--app` it is the development services `bun run dev` works with: DynamoDB Local, the object store and the
// development Code Runtime. With `--app` it adds the `app` profile, the full local stack in containers
// (`bun run local:app`): the table and bucket preparation, the API, the place of the user's own screen and the worker, on the same build as
// the runtime. With `--gate` the runtime is the native gate's (`bun run test:runtime`, compose.gate.yaml), and with
// `--flow` that of the delivery flows (`bun run test:flow`, compose.flow.yaml).
import { execFileSync, spawn } from 'node:child_process'
import { once } from 'node:events'
import { existsSync, lstatSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs'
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
const flow = process.argv[2] === '--flow'
const gate = flow || process.argv[2] === '--gate'
const args = process.argv.slice(app || gate ? 3 : 2)
const builds = ['up', 'build', 'run', 'create'].includes(args[0] ?? '')
/** The private files the full stack's containers mount; `bun run setup` creates each. */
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
    throw new Error(`Missing .milo/${missing.join(', .milo/')}; use bun run setup first`)
}
// A Bedrock-backed local runtime gets the caller's current short-lived credentials and a Region, written only
// for its supervisor. They expire with the session; running `bun run local up` again refreshes them.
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
// flags; a command that may build an image gets them current first. The full stack also serves the user's own
// screen from .milo/web, a directory that is empty until there is one, and binds its control services to this
// build's runtime: the runtime image's revision and the revision the API and the worker expect
// are both the digest of these executables, so a runtime of another build refuses them.
let revision: string | undefined
if (builds) {
  const executables = buildDevelopmentExecutables(undefined, app ? LOCAL_APP_COMMANDS : DEVELOPMENT_COMMANDS)
  if (app) {
    mkdirSync('.milo/web', { recursive: true })
    revision = executablesRevision(executables)
  }
}

// Hosts whose Docker profile stops bubblewrap opt into the runtime-only override.
const files = [
  'compose.yaml',
  ...(gate ? ['compose.gate.yaml'] : []),
  ...(setting('MILO_LOCAL_SANDBOX') === 'unconfined'
    ? ['compose.unconfined.yaml', ...(gate ? ['compose.gate.unconfined.yaml'] : [])]
    : []),
  ...(flow ? ['compose.flow.yaml'] : []),
].flatMap((file) => ['-f', file])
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
