// The local commands `bun run operator`, `bun run local:setup` and `bun run dev` with a stand-in for the toolchain:
// what they ask cargo for, what the build and the command receive, and how they end. And with the toolchain itself:
// that a command is never one built from other sources.
import assert from 'node:assert/strict'
import { execFileSync, spawn, spawnSync } from 'node:child_process'
import {
  copyFileSync,
  cpSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  readdirSync,
  renameSync,
  rmSync,
  statSync,
  utimesSync,
  writeFileSync,
} from 'node:fs'
import { tmpdir } from 'node:os'
import { delimiter, dirname, join } from 'node:path'
import { setTimeout as delay } from 'node:timers/promises'
import { fileURLToPath } from 'node:url'
import { afterEach, test, vi } from 'vitest'
import {
  RUST_VERSION,
  cargoEnvironment,
  development,
  developmentEnvironment,
  renewTimes,
  targetDirectory,
} from './cloud/build-server.mjs'

const ROOT = fileURLToPath(new URL('..', import.meta.url))
const directories = []
afterEach(() => {
  vi.unstubAllEnvs()
  for (const directory of directories.splice(0)) rmSync(directory, { recursive: true, force: true })
})

/** A directory of the running test. */
function temporary() {
  const directory = mkdtempSync(join(tmpdir(), 'milo-command-test-'))
  directories.push(directory)
  return directory
}

/**
 * A machine whose `cargo` records what it is asked for and answers the shell scripts `commands` as what it built,
 * and `run`, which starts one of the repository's scripts on it.
 */
function machine({ commands = {}, rust = RUST_VERSION } = {}) {
  const directory = temporary()
  const program = (name, text) =>
    writeFileSync(join(directory, name), `#!/bin/sh\n${text}\n`, { mode: 0o755 })
  const built = Object.entries(commands).map(([name, text]) => {
    program(`built-${name}`, text)
    return JSON.stringify({
      reason: 'compiler-artifact',
      target: { name },
      executable: join(directory, `built-${name}`),
    })
  })
  // cargo names libraries, which have no executable, too.
  const library = JSON.stringify({ reason: 'compiler-artifact', target: { name: 'milo' }, executable: null })
  writeFileSync(join(directory, 'answers'), [library, ...built, ''].join('\n'))
  if (rust) program('rustc', `echo "rustc ${rust} (0123456789 2026-01-01)"`)
  program(
    'cargo',
    `[ "$1" = --version ] && { echo "cargo ${rust}"; exit; }
echo "$*" >> '${directory}/asked'; env > '${directory}/build-environment'
[ "$PWD" = '${join(ROOT, 'server')}' ] || exit 9
command cat '${directory}/answers'`
  )
  const options = {
    cwd: ROOT,
    encoding: 'utf8',
    env: {
      ...process.env,
      PATH: [directory, ...(process.env.PATH ?? '').split(delimiter)]
        .filter((entry) => rust || !existsSync(join(entry, 'rustc')))
        .join(delimiter),
      CARGO_TARGET_DIR: directory,
      AWS_SECRET_ACCESS_KEY: 'of-this-machine',
      MILO_TABLE: 'chosen-table',
      MILO_PORT: '4999',
    },
  }
  return {
    read: (name) => readFileSync(join(directory, name), 'utf8'),
    path: (name) => join(directory, name),
    run: (script, ...args) => spawnSync('bun', [join(ROOT, 'scripts', script), ...args], options),
    start: (script) => spawn('bun', [join(ROOT, 'scripts', script)], options),
  }
}

test('the operator command is built alone and gets the arguments, the settings and the workspace', () => {
  const found = machine({ commands: { operator: 'echo "$PWD|$*|$MILO_TABLE"; exit 3' } })
  const result = found.run('operator.ts', 'create-user', 'a b')
  assert.equal(result.stdout, `${join(ROOT, 'server')}|create-user a b|chosen-table\n`)
  // The command's own status.
  assert.equal(result.status, 3)
  const asked = found.read('asked').trim()
  assert.match(asked, /^build --locked /)
  // With the features the tests' build gives the libraries, which has compiled them, and no other program.
  assert.match(asked, / --workspace (?:--target \S+ )?--bin operator$/)
})

test('a plain cargo in the workspace goes on with what the scripts compiled, and compiles it incrementally', () => {
  // The machine's own settings, among them those of a CI and of the check container, would make them two.
  for (const name of ['CARGO_INCREMENTAL', 'CARGO_TARGET_DIR', 'CI', 'RUSTC_WORKSPACE_WRAPPER', 'RUSTFLAGS'])
    vi.stubEnv(name, undefined)
  const server = checkout(temporary(), 'told')
  const target = targetDirectory(server)
  const { platform, env } = development(server, target)
  const build = (environment) => {
    const args = ['build', ...platform, '--message-format', 'json']
    const answers = execFileSync('cargo', args, {
      cwd: server,
      env: environment,
      encoding: 'utf8',
      stdio: 'pipe',
    })
    return answers
      .split('\n')
      .filter(Boolean)
      .map((line) => JSON.parse(line))
      .find(({ fresh }) => fresh !== undefined).fresh
  }
  assert.deepEqual([build(env), build(process.env)], [false, true])
  assert.ok(readdirSync(target, { recursive: true }).some((path) => /(?:^|\/)incremental\//.test(path)))
  assert.equal(developmentEnvironment({ CARGO_INCREMENTAL: '0' }).CARGO_INCREMENTAL, '0')
}, 120_000)

test('a build receives neither the credentials of the machine nor the settings of the services', () => {
  const found = machine({ commands: { 'local-setup': 'exit 0' } })
  assert.equal(found.run('local-setup.ts').status, 0)
  assert.doesNotMatch(found.read('build-environment'), /^(AWS_|MILO_)/m)
})

/** A checkout in `directory` whose server is one command that says `text`; answers its workspace. */
function checkout(directory, text) {
  const server = join(directory, 'server')
  mkdirSync(join(server, 'crates/told/src'), { recursive: true })
  mkdirSync(join(server, '.cargo'))
  for (const name of ['rust-toolchain.toml', '.cargo/config.toml'])
    copyFileSync(join(ROOT, 'server', name), join(server, name))
  writeFileSync(join(server, 'Cargo.toml'), '[workspace]\nresolver = "3"\nmembers = ["crates/*"]\n')
  writeFileSync(join(server, 'crates/told/Cargo.toml'), '[package]\nname = "told"\nedition = "2024"\n')
  say(server, text)
  return server
}
const source = (server) => join(server, 'crates/told/src/main.rs')
const say = (server, text) => writeFileSync(source(server), `fn main() { print!("${text}"); }\n`)
/** Renews the times of the workspace's sources as each build of a script does first. */
const renewSources = (server) => renewTimes(server, targetDirectory(server))
/** What the command of the workspace says when it is built as the local commands are. */
function told(server) {
  renewSources(server)
  const args = ['run', '--quiet', '--target-dir', targetDirectory(server)]
  return execFileSync('cargo', args, { cwd: server, env: cargoEnvironment(), encoding: 'utf8' })
}

test('a source that was put in place with an old time is compiled again', () => {
  const server = checkout(temporary(), 'before')
  vi.stubEnv('CARGO_TARGET_DIR', undefined)
  assert.equal(targetDirectory(server), join(server, 'target'))
  assert.equal(told(server), 'before')
  say(server, 'after')
  utimesSync(source(server), 1, 1)
  assert.equal(told(server), 'after')
}, 120_000)

test('the root of a test program is renewed once when a module came into its directory', async () => {
  const server = checkout(temporary(), 'told')
  const root = join(server, 'crates/told/tests/it/main.rs')
  const renewed = () => {
    renewSources(server)
    return statSync(root).mtimeMs
  }
  mkdirSync(join(dirname(root), 'nested'), { recursive: true })
  writeFileSync(root, '')
  // The directory may note the new root a moment after the root itself, and later than the millisecond of a renewal.
  await delay(20)
  let last = renewed()
  assert.equal(renewed(), last)
  // The first changes the program's directory, the second only the one in it.
  for (const module of ['added.rs', 'nested/mod.rs']) {
    await delay(20)
    writeFileSync(join(dirname(root), module), '')
    const time = renewed()
    assert.ok(time > last, module)
    assert.equal(renewed(), time, module)
    last = time
  }
})

test('what another file took the place of is renewed once, however it came there', async () => {
  const shared = temporary()
  vi.stubEnv('CARGO_TARGET_DIR', join(shared, 'target'))
  const server = checkout(join(shared, 'checkout'), 'before')
  const sources = dirname(source(server))
  const nested = join(sources, 'nested/module.rs')
  mkdirSync(dirname(nested))
  writeFileSync(nested, '')
  // The copies are there before anything is compiled, so none of their files is newer than what is.
  const aside = join(shared, 'aside')
  const other = join(shared, 'other')
  cpSync(sources, aside, { recursive: true })
  cpSync(dirname(server), other, { recursive: true })
  const times = () => [source(server), nested].map((path) => statSync(path).mtimeMs)
  mkdirSync(targetDirectory(server), { recursive: true })
  renewSources(server)
  const swaps = {
    'a directory of the crate': () => {
      rmSync(sources, { recursive: true })
      renameSync(aside, sources)
      // An editor's note there makes the time of the directory a new one.
      writeFileSync(join(sources, '.swp'), '')
      rmSync(join(sources, '.swp'))
    },
    'the whole checkout': () => {
      renameSync(dirname(server), join(shared, 'gone'))
      renameSync(other, dirname(server))
    },
  }
  for (const [name, swap] of Object.entries(swaps)) {
    await delay(200)
    const compiled = Date.now()
    swap()
    assert.ok(
      times().every((time) => time < compiled),
      name
    )
    renewSources(server)
    const renewed = times()
    assert.ok(
      renewed.every((time) => time >= compiled),
      name
    )
    renewSources(server)
    assert.deepEqual(times(), renewed, name)
  }
})

test('a source is renewed once, however many there are', () => {
  const server = checkout(temporary(), 'many')
  // Enough that to list them takes longer than the write a renewal tells from a move.
  const sources = Array.from({ length: 3000 }, (_, index) =>
    join(server, `crates/told/src/unused${index}.rs`)
  )
  for (const path of sources) {
    writeFileSync(path, '')
    utimesSync(path, 1, 1)
  }
  renewSources(server)
  const renewed = sources.map((path) => statSync(path).mtimeMs)
  assert.ok(renewed.every((time) => time > 1000))
  renewSources(server)
  assert.deepEqual(
    sources.map((path) => statSync(path).mtimeMs),
    renewed
  )
})

test('checkouts that share CARGO_TARGET_DIR each run what their own sources say', () => {
  const shared = temporary()
  // Both are there before either is compiled, so no time tells that the second differs from what the first left.
  const servers = ['one', 'two'].map((name) => checkout(join(shared, name), name))
  vi.stubEnv('CARGO_TARGET_DIR', join(shared, 'target'))
  assert.deepEqual(servers.map(told), ['one', 'two'])
  // A directory of the checkout is its own as it is.
  vi.stubEnv('CARGO_TARGET_DIR', '../.milo/target')
  assert.equal(targetDirectory(servers[0]), join(shared, 'one/.milo/target'))
}, 120_000)

test('without the declared Rust release nothing is built, and the file that names it is named', () => {
  for (const rust of [null, '1.0.0']) {
    const found = machine({ commands: { operator: 'echo ran' }, rust })
    const result = found.run('operator.ts', 'check')
    assert.equal(result.status, 1)
    assert.equal(result.stdout, '')
    assert.match(result.stderr, /server\/rust-toolchain\.toml/)
    assert.equal(existsSync(found.path('asked')), false)
  }
})

test('the API and the worker start from one build, and the end of one ends the other', async () => {
  const found = machine({
    commands: {
      api: `echo "$*" > "$(dirname "$0")/api-arguments"; while [ ! -e "$(dirname "$0")/end" ]; do sleep 0.05; done`,
      // A process of its own under it, as the worker's programs are, which a signal to the worker alone would leave.
      worker: `sleep 60 & echo $! > "$(dirname "$0")/worker-child"; wait`,
    },
  })
  const dev = found.start('dev.ts')
  const ended = new Promise((resolve) => dev.once('exit', resolve))
  try {
    while (!existsSync(found.path('worker-child')) || !existsSync(found.path('api-arguments')))
      await Promise.race([delay(20), ended.then((code) => assert.fail(`ended with ${code}`))])
    assert.equal(found.read('api-arguments').trim(), '--listen 127.0.0.1:4999')
    assert.equal(found.read('asked').trim().split('\n').length, 1)
    writeFileSync(found.path('end'), '')
    await ended
    const child = Number(found.read('worker-child'))
    // Gone, or gone as soon as the system has collected it.
    for (let tries = 0; tries < 100 && alive(child); tries++) await delay(20)
    assert.equal(alive(child), false)
  } finally {
    writeFileSync(found.path('end'), '')
    dev.kill('SIGTERM')
  }
})
/** Whether the process `pid` still runs. */
function alive(pid) {
  try {
    process.kill(pid, 0)
    return true
  } catch {
    return false
  }
}
