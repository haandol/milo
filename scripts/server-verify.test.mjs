// The server's gate on small workspaces of its own, with the real toolchain: each kind of defect ends it, and what it
// passes was compiled and tested as it is.
import assert from 'node:assert/strict'
import { spawnSync } from 'node:child_process'
import { createHash } from 'node:crypto'
import {
  copyFileSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  readdirSync,
  renameSync,
  rmSync,
  utimesSync,
  writeFileSync,
} from 'node:fs'
import { createServer } from 'node:http'
import { tmpdir } from 'node:os'
import { delimiter, dirname, join } from 'node:path'
import { setTimeout as delay } from 'node:timers/promises'
import { fileURLToPath } from 'node:url'
import { afterAll, afterEach, describe, test, vi } from 'vitest'
import { DENY_VERSION, cargoDeny, denyVersion } from './cargo-deny.mjs'
import { runToEnd, stopAll } from './run-to-end.mjs'
import { runTestPrograms } from './server-tests.mjs'
import { runInOrder, testServices } from './server-verify.mjs'

const ROOT = fileURLToPath(new URL('..', import.meta.url))
// Most tests compile a small workspace, beside the other files' tests.
vi.setConfig({ testTimeout: 120_000 })
const directories = []
const remove = () => {
  for (const directory of directories.splice(0)) rmSync(directory, { recursive: true, force: true })
}
afterEach(remove)
function temporary(kept = directories) {
  const directory = mkdtempSync(join(tmpdir(), 'milo-gate-test-'))
  kept.push(directory)
  return directory
}
function write(root, files) {
  for (const [path, text] of Object.entries(files)) {
    mkdirSync(dirname(join(root, path)), { recursive: true })
    writeFileSync(join(root, path), text)
  }
}

const MANIFEST = (name, more = '') =>
  `[package]\nname = "${name}"\nversion = "0.1.0"\nedition = "2024"\n\n${more}`
/** A workspace whose released command `api` stands on the library `milo-base`; `files` adds to it or changes it. */
function workspace(files = {}) {
  const server = temporary()
  write(server, {
    'Cargo.toml': '[workspace]\nmembers = ["crates/*"]\nresolver = "3"\n',
    'crates/base/Cargo.toml': MANIFEST('milo-base'),
    'crates/base/src/lib.rs': 'pub fn one() -> u8 {\n    1\n}\n',
    'crates/api/Cargo.toml': MANIFEST('milo-api', '[dependencies]\nmilo-base = { path = "../base" }\n'),
    'crates/api/src/bin/api.rs': 'fn main() {\n    println!("{}", milo_base::one());\n}\n',
    ...files,
  })
  copyFileSync(join(ROOT, 'server/rust-toolchain.toml'), join(server, 'rust-toolchain.toml'))
  const locked = spawnSync('cargo', ['generate-lockfile', '--offline'], { cwd: server, encoding: 'utf8' })
  assert.equal(locked.status, 0, locked.stderr)
  return server
}
/** What a crate's test asserts, as its library. */
const tested = (body) =>
  `#[cfg(test)]\nmod tests {\n    #[test]\n    fn holds() {\n        ${body}\n    }\n}\n`

/** One target directory for all of them, which cargo keeps apart by their paths. */
const targets = []
const target = temporary(targets)
afterAll(() => {
  for (const directory of targets) rmSync(directory, { recursive: true, force: true })
})

/** Runs the checks `names` of the gate on `server`, in a process of their own whose output is answered. */
function gate(server, names, environment = {}) {
  const program = `
    import { cargoChecks } from ${JSON.stringify(join(ROOT, 'scripts/server-verify.mjs'))}
    const checks = cargoChecks({ server: ${JSON.stringify(server)}, target: ${JSON.stringify(target)},
      services: { MILO_TEST_DYNAMODB_ENDPOINT: 'http://127.0.0.1:1' }, released: ['api'] })
    for (const name of ${JSON.stringify(names)}) await checks[name]()`
  const result = spawnSync('bun', ['--eval', program], {
    encoding: 'utf8',
    env: { ...process.env, ...environment },
  })
  return { passed: result.status === 0, output: result.stdout + result.stderr }
}

test('a sound workspace passes, and its tests get the test services but no credential of the machine', () => {
  const server = workspace({
    'crates/base/src/lib.rs': `pub fn one() -> u8 {
    1
}

#[cfg(test)]
mod tests {
    #[test]
    fn environment() {
        assert_eq!(super::one(), 1);
        assert!(std::env::var("MILO_TEST_DYNAMODB_ENDPOINT").is_ok());
        for name in ["AWS_SECRET_ACCESS_KEY", "MILO_ENCRYPTION_KEY"] {
            assert!(std::env::var(name).is_err(), "{name}");
        }
    }
}
`,
  })
  const { passed, output } = gate(server, ['format', 'lint', 'release', 'build', 'test'], {
    AWS_SECRET_ACCESS_KEY: 'of-this-machine',
    MILO_ENCRYPTION_KEY: 'of-this-machine',
  })
  assert.ok(passed, output)
  assert.match(output, /-p milo-base --lib: 1 /)
})

test('unformatted code, a finding of clippy and a warning each fail their check', () => {
  const unformatted = workspace({ 'crates/base/src/lib.rs': 'pub fn one() -> u8 { 1 }\n' })
  assert.equal(gate(unformatted, ['format']).passed, false)
  // No `mod` item leads to a module that a test program takes from its directory.
  const module = workspace({
    'crates/api/tests/it/main.rs': 'testmods::dir!("tests/it");\n',
    'crates/api/tests/it/one.rs': '#[test]\nfn one() { }\n',
  })
  assert.match(gate(module, ['format']).output, /tests\/it\/one\.rs/)
  const finding = workspace({
    'crates/base/src/lib.rs': 'pub fn one() -> u8 {\n    return 1;\n}\n',
  })
  assert.equal(gate(finding, ['format']).passed, true)
  assert.match(gate(finding, ['lint']).output, /needless_return/)
  // In a test, which no build of the executables compiles.
  const warned = workspace({
    'crates/api/tests/it/main.rs': '#[test]\nfn unused() {\n    let value = 1;\n}\n',
  })
  assert.match(gate(warned, ['lint']).output, /unused_variables|unused variable/)
})

test('code that only the release compiles is compiled', () => {
  const server = workspace({
    'crates/base/src/lib.rs':
      'pub fn one() -> u8 {\n    #[cfg(target_env = "musl")]\n    let _: u8 = "text";\n    1\n}\n',
  })
  const { passed, output } = gate(server, ['release'])
  assert.equal(passed, false)
  assert.match(output, /mismatched types/)
})

test('a released command is checked with the features of its own crates, not those a test crate asks for', () => {
  const server = workspace({
    'crates/base/Cargo.toml': MANIFEST('milo-base', '[features]\nmore = []\n'),
    'crates/base/src/lib.rs': '#[cfg(feature = "more")]\npub fn one() -> u8 {\n    1\n}\n',
    'crates/kit/Cargo.toml': MANIFEST(
      'milo-kit',
      '[dependencies]\nmilo-base = { path = "../base", features = ["more"] }\n'
    ),
    'crates/kit/src/lib.rs': '',
  })
  // The workspace as a whole compiles, since the kit asks for the feature.
  assert.equal(gate(server, ['build']).passed, true)
  assert.equal(gate(server, ['release']).passed, false)
})

test('a crate that serves tests alone may stand in a test, but not in a released executable', () => {
  const kit = {
    'crates/apitest/Cargo.toml': MANIFEST('milo-apitest'),
    'crates/apitest/src/lib.rs': '',
  }
  const dependent = (kind) =>
    MANIFEST(
      'milo-api',
      `[dependencies]\nmilo-base = { path = "../base" }\n\n[${kind}]\nmilo-apitest = { path = "../apitest" }\n`
    )
  const inTests = workspace({ ...kit, 'crates/api/Cargo.toml': dependent('dev-dependencies') })
  assert.ok(gate(inTests, ['release']).passed)
  const throughAnother = workspace({
    ...kit,
    'crates/base/Cargo.toml': MANIFEST(
      'milo-base',
      '[dependencies]\nmilo-apitest = { path = "../apitest" }\n'
    ),
  })
  const { passed, output } = gate(throughAnother, ['release'])
  assert.equal(passed, false)
  assert.match(output, /only tests may use: milo-apitest/)
})

test('every failing test is named, also after another crate failed', () => {
  const example = '/// ```\n/// assert_eq!(milo_base::one(), 3);\n/// ```\n'
  const server = workspace({
    'crates/base/src/lib.rs': `${example}pub fn one() -> u8 {\n    1\n}\n\n${tested('assert_eq!(super::one(), 2);')}`,
    'crates/other/Cargo.toml': MANIFEST('milo-other'),
    'crates/other/src/lib.rs': tested('panic!("the other");'),
  })
  const { passed, output } = gate(server, ['test'])
  assert.equal(passed, false)
  assert.match(output, /-p milo-base --lib/)
  assert.match(output, /-p milo-other --lib/)
  assert.match(output, /--doc/)
})

test('a test file that is only added runs, although cargo does not see it', () => {
  const manifest = MANIFEST(
    'milo-api',
    `[dependencies]\nmilo-base = { path = "../base" }\n\n[dev-dependencies]\nmilo-testmods = { path = "${ROOT}server/crates/testmods" }\n`
  )
  const server = workspace({
    'crates/api/Cargo.toml': manifest,
    'crates/api/tests/it/main.rs': 'testmods::dir!("tests/it");\n',
    'crates/api/tests/it/one.rs': '#[test]\nfn one() {}\n',
  })
  const { passed, output } = gate(server, ['test'])
  assert.ok(passed, output)
  write(server, { 'crates/api/tests/it/two.rs': '#[test]\nfn two() {\n    panic!("it ran");\n}\n' })
  assert.match(gate(server, ['test']).output, /it ran/)
})

test('test programs run side by side, each where its crate is, and only a failed one shows what it wrote', async () => {
  const directory = temporary()
  // Each waits for the other, so one after another they would not end.
  const program = (name, other, end) => {
    const lines = [
      `touch ${name}`,
      `until [ -e ${other} ]; do sleep 0.01; done`,
      `echo output of ${name}`,
      end,
    ]
    writeFileSync(join(directory, `${name}.sh`), `#!/bin/sh\n${lines.join('\n')}\n`, { mode: 0o755 })
    return { executable: join(directory, `${name}.sh`), directory, selection: `-p ${name}` }
  }
  const programs = [program('one', 'two', 'exit 0'), program('two', 'one', 'exit 1')]
  const written = []
  const log = (line) => written.push(line)
  assert.deepEqual(await runTestPrograms(programs, { env: process.env, lanes: 2, log }), ['-p two'])
  assert.match(written.join('\n'), /output of two/)
  assert.doesNotMatch(written.join('\n'), /output of one/)
})

test('a file moved into place with an old time is compiled again', () => {
  const server = workspace({
    'crates/base/src/lib.rs': `pub fn one() -> u8 {\n    1\n}\n\n${tested('assert_eq!(super::one(), 1);')}`,
  })
  assert.ok(gate(server, ['test']).passed)
  const moved = join(server, 'moved.rs')
  writeFileSync(moved, `pub fn one() -> u8 {\n    2\n}\n\n${tested('assert_eq!(super::one(), 1);')}`)
  utimesSync(moved, 1_000_000_000, 1_000_000_000)
  renameSync(moved, join(server, 'crates/base/src/lib.rs'))
  assert.equal(gate(server, ['test']).passed, false)
})

test("a crate of the plugin's module is distinguished by its name and version, not by the machine", () => {
  const given = (...args) => {
    const env = { PATH: process.env.PATH, CARGO_PKG_NAME: 'serde', CARGO_PKG_VERSION: '1.0.0' }
    const wrapper = join(ROOT, 'scripts/definition-check-rustc.sh')
    const result = spawnSync(wrapper, ['printf', '%s\\n', ...args], { encoding: 'utf8', env })
    return result.stdout.split('\n').slice(0, -1)
  }
  const module = ['--target', 'wasm32-unknown-unknown', '-C', 'metadata=0123', '--cfg', 'feature="a b"', '']
  assert.deepEqual(given(...module), module.with(3, 'metadata=serde-1.0.0'))
  // A build script or a macro runs on the machine itself.
  const own = ['--crate-type', 'proc-macro', '-C', 'metadata=0123']
  assert.deepEqual(given(...own), own)
})

test('the first check that fails ends the gate and is named, and no later one runs', async () => {
  const ran = []
  const check = (name, error) => [
    name,
    async () => {
      ran.push(name)
      if (error) throw new Error(error)
    },
  ]
  await assert.rejects(
    runInOrder([check('first'), check('second', 'it broke'), check('third')], () => {}),
    /failed at the second: it broke/
  )
  assert.deepEqual(ran, ['first', 'second'])
})

/** Waits until the process has ended. */
async function gone(pid) {
  const alive = () => {
    try {
      return process.kill(pid, 0)
    } catch {
      return false
    }
  }
  for (let tries = 0; tries < 100 && alive(); tries++) await delay(20)
  assert.equal(alive(), false)
}

test('a program that does not end is ended at the limit with everything it started', async () => {
  const pid = join(temporary(), 'pid')
  await assert.rejects(
    runToEnd('sh', ['-c', `sleep 60 & echo $! > '${pid}'; wait`], { limit: 1000 }),
    /did not end within/
  )
  const child = Number(readFileSync(pid, 'utf8'))
  await gone(child)
  // Also what ignores the milder signal, though the program itself ended at it.
  await assert.rejects(
    runToEnd('sh', ['-c', `sh -c 'trap "" TERM; echo $$ > "${pid}"; sleep 60 & wait' & wait`], {
      limit: 1000,
    }),
    /did not end within/
  )
  await gone(Number(readFileSync(pid, 'utf8')))
  // And one whose output something holds open that left its group.
  const apart = `use POSIX; fork and exit; setsid; open my $to, '>', '${pid}'; print $to $$; close $to; sleep 60`
  await assert.rejects(
    runToEnd('perl', ['-e', apart], { limit: 500, grace: 500, read: () => {} }),
    /did not end within/
  )
  process.kill(Number(readFileSync(pid, 'utf8')))
  // The end of the gate also ends one that ignores a milder signal.
  const deaf = runToEnd('sh', ['-c', 'trap "" TERM HUP; sleep 60 & wait'], {})
  await delay(200)
  stopAll()
  await assert.rejects(deaf, /sh .*failed/)
  await assert.rejects(runToEnd('sh', ['-c', 'exit 3'], {}), /sh .*failed/)
  await assert.rejects(runToEnd('no-such-program', [], {}), /no-such-program is missing/)
})

describe('the test services', () => {
  const root = temporary(targets)
  test('reachable loopback services are taken from the environment', async () => {
    const service = createServer((_, response) => response.end()).listen(0, '127.0.0.1')
    await new Promise((resolve) => service.once('listening', resolve))
    const address = `http://127.0.0.1:${service.address().port}`
    const named = { MILO_TEST_DYNAMODB_ENDPOINT: address, MILO_TEST_OBJECT_ENDPOINT: address }
    try {
      assert.deepEqual(await testServices(named, root), named)
      await assert.rejects(testServices({ ...named, MILO_ENVIRONMENT: 'production' }, root), /local test/)
      for (const name of Object.keys(named))
        await assert.rejects(
          testServices({ ...named, [name]: 'http://dynamodb.example.test' }, root),
          new RegExp(`${name} must name a loopback`)
        )
    } finally {
      service.close()
    }
    await assert.rejects(testServices(named, root), /is not reachable; start it with bun run local:up/)
  })
})

describe('cargo-deny', () => {
  /** Runs `call` with a PATH that holds no cargo-deny. */
  async function without(call) {
    const path = process.env.PATH
    process.env.PATH = path
      .split(delimiter)
      .filter((entry) => !existsSync(join(entry, 'cargo-deny')))
      .join(delimiter)
    try {
      return await call()
    } finally {
      process.env.PATH = path
    }
  }

  test('is refused where it is missing and the repository names no archive of it', async () => {
    await assert.rejects(
      without(() => cargoDeny({ directory: temporary(), platform: 'linux-arm64' })),
      new RegExp(`cargo-deny ${DENY_VERSION.replaceAll('.', '\\.')} .*missing`)
    )
  })

  test('is taken from its archive once, and only from the pinned one', async () => {
    const source = temporary()
    write(source, { 'cargo-deny-0/cargo-deny': '#!/bin/sh\necho "cargo-deny 0.0.0"\n' })
    assert.equal(spawnSync('tar', ['-czf', join(source, 'archive'), '-C', source, 'cargo-deny-0']).status, 0)
    const bytes = readFileSync(join(source, 'archive'))
    let requests = 0
    const service = createServer((_, response) => {
      requests++
      response.end(bytes)
    }).listen(0, '127.0.0.1')
    await new Promise((resolve) => service.once('listening', resolve))
    const url = `http://127.0.0.1:${service.address().port}/cargo-deny.tar.gz`
    const take = (directory, sha256) =>
      without(() => cargoDeny({ directory, archive: { url, sha256 }, platform: 'darwin-arm64' }))
    try {
      const refused = join(temporary(), 'tools')
      await assert.rejects(take(refused, '0'.repeat(64)), /not the pinned archive/)
      assert.equal(existsSync(refused), false)
      const directory = join(temporary(), 'tools')
      const digest = createHash('sha256').update(bytes).digest('hex')
      const program = await take(directory, digest)
      assert.match(readFileSync(program, 'utf8'), /cargo-deny 0\.0\.0/)
      assert.deepEqual(readdirSync(directory), [`cargo-deny-${DENY_VERSION}`])
      assert.equal(await take(directory, digest), program)
      assert.equal(requests, 2)
    } finally {
      service.close()
    }
  })

  /** What cargo-deny says of a workspace whose crate `parent` depends on `name` with `features`, from `source`. */
  const judged = ({ parent = 'milo-api', ...crate }) => {
    const server = temporary()
    const manifest = join(server, 'Cargo.toml')
    const id = (name, source) => `${source}#${name}@1.0.0`
    const registry = 'registry+https://github.com/rust-lang/crates.io-index'
    const [own, foreign] = [id(parent, `path+file://${server}`), id(crate.name, crate.source ?? registry)]
    const packaged = (name, more) => ({
      name,
      version: '1.0.0',
      dependencies: [],
      targets: [],
      features: {},
      manifest_path: manifest,
      metadata: null,
      publish: null,
      authors: [],
      categories: [],
      keywords: [],
      readme: null,
      repository: null,
      homepage: null,
      documentation: null,
      edition: '2024',
      links: null,
      default_run: null,
      rust_version: null,
      license: 'MIT',
      license_file: null,
      description: null,
      source: null,
      ...more,
    })
    const metadata = {
      packages: [
        packaged(parent, {
          id: own,
          dependencies: [
            {
              name: crate.name,
              source: crate.source ?? registry,
              req: '^1',
              kind: null,
              rename: null,
              optional: false,
              uses_default_features: false,
              features: crate.features ?? [],
              target: null,
              registry: null,
            },
          ],
        }),
        packaged(crate.name, {
          id: foreign,
          source: crate.source ?? registry,
          features: Object.fromEntries((crate.features ?? []).map((name) => [name, []])),
        }),
      ],
      workspace_members: [own],
      workspace_default_members: [own],
      resolve: {
        nodes: [
          {
            id: own,
            dependencies: [foreign],
            deps: [
              {
                name: crate.name.replaceAll('-', '_'),
                pkg: foreign,
                dep_kinds: [{ kind: null, target: null }],
              },
            ],
            features: [],
          },
          { id: foreign, dependencies: [], deps: [], features: crate.features ?? [] },
        ],
        root: null,
      },
      target_directory: join(server, 'target'),
      version: 1,
      workspace_root: server,
      metadata: null,
    }
    write(server, { 'Cargo.toml': '[workspace]\n', 'metadata.json': JSON.stringify(metadata) })
    const result = spawnSync(
      deny,
      [
        ...['--manifest-path', manifest, '--metadata-path', join(server, 'metadata.json'), '--offline'],
        ...['--config', join(ROOT, 'server/deny.toml'), 'check', 'bans', 'sources'],
      ],
      { encoding: 'utf8' }
    )
    return { passed: result.status === 0, output: result.stdout + result.stderr }
  }
  const kept = join(ROOT, `.milo/tools/cargo-deny-${DENY_VERSION}/cargo-deny`)
  const deny = denyVersion() === DENY_VERSION ? 'cargo-deny' : kept

  test.skipIf(denyVersion(deny) !== DENY_VERSION)(
    'refuses the crates and the sources the server does without',
    () => {
      const sound = judged({ name: 'plain' })
      assert.ok(sound.passed, sound.output)
      // In the tests' own crate, which no executable holds.
      assert.ok(judged({ name: 'rsa', parent: 'milo-apitest' }).passed)
      const banned = (name) => [{ name }, new RegExp(`crate '${name} = \\S+' is explicitly banned`)]
      const unwrapped = (name) => [
        { name },
        new RegExp(`banned crate '${name} = \\S+' was not marked as a wrapper`),
      ]
      for (const [crate, reason] of [
        ...['openssl-sys', 'aws-lc-sys', 'aws-lc-rs', 'native-tls', 'chrono'].map(banned),
        ...['rsa', 'url'].map(unwrapped),
        [
          { name: 'jiff', features: ['tz-system'] },
          /feature 'tz-system' for crate 'jiff = \S+' is explicitly denied/,
        ],
        [
          { name: 'plain', source: 'git+https://example.test/plain?rev=1#0123456789' },
          /'git' source not explicitly/,
        ],
        [
          { name: 'plain', source: 'registry+https://example.test/index' },
          /'registry' source not explicitly/,
        ],
      ]) {
        const { passed, output } = judged(crate)
        assert.equal(passed, false, crate.name)
        assert.match(output, reason, crate.name)
      }
    }
  )
})
