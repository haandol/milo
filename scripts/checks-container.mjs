// How `pnpm verify` carries out its checks: directly on an ARM64 Linux machine that has every tool they need, as
// the CI's build host does, and otherwise in linux/arm64 containers (compose.checks.yaml) that judge a copy of the
// working tree. The decision is the machine's, made once per run before any check starts.
import { spawn, spawnSync } from 'node:child_process'
import {
  copyFileSync,
  existsSync,
  lstatSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  readlinkSync,
  rmSync,
  symlinkSync,
} from 'node:fs'
import { createRequire } from 'node:module'
import { basename, dirname, join } from 'node:path'
import { parseEnv } from 'node:util'
import { toolsCheckout } from './tools-lock.mjs'

const manifest = (root) => JSON.parse(readFileSync(join(root, 'package.json'), 'utf8'))
const goVersion = (root) => /^go (\d+\.\d+\.\d+)$/m.exec(readFileSync(join(root, 'server/go.mod'), 'utf8'))[1]

/** What a command prints, or null when it is missing or fails. */
function answer(command, args) {
  const result = spawnSync(command, args, { encoding: 'utf8', stdio: ['ignore', 'pipe', 'ignore'] })
  return result.error || result.status !== 0 ? null : result.stdout.trim()
}

/** Whether Playwright's own Chromium of the installed `@playwright/test` is on this machine. */
function browserInstalled(root) {
  try {
    const { chromium } = createRequire(join(root, 'package.json'))('@playwright/test')
    return existsSync(chromium.executablePath())
  } catch {
    return false
  }
}

const parts = (version) => version.split('.').map(Number)
const before = (a, b) => {
  const index = a.findIndex((part, at) => part !== (b[at] ?? 0))
  return index >= 0 && a[index] < (b[index] ?? 0)
}

/** A setting of the environment, or else of the repository's `.env`. */
export function setting(root, name, environment = process.env) {
  if (environment[name] !== undefined) return environment[name]
  const path = join(root, '.env')
  return existsSync(path) ? parseEnv(readFileSync(path, 'utf8'))[name] : undefined
}

/**
 * Why this machine cannot run the checks directly, one sentence per condition it does not meet; none when it can.
 * A tool the repository declares a version of must have that version.
 */
export function unmetConditions(
  root,
  { platform = process.platform, node = process.versions.node, tool = answer, browser } = {}
) {
  if (platform !== 'linux')
    return [`the checks need Linux and this machine runs ${platform === 'darwin' ? 'macOS' : platform}`]
  const { engines, packageManager } = manifest(root)
  const [, lowest, limit] = /^>=(\d+\.\d+\.\d+) <(\d+)$/.exec(engines.node)
  const unmet = []
  if (before(parts(node), parts(lowest)) || !before(parts(node), parts(limit)))
    unmet.push(`Node.js is ${node}, not ${engines.node}`)
  const pinned = (name, found, version) => {
    if (found !== version) unmet.push(`${name} is ${found ? found : 'missing'}, not ${version}`)
  }
  pinned('pnpm', tool('pnpm', ['--version']), packageManager.replace(/^pnpm@/, '').replace(/\+.*$/, ''))
  pinned('Go', tool('go', ['env', 'GOVERSION'])?.replace(/^go/, ''), goVersion(root))
  if (tool('git', ['--version']) === null) unmet.push('Git is missing')
  // The sandbox runs the two at these paths (server/internal/runtime/sandbox).
  if (tool('/usr/bin/bwrap', ['--version']) === null) unmet.push('/usr/bin/bwrap (bubblewrap) is missing')
  if (tool('/usr/bin/unshare', ['--version']) === null) unmet.push('/usr/bin/unshare (util-linux) is missing')
  if (!(browser ?? (Boolean(setting(root, 'MILO_BROWSER_IMAGE')) || browserInstalled(root))))
    unmet.push("Playwright's Chromium is missing and MILO_BROWSER_IMAGE names no image")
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
    else copyFileSync(from, to)
  }
}

/** The check image's build arguments, each read from the file of `root` that declares it. */
export async function imageSettings(root) {
  const { BROWSER_IMAGE, TOOLCHAINS } = await import(join(root, 'packages/infra/src/toolchains.ts'))
  return {
    MILO_CHECKS_BROWSER_IMAGE: BROWSER_IMAGE,
    MILO_CHECKS_NODE_URL: TOOLCHAINS.node.url,
    MILO_CHECKS_NODE_SHA256: TOOLCHAINS.node.sha256,
    MILO_CHECKS_GO_URL: TOOLCHAINS.go.url,
    MILO_CHECKS_GO_SHA256: TOOLCHAINS.go.sha256,
    MILO_CHECKS_PACKAGE_MANAGER: manifest(root).packageManager,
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
const ISOLATION = ['server:verify', 'test:runtime']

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
        ...(this.unconfined ? ['compose.unconfined.yaml', 'compose.checks.unconfined.yaml'] : []),
      ].join(':'),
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
      this.#inside('pnpm', 'install', '--frozen-lockfile', '--store-dir', '/cache/pnpm-store')
    )
    await step('Preparing the pinned tools', this.#inside('pnpm', 'tools:prepare'))
    // The runtime's private files, without any credential of this machine.
    await step('Creating the local configuration', this.#inside('pnpm', 'run', 'setup'))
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
    const packed = new Promise((done) => {
      pack.once('error', () => done(false))
      pack.once('exit', (code) => done(code === 0))
    })
    const unpacked = this.#run(
      'docker',
      ['compose', 'exec', '-T', 'checks', 'tar', '-xf', '-', '-C', '/work/milo'],
      [pack.stdout, 'inherit', 'inherit']
    )
    return (await Promise.all([packed, unpacked])).every(Boolean)
  }

  /** Whether check `name` passes. The two that use containers of their own start them from here. */
  async run(name) {
    if (name === 'verify:tla:protocols') return this.#run('node', ['scripts/verify-tla-protocols.mjs'])
    if (name === 'test:runtime') return this.#nativeGate()
    return this.#inside('pnpm', 'run', name)
  }

  /** `pnpm test:runtime` on an image of this working tree, whose executables the check container's Go builds. */
  async #nativeGate() {
    const build = "import('./scripts/cloud/build-go.mjs').then((go) => go.buildDevelopmentExecutables())"
    mkdirSync(join(this.tree, '.milo'), { recursive: true })
    return (
      (await this.#inside('node', '--eval', build)) &&
      (await this.#compose('cp', 'checks:/work/milo/.milo/.', '.milo')) &&
      (await this.#compose(
        ...['run', '--rm', '-T', '--no-deps', '--build'],
        ...['--entrypoint', '/opt/milo/bin/runtime-verify', 'runtime']
      ))
    )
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
      await this.#run('docker', ['image', 'rm', `milo-agentcore:${this.project}`], 'ignore')
    }
    rmSync(this.tree, { recursive: true, force: true })
  }
}
