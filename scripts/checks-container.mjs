// How `bun run verify` carries out its checks: directly on an ARM64 Linux machine that has every tool they need, as
// the CI's build host does, and otherwise in linux/arm64 containers (compose.checks.yaml) that judge a copy of the
// working tree. The decision is the machine's, made once per run before any check starts.
import { spawn, spawnSync } from 'node:child_process'
import { createHash } from 'node:crypto'
import {
  copyFileSync,
  lstatSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  readdirSync,
  readlinkSync,
  rmSync,
  symlinkSync,
  utimesSync,
} from 'node:fs'
import { pipeline } from 'node:stream/promises'
import { basename, dirname, join } from 'node:path'
import { setting } from './settings.mjs'
import { toolsCheckout } from './tools-lock.mjs'

const manifest = (root) => JSON.parse(readFileSync(join(root, 'package.json'), 'utf8'))
const goVersion = (root) => /^go (\d+\.\d+\.\d+)$/m.exec(readFileSync(join(root, 'server/go.mod'), 'utf8'))[1]

/** What a command prints, or null when it is missing or fails. */
function answer(command, args, env = process.env) {
  const result = spawnSync(command, args, { env, encoding: 'utf8', stdio: ['ignore', 'pipe', 'ignore'] })
  return result.error || result.status !== 0 ? null : result.stdout.trim()
}

/**
 * Why this machine cannot run the checks directly, one sentence per condition it does not meet; none when it can.
 * A tool the repository declares a version of must have that version.
 */
export function unmetConditions(root, { platform = process.platform, tool = answer } = {}) {
  if (platform !== 'linux')
    return [`the checks need Linux and this machine runs ${platform === 'darwin' ? 'macOS' : platform}`]
  const unmet = []
  const pinned = (name, found, version) => {
    if (found !== version) unmet.push(`${name} is ${found ? found : 'missing'}, not ${version}`)
  }
  pinned('Bun', tool('bun', ['--version']), manifest(root).engines.bun)
  pinned('Go', tool('go', ['env', 'GOVERSION'])?.replace(/^go/, ''), goVersion(root))
  if (tool('git', ['--version']) === null) unmet.push('Git is missing')
  // The sandbox runs the two at these paths (server/internal/runtime/sandbox).
  if (tool('/usr/bin/bwrap', ['--version']) === null) unmet.push('/usr/bin/bwrap (bubblewrap) is missing')
  if (tool('/usr/bin/unshare', ['--version']) === null) unmet.push('/usr/bin/unshare (util-linux) is missing')
  return unmet
}

/**
 * Copy the working tree of `root` into the new directory `target`: the files Git tracks and the new ones it does
 * not ignore, as they are now. A file Git ignores is never copied, and the repository is only read.
 */
export function copyWorkingTree(root, target) {
  const listed = spawnSync('git', ['ls-files', '-z', '--cached', '--others', '--exclude-standard'], {
    cwd: root,
    encoding: 'utf8',
    maxBuffer: 64 * 1024 * 1024,
  })
  if (listed.error || listed.status !== 0)
    throw new Error(`Git cannot list the working tree: ${listed.error?.message ?? listed.stderr.trim()}`)
  for (const path of new Set(listed.stdout.split('\0').filter(Boolean))) {
    const from = join(root, path)
    // A tracked file deleted from the working tree is still listed.
    const stat = lstatSync(from, { throwIfNoEntry: false })
    if (!stat || !(stat.isFile() || stat.isSymbolicLink())) continue
    const to = join(target, path)
    mkdirSync(dirname(to), { recursive: true })
    if (stat.isSymbolicLink()) symlinkSync(readlinkSync(from), to)
    else {
      copyFileSync(from, to)
      utimesSync(to, contentTime(to), contentTime(to))
    }
  }
  for (const path of readdirSync(target, { recursive: true }))
    if (lstatSync(join(target, path)).isDirectory()) utimesSync(join(target, path), COPIED, COPIED)
}
/** The copy's directories' time, and the first of its files' times, in seconds: the past. */
const COPIED = 1_000_000_000
/**
 * A file's modification time in the copy, which its content alone decides. `go test` answers a package whose files
 * keep their size and time from its cache, so a copy as new as the run would run every test every time.
 */
const contentTime = (path) =>
  COPIED + (createHash('sha256').update(readFileSync(path)).digest().readUInt32BE() % 500_000_000)

/** The check image's build arguments, each read from the file of `root` that declares it. */
export async function imageSettings(root) {
  const { BASES, TOOLCHAINS } = await import(join(root, 'packages/infra/src/toolchains.ts'))
  return {
    MILO_CHECKS_BASE_IMAGE: BASES.runtime.at(-1),
    MILO_CHECKS_GO_URL: TOOLCHAINS.go.url,
    MILO_CHECKS_GO_SHA256: TOOLCHAINS.go.sha256,
    MILO_CHECKS_BUN_URL: TOOLCHAINS.bun.url,
    MILO_CHECKS_BUN_SHA256: TOOLCHAINS.bun.sha256,
  }
}

/**
 * Where the check container takes Go modules from: this machine's own setting, since a network that blocks Go's
 * default proxy blocks it in the container too. An address that carries a credential is not passed.
 */
export function moduleProxy(environment = process.env, tool = answer) {
  const proxy = environment.GOPROXY ?? tool('go', ['env', 'GOPROXY']) ?? ''
  return proxy.includes('@') ? '' : proxy
}

const SERVICES = ['checks', 'dynamodb-test', 'objects']
const CACHE_VOLUME = 'milo-checks-cache'
/** The checks whose isolation Docker's default confinement can stop. */
const ISOLATION = ['server:verify', 'test:runtime', 'test:flow']

/**
 * The containers of one run of the checks. `start` copies the working tree into them and prepares it, `run` runs
 * one check, `reason` says what stopped a failed one, and `close` removes everything but the caches.
 */
export class CheckContainers {
  constructor(root) {
    this.root = root
    mkdirSync(join(root, '.milo'), { recursive: true, mode: 0o700 })
    this.tree = mkdtempSync(join(root, `.milo/checks-${process.pid}-`))
    this.project = basename(this.tree).toLowerCase().replace('checks-', 'milo-checks-')
    // Apart from the local stack's `milo-agentcore:local`.
    this.image = `milo-agentcore:${this.project}`
    this.unconfined = setting(root, 'MILO_LOCAL_SANDBOX') === 'unconfined'
  }

  /** Whether `command`, run in the copied tree with none of the machine's Milo or Compose settings, succeeds. */
  async #run(command, args, stdio = 'inherit') {
    const child = spawn(command, args, { cwd: this.tree, env: this.environment, stdio })
    return await new Promise((done) => {
      child.once('error', () => done(false))
      child.once('exit', (code) => done(code === 0))
    })
  }
  #compose(...args) {
    return this.#run('docker', ['compose', ...args])
  }
  #inside(...command) {
    return this.#compose('exec', '-T', 'checks', ...command)
  }

  async start() {
    const engine = answer('docker', ['version', '--format', '{{.Server.Os}}/{{.Server.Arch}}'])
    if (engine !== 'linux/arm64')
      throw new Error(
        engine
          ? `Docker runs ${engine} containers here; the checks need linux/arm64`
          : 'Docker is not running or not installed'
      )
    copyWorkingTree(this.root, this.tree)
    this.environment = {
      ...Object.fromEntries(Object.entries(process.env).filter(([name]) => !/^(MILO_|COMPOSE_)/.test(name))),
      ...(await imageSettings(this.tree)),
      MILO_CHECKS_GOPROXY: moduleProxy(),
      COMPOSE_PROJECT_NAME: this.project,
      COMPOSE_FILE: [
        'compose.yaml',
        'compose.checks.yaml',
        ...(this.unconfined ? ['compose.unconfined.yaml'] : []),
      ].join(':'),
      COMPOSE_PROFILES: 'checks',
      MILO_RUNTIME_IMAGE: this.image,
      // The test services' ports in the check container (compose.checks.yaml), which the flows reach by name.
      MILO_FLOW_TABLE_PORT: '8007',
      MILO_FLOW_OBJECT_PORT: '9006',
      MILO_TOOLS_CONTEXT: toolsCheckout(this.tree),
      MILO_LOCAL_UID: String(process.getuid?.() ?? 1000),
      MILO_LOCAL_GID: String(process.getgid?.() ?? 1000),
    }
    const step = async (what, done) => {
      if (!(await done)) throw new Error(`${what} failed`)
    }
    await step('Creating the cache volume', this.#run('docker', ['volume', 'create', CACHE_VOLUME], 'ignore'))
    await step(
      'Starting the check containers',
      this.#compose('up', '-d', '--build', '--wait', '--quiet-pull', ...SERVICES)
    )
    await step('Copying the working tree into the check container', this.#copyIn())
    await step(
      'Installing the dependencies in the check container',
      this.#inside('bun', 'install', '--frozen-lockfile')
    )
    await step('Preparing the pinned tools', this.#inside('bun', 'run', 'tools:prepare'))
    // The runtime's private files, without any credential of this machine.
    await step('Creating the local configuration', this.#inside('bun', 'run', 'setup'))
    // TLC's verified release is kept with this repository's caches.
    const cache = join(this.root, 'node_modules/.cache/tla')
    mkdirSync(cache, { recursive: true })
    mkdirSync(join(this.tree, 'node_modules/.cache'), { recursive: true })
    symlinkSync(cache, join(this.tree, 'node_modules/.cache/tla'))
  }

  /** Unpacked by the container's own user, so that it owns what it checks. */
  async #copyIn() {
    const pack = spawn('tar', ['--no-xattrs', '-cf', '-', '-C', this.tree, '.'], {
      stdio: ['ignore', 'pipe', 'inherit'],
      env: { ...process.env, COPYFILE_DISABLE: '1' },
    })
    const unpack = spawn(
      'docker',
      ['compose', 'exec', '-T', 'checks', 'tar', '-xf', '-', '-C', '/work/milo'],
      { cwd: this.tree, env: this.environment, stdio: ['pipe', 'inherit', 'inherit'] }
    )
    const ended = (child) =>
      new Promise((done) => {
        child.once('error', () => done(false))
        child.once('exit', (code) => done(code === 0))
      })
    const copied = pipeline(pack.stdout, unpack.stdin).then(
      () => true,
      () => false
    )
    return (await Promise.all([ended(pack), ended(unpack), copied])).every(Boolean)
  }

  /** Whether check `name` passes. Those that use containers of their own start them from here. */
  async run(name) {
    if (name === 'verify:tla:protocols') return this.#run('bun', ['scripts/verify-tla-protocols.mjs'])
    const service = { 'test:runtime': 'runtime-gate', 'test:flow': 'runtime-flow' }[name]
    if (service)
      return (await this.#runtimeImage()) && this.#compose('run', '--rm', '-T', '--no-deps', service)
    return this.#inside('bun', 'run', name)
  }

  /** Whether the runtime image of this working tree is built, with executables the check container's Go builds. */
  #runtimeImage() {
    const build = "import('./scripts/cloud/build-go.mjs').then((go) => go.buildDevelopmentExecutables())"
    mkdirSync(join(this.tree, '.milo'), { recursive: true })
    return (this.built ??= this.#inside('bun', '--eval', build).then(
      async (built) =>
        built &&
        (await this.#compose('cp', 'checks:/work/milo/.milo/.', '.milo')) &&
        (await this.#compose('build', 'runtime-gate'))
    ))
  }

  /** The reason a failed check has beyond its own output: a container that stopped, or a choice not made. */
  reason(name) {
    const running = spawnSync('docker', ['compose', 'ps', '--status', 'running', '--services'], {
      cwd: this.tree,
      env: this.environment,
      encoding: 'utf8',
    })
    if (running.error || running.status !== 0) return 'Docker stopped answering before the check finished'
    const stopped = SERVICES.filter((service) => !running.stdout.split('\n').includes(service))
    if (stopped.length > 0) return `${stopped.join(', ')} stopped before the check finished`
    if (!this.unconfined && ISOLATION.includes(name))
      return 'if Docker blocked the namespaces of the isolation checks, set MILO_LOCAL_SANDBOX=unconfined in .env (docs/development.md)'
    return undefined
  }

  /** Also removes what a start that failed half-way left. Once, whether the run ends or is interrupted. */
  close() {
    return (this.closed ??= this.#remove())
  }
  async #remove() {
    if (this.environment) {
      const quiet = ['ignore', 'ignore', 'inherit']
      const down = ['compose', '--progress', 'quiet', 'down', '--volumes', '--timeout', '5']
      if (!(await this.#run('docker', down, quiet)))
        console.error(`The containers of Compose project ${this.project} could not be removed.`)
      await this.#run('docker', ['image', 'rm', this.image], 'ignore')
    }
    rmSync(this.tree, { recursive: true, force: true })
  }
}
