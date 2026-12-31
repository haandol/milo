// The server's gate (`bun run server:verify`). Its checks run one after another, the quick ones first, and the first
// that fails ends it: the generated contract files match the schemas that define them; the code is formatted; the
// crates are those of Cargo.lock and server/deny.toml accepts them, before any code of theirs runs; clippy finds
// nothing; the released executables compile as a release builds them; the plugin's definition checker is the one this
// tree builds; and every test passes against the local DynamoDB and object store.
import { execFileSync } from 'node:child_process'
import { readFileSync } from 'node:fs'
import { connect } from 'node:net'
import { homedir } from 'node:os'
import { join } from 'node:path'
import { cargoDeny } from './cargo-deny.mjs'
import {
  RELEASED,
  TARGET,
  cargoEnvironment,
  development,
  packagesOf,
  renewTimes,
  requireToolchain,
  selected,
  targetDirectory,
  targetEnvironment,
  verifyCrates,
} from './cloud/build-server.mjs'
import { ROOT, main, requireValue } from './cloud/common.mjs'
import { ENDINGS, runToEnd, stopAll } from './run-to-end.mjs'
import { formatArguments } from './server-format.mjs'
import { runTestPrograms, testPrograms } from './server-tests.mjs'
import { setting as readSetting } from './settings.mjs'

/** Crates that serve tests alone: `rsa` signs with test keys in a time that depends on the key. */
const TEST_ONLY = ['milo-apitest', 'milo-testmods', 'rsa']

/** Runs the checks, `[name, run]`, in their order and ends with the first that fails, which it names. */
export async function runInOrder(checks, log = console.log) {
  for (const [name, check] of checks) {
    log(`\n== ${name}`)
    const started = performance.now()
    try {
      await check()
    } catch (error) {
      throw new Error(`The server gate failed at the ${name}: ${error.message}`, { cause: error })
    }
    log(`== ${name}: passed in ${Math.round((performance.now() - started) / 1000)} s`)
  }
}

/** Refuses a workspace whose released executables hold a crate that serves tests alone. */
function requireReleasable({ server, env, released }) {
  const args = ['--locked', '--target', TARGET, '--edges', 'no-dev', '--prefix', 'none', '--format', '{p}']
  const tree = execFileSync('cargo', ['tree', ...args, ...packagesOf(released)], {
    cwd: server,
    env,
    encoding: 'utf8',
    maxBuffer: 64 * 1024 * 1024,
  })
  const crates = new Set(tree.split('\n').map((line) => line.split(' ')[0]))
  const found = TEST_ONLY.filter((name) => crates.has(name))
  requireValue(found.length === 0, `a released executable holds what only tests may use: ${found.join(', ')}`)
}

/**
 * What cargo checks in the workspace `server`, with `target` as its target directory. The machine's own compiler
 * settings and credentials reach none of it; the tests get the addresses of `services`. No source counts as compiled
 * that changed since.
 */
export function cargoChecks({ server, target, services = {}, released = RELEASED }) {
  renewTimes(server, target)
  const release = { ...targetEnvironment(server, target), CARGO_TARGET_DIR: target }
  const { platform, env } = development(server, target)
  const cargo = (args, more) => runToEnd('cargo', args, { cwd: server, env: { ...env, ...more } })
  const workspace = ['--workspace', '--locked', ...platform]
  return {
    format: () => cargo(formatArguments(server, ['--check'])),
    // The warnings are refused by cargo, not as an argument of clippy, which would make it judge every crate anew
    // after a `cargo clippy` without that argument.
    lint: () => cargo(['clippy', ...workspace, '--all-targets'], { CARGO_BUILD_WARNINGS: 'deny' }),
    /**
     * The released executables alone, for the release's platform and profile: a build of the whole workspace gives a
     * shared crate the features of every one, and on a Mac nothing else compiles what only Linux runs.
     */
    release: async () => {
      requireReleasable({ server, env: release, released })
      await cargo(['check', '--locked', '--release', '--target', TARGET, ...selected(released)], release)
    },
    build: () => cargo(['test', ...workspace, '--no-run'], services),
    /** Every test, whatever another found; each program with one that failed is named as cargo selects it. */
    test: async () => {
      const messages = []
      const json = ['--no-run', '--message-format', 'json-render-diagnostics']
      const read = (part) => messages.push(part)
      await runToEnd('cargo', ['test', ...workspace, ...json], {
        cwd: server,
        env: { ...env, ...services },
        read,
      })
      const programs = testPrograms(Buffer.concat(messages).toString())
      const failed = await runTestPrograms(programs, { env: { ...env, ...services } })
      await cargo(['test', ...workspace, '--doc'], services).catch(() => failed.push('--workspace --doc'))
      requireValue(failed.length === 0, `these have a test that fails: ${failed.join(', ')}`)
    },
  }
}

/** Checks what the crates of Cargo.lock are, and what is known of them now (server/deny.toml). */
async function checkCrates(server) {
  const deny = await cargoDeny()
  const options = { cwd: server, env: cargoEnvironment() }
  const registry = join(process.env.CARGO_HOME ?? join(homedir(), '.cargo'), 'registry')
  verifyCrates(readFileSync(join(server, 'Cargo.lock'), 'utf8'), registry)
  try {
    await runToEnd(deny, ['--locked', 'fetch', 'db'], { ...options, limit: 5 * 60_000 })
  } catch (cause) {
    throw new Error(
      'cargo-deny cannot read the advisory database (https://github.com/RustSec/advisory-db); the server gate ' +
        'needs network access to it',
      { cause }
    )
  }
  await runToEnd(deny, ['--locked', 'check', 'advisories', 'bans', 'sources'], options)
}

/** Whether a TCP connection to the URL's host and port opens within five seconds. */
function reachable(address) {
  const url = new URL(address)
  const port = Number(url.port || (url.protocol === 'https:' ? 443 : 80))
  return new Promise((resolve) => {
    const socket = connect({ host: url.hostname.replace(/^\[|\]$/g, ''), port, timeout: 5000 })
    const end = (value) => {
      socket.destroy()
      resolve(value)
    }
    socket.once('connect', () => end(true))
    socket.once('timeout', () => end(false))
    socket.once('error', () => end(false))
  })
}

/**
 * The test services the store and object tests use: the ones bun run local:up starts, or the loopback ones these
 * variables name. With the variables set, a test that cannot reach its service fails instead of skipping. Only the
 * addresses are read from .env; the rest of it never reaches the tests.
 */
export async function testServices(environment = process.env, root = ROOT) {
  const setting = (name) => readSetting(root, name, environment)
  requireValue(setting('MILO_ENVIRONMENT') !== 'production', 'The server gate requires local test services.')
  const services = {
    MILO_TEST_DYNAMODB_ENDPOINT: environment.MILO_TEST_DYNAMODB_ENDPOINT ?? 'http://127.0.0.1:8007',
    MILO_TEST_OBJECT_ENDPOINT:
      environment.MILO_TEST_OBJECT_ENDPOINT ?? setting('MILO_OBJECT_ENDPOINT') ?? 'http://127.0.0.1:9006',
  }
  for (const [name, value] of Object.entries(services)) {
    requireValue(
      ['127.0.0.1', 'localhost', '[::1]'].includes(new URL(value).hostname),
      `${name} must name a loopback test service.`
    )
    requireValue(
      await reachable(value),
      `${name} (${value}) is not reachable; start it with bun run local:up.`
    )
  }
  return services
}

main(import.meta.url, async () => {
  for (const [signal, code] of ENDINGS)
    process.once(signal, () => {
      stopAll()
      process.exit(code)
    })
  const server = join(ROOT, 'server')
  const services = await testServices()
  requireToolchain(server)
  const cargo = cargoChecks({ server, target: targetDirectory(server), services })
  const script = (...args) => runToEnd('bun', ['run', ...args], { cwd: ROOT })
  await runInOrder([
    ['generated contract files', () => script('contracts', '--check')],
    ['format', cargo.format],
    ['crates', () => checkCrates(server)],
    ['clippy', cargo.lint],
    ['released executables', cargo.release],
    ['definition checker of the plugin', () => script('plugin:checker', '--check')],
    ['test build', cargo.build],
    ['tests', cargo.test],
  ])
  console.log('\nThe server gate passed.')
})
