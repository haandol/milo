// How `bun run verify` carries out its checks: directly on an ARM64 Linux machine that has every tool they need, as
// the CI's build host does, and otherwise in linux/arm64 containers (compose.checks.yaml) that judge a copy of the
// working tree. The decision is the machine's, made once per run before any check starts.
import { spawn, spawnSync } from 'node:child_process'
import { once } from 'node:events'
import {
  copyFileSync,
  lstatSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  readlinkSync,
  rmSync,
  symlinkSync,
} from 'node:fs'
import { pipeline } from 'node:stream/promises'
import { basename, dirname, join } from 'node:path'
import { CHECK_TOOLCHAINS } from '../packages/infra/src/toolchains.ts'
import { CONTAINED } from './checks-run.mjs'
import { testServices } from './server-verify.mjs'
import { setting } from './settings.mjs'
import { toolsCheckout } from './tools-lock.mjs'

const manifest = (root) => JSON.parse(readFileSync(join(root, 'package.json'), 'utf8'))
/** The Rust release and the targets server/rust-toolchain.toml names. */
function toolchain(root) {
  const text = readFileSync(join(root, 'server/rust-toolchain.toml'), 'utf8')
  const targets = /^targets = \[(.*)\]$/m.exec(text)[1]
  return {
    version: /^channel = "(\S+)"$/m.exec(text)[1],
    targets: [...targets.matchAll(/"([^"]+)"/g)].map(([, target]) => target),
  }
}

/** What a command run in `cwd` prints, or null when it is missing or fails. */
function answer(command, args, cwd) {
  const result = spawnSync(command, args, { cwd, encoding: 'utf8', stdio: ['ignore', 'pipe', 'ignore'] })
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
  const present = (name, found) => {
    if (found === null) unmet.push(`${name} is missing`)
  }
  pinned('Bun', tool('bun', ['--version']), manifest(root).engines.bun)
  // In the workspace, where rustup takes the declared release with its components and targets.
  const server = join(root, 'server')
  const rust = toolchain(root)
  const found = tool('rustc', ['--version'], server)
  pinned('Rust', found?.split(' ')[1], rust.version)
  if (found !== null) {
    present('clippy', tool('cargo', ['clippy', '--version'], server))
    present('rustfmt', tool('cargo', ['fmt', '--version'], server))
    for (const target of rust.targets)
      present(
        `The Rust standard library for ${target}`,
        tool('sh', ['-c', 'test -d "$(rustc --print target-libdir --target "$0")"', target], server)
      )
  }
  pinned('cargo-deny', tool('cargo-deny', ['--version'])?.split(' ')[1], CHECK_TOOLCHAINS.deny.version)
  // For the C and assembly of `ring`, and to link what cargo runs while it builds.
  present('A C compiler (cc)', tool('cc', ['--version']))
  present('An archiver (ar)', tool('ar', ['--version']))
  present('Git', tool('git', ['--version']))
  // The sandbox runs the two at these paths (server/crates/rt-sandbox).
  present('/usr/bin/bwrap (bubblewrap)', tool('/usr/bin/bwrap', ['--version']))
  present('/usr/bin/unshare (util-linux)', tool('/usr/bin/unshare', ['--version']))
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
  const { BASES, CHECK_TOOLCHAINS } = await import(join(root, 'packages/infra/src/toolchains.ts'))
  const toolchains = Object.values(CHECK_TOOLCHAINS)
  return {
    MILO_CHECKS_BASE_IMAGE: BASES.runtime.at(-1),
    // Four words an archive, as config/Checks.Dockerfile takes them.
    MILO_CHECKS_TOOLCHAINS: toolchains
      .flatMap(({ archives, directory, strip }) =>
        archives.map(({ url, sha256 }) => [directory, strip, sha256, url].join(' '))
      )
      .join(' '),
    MILO_CHECKS_TOOLCHAIN_PATH: toolchains.map(({ bin }) => bin).join(':'),
  }
}

/** The commands of the run that go on now, without those that remove its containers. */
const running = new Set()
/** Whether the command that `child` runs ends well. */
function endsWell(child) {
  running.add(child)
  return new Promise((done) => {
    child.once('error', () => done(false))
    child.once('exit', (code) => done(code === 0))
  }).finally(() => running.delete(child))
}
const succeeds = (command, args, options) => endsWell(spawn(command, args, options))

/** Ends what the run started, when it is interrupted: a signal may have reached the run alone. */
async function stopRunning() {
  const stopped = [...running].map(async (child) => {
    const end = once(child, 'exit')
    child.kill('SIGTERM')
    const limit = setTimeout(() => child.kill('SIGKILL'), 10_000)
    await end
    clearTimeout(limit)
  })
  await Promise.all(stopped)
}

/** The checks that need the test services of `bun run local:up` when they run directly; `test` the DynamoDB alone. */
const SERVED = ['server:verify', 'test', 'test:flow']

/** One run of the checks on this machine itself. */
export class DirectChecks {
  constructor(root, { tool = answer, services = () => testServices(process.env, root) } = {}) {
    this.root = root
    this.tool = tool
    this.services = services
  }

  /** Whether check `name` passes. */
  run(name) {
    const env = { ...process.env, MILO_LOCAL_PROFILE: 'release' }
    return succeeds('bun', ['run', name], { cwd: this.root, stdio: 'inherit', env })
  }

  /** The reason a failed check has beyond its own output: Docker or a test service it needs that does not answer. */
  async reason(name) {
    if (CONTAINED.includes(name) && this.tool('docker', ['version', '--format', '{{.Server.Os}}']) === null)
      return 'Docker does not answer, and the check runs in a container of its own'
    if (!SERVED.includes(name)) return undefined
    return this.services().then(
      () => undefined,
      (error) => error.message
    )
  }

  /** Ends the checks that run, when the run is interrupted. */
  close() {
    return stopRunning()
  }
}

const SERVICES = ['checks', 'dynamodb-test', 'objects']
const CACHE_VOLUME = 'milo-checks-build-cache'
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
  #run(command, args, stdio = 'inherit', options = {}) {
    return succeeds(command, args, { cwd: this.tree, env: this.environment, stdio, ...options })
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
      'Taking over what earlier runs compiled',
      this.#inside('bun', 'scripts/checks-target.mjs', 'take')
    )
    await step(
      'Installing the dependencies in the check container',
      this.#inside('bun', 'install', '--frozen-lockfile')
    )
    await step('Preparing the pinned tools', this.#inside('bun', 'run', 'tools:prepare'))
    // The runtime's private files, without any credential of this machine.
    await step('Creating the local configuration', this.#inside('bun', 'run', 'setup'))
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
    const copied = pipeline(pack.stdout, unpack.stdin).then(
      () => true,
      () => false
    )
    return (await Promise.all([endsWell(pack), endsWell(unpack), copied])).every(Boolean)
  }

  /** Whether check `name` passes. Those that use containers of their own start them from here. */
  async run(name) {
    if (name === 'verify:tla:protocols') {
      const script = 'scripts/verify-tla-protocols.mjs'
      // It runs on this machine, where an import may find a file of another letter case; in the container it does not.
      const bundle = ['compose', 'exec', '-T', 'checks', 'bun', 'build', script, '--target=bun']
      return (
        (await this.#run('docker', bundle, ['ignore', 'ignore', 'inherit'])) && this.#run('bun', [script])
      )
    }
    const service = { 'test:runtime': 'runtime-gate', 'test:flow': 'runtime-flow' }[name]
    if (service)
      return (await this.#runtimeImage()) && this.#compose('run', '--rm', '-T', '--no-deps', service)
    return this.#inside('bun', 'run', name)
  }

  /** Whether the runtime image of this working tree is built, with executables built in the check container. */
  #runtimeImage() {
    const build =
      "import('./scripts/cloud/build-server.mjs').then((server) => server.buildDevelopmentExecutables())"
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

  /**
   * Also removes what a start that failed half-way left. Once, whether the run ends or is interrupted: a check that was
   * interrupted goes on in its container, and to tidy up what it compiles would wait for it.
   */
  close({ isInterrupted = false } = {}) {
    return (this.closed ??= this.#remove(isInterrupted))
  }
  async #remove(isInterrupted) {
    // Before the removal: what Docker still starts would outlast it.
    if (isInterrupted) await stopRunning()
    if (this.environment) {
      const quiet = ['ignore', 'ignore', 'inherit']
      // In a session of its own, where neither another Ctrl-C nor the end of the terminal reaches it.
      const apart = { detached: true }
      // A run that ended before its copy was there has nothing to leave.
      if (!isInterrupted)
        await this.#run(
          'docker',
          ['compose', 'exec', '-T', 'checks', 'bun', 'scripts/checks-target.mjs', 'leave'],
          'ignore',
          apart
        )
      const down = [
        'compose',
        '--progress',
        'quiet',
        'down',
        '--volumes',
        '--remove-orphans',
        '--timeout',
        '5',
      ]
      if (!(await this.#run('docker', down, quiet, apart)))
        console.error(`The containers of Compose project ${this.project} could not be removed.`)
      await this.#run('docker', ['image', 'rm', this.image], 'ignore', apart)
    }
    rmSync(this.tree, { recursive: true, force: true })
  }
}
