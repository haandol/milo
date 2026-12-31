import assert from 'node:assert/strict'
import { execFileSync, spawnSync } from 'node:child_process'
import {
  chmodSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  readlinkSync,
  readdirSync,
  rmSync,
  symlinkSync,
  writeFileSync,
} from 'node:fs'
import { tmpdir } from 'node:os'
import { delimiter, dirname, join } from 'node:path'
import { setTimeout as delay } from 'node:timers/promises'
import { fileURLToPath } from 'node:url'
import { afterEach, test } from 'vitest'
import { requireArm64 } from './architecture.mjs'
import { CHECK_TOOLCHAINS } from '../packages/infra/src/toolchains.ts'
import {
  CheckContainers,
  DirectChecks,
  copyWorkingTree,
  imageSettings,
  unmetConditions,
} from './checks-container.mjs'
import { STAGES, chosenWay, runChecks } from './checks-run.mjs'

const ROOT = fileURLToPath(new URL('..', import.meta.url))
const directories = []
afterEach(() => {
  for (const directory of directories.splice(0)) rmSync(directory, { recursive: true, force: true })
})
function temporary() {
  const directory = mkdtempSync(join(tmpdir(), 'milo-checks-test-'))
  directories.push(directory)
  return directory
}

const read = (path) => readFileSync(join(ROOT, path), 'utf8')
const declared = {
  bun: JSON.parse(read('package.json')).engines.bun,
  rust: /^channel = "(\S+)"$/m.exec(read('server/rust-toolchain.toml'))[1],
}
/** A machine that has every declared tool, changed by `changes`; a tool that answers null is missing. */
function machine({ tools = {}, ...changes } = {}) {
  const answers = {
    'bun --version': declared.bun,
    'rustc --version': `rustc ${declared.rust} (0123456789 2026-01-01)`,
    'cargo clippy --version': 'clippy 0.1.0',
    'cargo fmt --version': 'rustfmt 1.0.0',
    'cargo-deny --version': `cargo-deny ${CHECK_TOOLCHAINS.deny.version}`,
    'cc --version': 'cc 14.2.0',
    'ar --version': 'GNU ar 2.44',
    'git --version': 'git version 2.50.0',
    '/usr/bin/bwrap --version': 'bubblewrap 0.9.0',
    '/usr/bin/unshare --version': 'unshare from util-linux 2.39',
    ...tools,
  }
  const tool = (command, args) => {
    // Whether the standard library of the last argument's target is there.
    const name = command === 'sh' ? args.at(-1) : [command, ...args].join(' ')
    return answers[name] === undefined && command === 'sh' ? '' : answers[name]
  }
  return { platform: 'linux', tool, ...changes }
}

test('a Linux machine with every declared tool runs the checks directly', () => {
  assert.deepEqual(unmetConditions(ROOT, machine()), [])
})

test('one missing tool, another version, or another system takes the checks to containers and is named', () => {
  for (const [changes, named] of [
    [{ platform: 'darwin' }, /macOS/],
    [{ tools: { 'bun --version': null } }, /Bun is missing/],
    [{ tools: { 'bun --version': '1.0.0' } }, /Bun is 1\.0\.0/],
    [{ tools: { 'rustc --version': 'rustc 1.0.1 (0123456789 2015-01-01)' } }, /Rust is 1\.0\.1/],
    [{ tools: { 'rustc --version': null } }, /Rust is missing/],
    [{ tools: { 'cargo clippy --version': null } }, /clippy is missing/],
    [{ tools: { 'cargo fmt --version': null } }, /rustfmt is missing/],
    [{ tools: { 'aarch64-unknown-linux-musl': null } }, /library for aarch64-unknown-linux-musl/],
    [{ tools: { 'wasm32-unknown-unknown': null } }, /library for wasm32-unknown-unknown/],
    [{ tools: { 'cargo-deny --version': 'cargo-deny 0.1.0' } }, /cargo-deny is 0\.1\.0/],
    [{ tools: { 'cargo-deny --version': null } }, /cargo-deny is missing/],
    [{ tools: { 'cc --version': null } }, /C compiler/],
    [{ tools: { 'ar --version': null } }, /archiver/],
    [{ tools: { 'git --version': null } }, /Git/],
    [{ tools: { '/usr/bin/bwrap --version': null } }, /bubblewrap/],
    [{ tools: { '/usr/bin/unshare --version': null } }, /util-linux/],
  ]) {
    const unmet = unmetConditions(ROOT, machine(changes))
    assert.equal(unmet.length, 1, String(named))
    assert.match(unmet[0], named)
  }
  const both = machine({ tools: { 'cargo-deny --version': null, 'git --version': null } })
  assert.equal(unmetConditions(ROOT, both).length, 2)
})

test('the copy holds tracked and new files as they are now, and nothing Git ignores', () => {
  const root = temporary()
  const git = (...args) =>
    execFileSync('git', ['-C', root, '-c', 'user.name=t', '-c', 'user.email=t@example.test', ...args])
  const write = (path, text) => {
    mkdirSync(dirname(join(root, path)), { recursive: true })
    writeFileSync(join(root, path), text)
  }
  git('init', '--quiet')
  write('.gitignore', '.env\nprivate/\n')
  write('src/Tracked.ts', 'before')
  write('src/deleted.ts', 'gone')
  write('run.sh', '#!/bin/sh\n')
  chmodSync(join(root, 'run.sh'), 0o755)
  symlinkSync('src/Tracked.ts', join(root, 'link'))
  git('add', '--all')
  write('src/Tracked.ts', 'edited')
  rmSync(join(root, 'src/deleted.ts'))
  write('src/new file.ts', 'new')
  write('.env', 'KEY=secret')
  write('private/token', 'secret')
  git('update-ref', 'refs/tags/kept', git('hash-object', '-w', join(root, '.gitignore')).toString().trim())
  git('config', 'core.hooksPath', 'hooks')
  const repository = () => [
    // Before the index, which it refreshes.
    git('status', '--porcelain').toString(),
    readFileSync(join(root, '.git/index')),
    readFileSync(join(root, '.git/config'), 'utf8'),
    git('for-each-ref').toString(),
  ]
  const before = repository()

  const copy = temporary()
  copyWorkingTree(root, copy)
  assert.deepEqual(readdirSync(copy).sort(), ['.gitignore', 'link', 'run.sh', 'src'])
  assert.deepEqual(readdirSync(join(copy, 'src')).sort(), ['Tracked.ts', 'new file.ts'])
  assert.equal(readFileSync(join(copy, 'src/Tracked.ts'), 'utf8'), 'edited')
  assert.equal(readlinkSync(join(copy, 'link')), 'src/Tracked.ts')
  assert.equal(spawnSync(join(copy, 'run.sh')).status, 0)
  // Its branches, index, hooks and changes are as they were.
  assert.deepEqual(repository(), before)
})

test('the check image is built from the versions the repository declares', async () => {
  const settings = await imageSettings(ROOT)
  const words = settings.MILO_CHECKS_TOOLCHAINS.split(' ')
  assert.equal(words.length % 4, 0)
  const archives = Array.from({ length: words.length / 4 }, (_, index) =>
    words.slice(4 * index, 4 * index + 4)
  )
  for (const [directory, strip, sha256, url] of archives) {
    assert.match(directory, /^\/[a-z/-]+$/)
    assert.match(strip, /^\d$/)
    assert.match(sha256, /^[0-9a-f]{64}$/)
    assert.match(url, /^https:\/\//)
  }
  const from = (part) => archives.filter(([, , , url]) => url.includes(part)).length
  assert.equal(from(`bun-linux-aarch64-${declared.bun}.`), 1)
  // The compiler, cargo, clippy, rustfmt and the standard library of the executables and of the plugin's checker.
  for (const part of ['rustc', 'cargo', 'clippy', 'rustfmt'])
    assert.equal(from(`/${part}-${declared.rust}-aarch64-unknown-linux-`), 1, part)
  for (const target of ['aarch64-unknown-linux-musl', 'wasm32-unknown-unknown'])
    assert.equal(from(`/rust-std-${declared.rust}-${target}`), 1, target)
  assert.equal(from(`cargo-deny-${CHECK_TOOLCHAINS.deny.version}-aarch64-`), 1)
  // Every directory of programs belongs to one of them.
  for (const bin of settings.MILO_CHECKS_TOOLCHAIN_PATH.split(':'))
    assert.ok(
      archives.some(([directory]) => bin === directory || bin.startsWith(`${directory}/`)),
      bin
    )
  // The base Milo's own part of the Code Runtime image stands on, which has no Node.js.
  const image = read('packages/runner/AgentCore.Dockerfile')
  assert.ok(image.includes(`${settings.MILO_CHECKS_BASE_IMAGE} AS runtime\n`))
  assert.doesNotMatch(settings.MILO_CHECKS_BASE_IMAGE, /node/)
})

const compose = spawnSync('docker', ['compose', 'version'], { stdio: 'ignore' }).status === 0
/** The check run's services as Compose resolves them. */
async function resolved(...more) {
  return services(['compose.yaml', 'compose.checks.yaml', ...more])
}
/** The services of the Compose files `names`, with those of every check. */
async function services(names) {
  const files = names.flatMap((file) => ['--file', file])
  const empty = join(temporary(), 'empty.env')
  writeFileSync(empty, '')
  const output = execFileSync(
    'docker',
    [
      'compose',
      ...files,
      '--env-file',
      empty,
      '--project-name',
      'milo-checks-test',
      ...['checks', 'gate', 'flow'].flatMap((profile) => ['--profile', profile]),
      'config',
      '--format',
      'json',
    ],
    {
      cwd: ROOT,
      encoding: 'utf8',
      env: { PATH: process.env.PATH, HOME: process.env.HOME, ...(await imageSettings(ROOT)) },
    }
  )
  return JSON.parse(output).services
}

test.skipIf(!compose)('the check containers publish nothing and receive nothing of the machine', async () => {
  const services = await resolved()
  for (const name of ['checks', 'dynamodb-test', 'objects']) {
    const service = services[name]
    assert.deepEqual(service.ports ?? [], [], name)
    // Only volumes Docker keeps: no path, and so no secret file or Docker socket, of the machine.
    for (const volume of service.volumes ?? []) assert.equal(volume.type, 'volume', name)
    assert.notEqual(service.privileged, true, name)
    assert.deepEqual(service.cap_drop ?? ['ALL'], ['ALL'], name)
  }
  assert.deepEqual(services.checks.environment ?? {}, {})
  for (const name of ['dynamodb-test', 'objects']) assert.equal(services[name].network_mode, 'service:checks')
})

test.skipIf(!compose)(
  "only the developer's choice loosens a container, and only one that isolates",
  async () => {
    const loose = (service) =>
      (service.security_opt ?? []).filter((option) => option !== 'no-new-privileges:true')
    const isolating = ['checks', 'runtime-gate', 'runtime-flow']
    const kept = await resolved()
    for (const name of isolating) assert.deepEqual(loose(kept[name]), [], name)
    const chosen = await resolved('compose.unconfined.yaml')
    for (const name of isolating) {
      assert.ok(loose(chosen[name]).length > 0, name)
      assert.ok(chosen[name].security_opt.includes('no-new-privileges:true'), name)
    }
    for (const name of ['dynamodb-test', 'objects']) assert.deepEqual(loose(chosen[name]), [], name)
  }
)

test.skipIf(!compose)(
  'the native gate receives no file or credential of the machine, and its Node.js is unusable',
  async () => {
    for (const { 'runtime-gate': runtime } of [await resolved(), await services(['compose.yaml'])]) {
      // The one mount hides the Node.js the image has for target repositories: nothing of Milo may need it.
      assert.deepEqual(
        runtime.volumes.map(({ source, target }) => [source, target]),
        [['/dev/null', '/usr/local/bin/node']]
      )
      assert.deepEqual(runtime.security_opt, ['no-new-privileges:true'])
      assert.deepEqual(runtime.environment ?? {}, {})
      assert.deepEqual(runtime.env_file ?? [], [])
      assert.deepEqual(runtime.ports ?? [], [])
    }
  }
)

test.skipIf(!compose)(
  'the delivery flows receive no credential of the machine and publish nothing',
  async () => {
    for (const { 'runtime-flow': runtime } of [await resolved(), await services(['compose.yaml'])]) {
      assert.deepEqual(
        (runtime.volumes ?? []).map((volume) => [volume.target, volume.read_only]),
        [['/repo/tests/fixtures', true]]
      )
      assert.deepEqual(Object.keys(runtime.environment).sort(), [
        'MILO_FLOW_OBJECT_ENDPOINT',
        'MILO_TEST_DYNAMODB_ENDPOINT',
      ])
      assert.deepEqual(runtime.ports ?? [], [])
      assert.deepEqual(runtime.security_opt, ['no-new-privileges:true'])
    }
  }
)

/**
 * The containers of a run in `root`, with a stand-in for Docker that notes the process group and the arguments of each
 * command. One whose arguments match `waits` runs until a signal ends it, which it notes too; one that matches `fails`
 * fails.
 */
function standIn(root, { waits = '(?!)', fails = '(?!)' } = {}) {
  const asked = join(root, 'asked')
  const docker = `#!/usr/bin/perl
    sub note { open my $to, '>>', '${asked}'; print $to getpgrp, " @_\\n"; close $to }
    $SIG{TERM} = sub { select undef, undef, undef, 0.2; note 'ended'; exit 143 };
    note @ARGV;
    sleep 60 if "@ARGV" =~ m{${waits}};
    exit 1 if "@ARGV" =~ m{${fails}};\n`
  writeFileSync(join(root, 'docker'), docker, { mode: 0o755 })
  const containers = new CheckContainers(root)
  containers.environment = { PATH: `${root}${delimiter}${process.env.PATH}` }
  const commands = () => {
    if (!existsSync(asked)) return []
    const lines = readFileSync(asked, 'utf8').trim().split('\n')
    return lines.map((line) => ({ group: line.split(' ')[0], command: line.slice(line.indexOf(' ')) }))
  }
  return { containers, commands }
}

test('the containers of a run are removed apart from the terminal, and after an interruption without a wait', async () => {
  // A terminal's signals reach a whole process group.
  const own = execFileSync('perl', ['-e', 'print getpgrp'], { encoding: 'utf8' })
  for (const isInterrupted of [false, true]) {
    const root = temporary()
    const { containers, commands } = standIn(root)
    await Promise.all([containers.close({ isInterrupted }), containers.close()])
    assert.ok(commands().every(({ group }) => group !== own))
    const steps = [/ exec .* leave$/, / down .*--volumes .*--remove-orphans/, / image rm /]
    const expected = steps.slice(isInterrupted ? 1 : 0)
    assert.equal(commands().length, expected.length)
    expected.forEach((step, index) => assert.match(commands()[index].command, step))
    assert.deepEqual(readdirSync(join(root, '.milo')), [])
  }
})

test('an interruption ends what Docker still does before the containers are removed', async () => {
  const { containers, commands } = standIn(temporary(), { waits: ' exec ' })
  const check = containers.run('lint')
  while (commands().length === 0) await delay(10)
  await containers.close({ isInterrupted: true })
  assert.equal(await check, false)
  const [asked, ended, removed] = commands().map(({ command }) => command)
  assert.match(asked, / exec .* lint$/)
  assert.equal(ended.trim(), 'ended')
  assert.match(removed, / down /)
})

test('a check that runs on the machine first finds its imports in the container, by their letter case', async () => {
  const { containers, commands } = standIn(temporary(), { fails: ' bun build ' })
  // The machine's own command would fail too: the run has no copy of its script.
  assert.equal(await containers.run('verify:tla:protocols'), false)
  assert.match(commands().at(-1).command, / exec .* bun build scripts\/verify-tla-protocols\.mjs /)
})

/** Runs the checks with those of `failing` failing, and answers the result and what each way was asked to run. */
async function checked({ contained, failing = [], start = async () => {}, reason = () => undefined }) {
  const asked = { containers: [], direct: [] }
  const way = (name) => async (check) => {
    asked[name].push(check)
    return !failing.includes(check)
  }
  let closed = 0
  const containers = { start, run: way('containers'), reason, close: async () => void closed++ }
  const direct = { run: way('direct'), reason }
  const result = await runChecks({ containers: contained ? containers : null, direct })
  return { ...result, asked, closed }
}

test('both ways run the same checks, each once and none the other way', async () => {
  const names = STAGES.flat(2).sort()
  for (const contained of [true, false]) {
    const { status, asked, results } = await checked({ contained })
    const [taken, other] = contained ? ['containers', 'direct'] : ['direct', 'containers']
    assert.equal(status, 'passed')
    assert.deepEqual(asked[taken].sort(), names)
    assert.deepEqual(asked[other], [])
    assert.deepEqual(results.map((one) => one.check).sort(), names)
  }
})

test('a check that failed is not repeated the other way, and the checks after it name why they did not run', async () => {
  for (const contained of [true, false]) {
    const { status, asked, results } = await checked({ contained, failing: ['server:verify'] })
    assert.equal(status, 'failed')
    assert.deepEqual(asked[contained ? 'direct' : 'containers'], [])
    assert.equal(results.filter((one) => one.check === 'server:verify').length, 1)
    assert.equal(results.find((one) => one.check === 'server:verify').status, 'failed')
    const skipped = results.find((one) => one.check === 'test:runtime')
    assert.equal(skipped.status, 'not run')
    assert.match(skipped.reason, /server:verify/)
  }
})

test('a container that stops during a check fails the run with the reason, and the containers are removed', async () => {
  const { status, results, closed } = await checked({
    contained: true,
    failing: ['test'],
    reason: () => 'dynamodb-test stopped before the check finished',
  })
  assert.equal(status, 'failed')
  assert.match(results.find((one) => one.check === 'test').reason, /dynamodb-test/)
  assert.equal(closed, 1)
})

test('a direct check that lost Docker or a test service fails the run with the reason', async () => {
  const gone = 'MILO_TEST_DYNAMODB_ENDPOINT (http://127.0.0.1:8007) is not reachable'
  const direct = (docker, services) =>
    new DirectChecks(ROOT, {
      tool: () => docker,
      services: async () => {
        if (!services) throw new Error(gone)
      },
    })
  const reason = (docker, services) => (name) => direct(docker, services).reason(name)
  for (const [failing, docker, services, expected] of [
    ['server:verify', 'linux', false, /8007/],
    ['test', 'linux', false, /8007/],
    ['test:runtime', null, false, /Docker/],
    ['test:flow', null, false, /Docker/],
    ['test:flow', 'linux', false, /8007/],
    ['verify:tla:protocols', null, true, /Docker/],
  ]) {
    const run = await checked({ contained: false, failing: [failing], reason: reason(docker, services) })
    assert.equal(run.status, 'failed')
    assert.match(run.results.find((one) => one.check === failing).reason, expected, failing)
  }
  // What answers, or what the check does not need, is no reason for its failure.
  for (const [name, docker, services] of [
    ['server:verify', null, true],
    ['test:runtime', 'linux', false],
    ['test:flow', 'linux', true],
    ['test', null, true],
    ['lint', null, false],
  ])
    assert.equal(await direct(docker, services).reason(name), undefined, name)
})

test('the way taken is named with each condition the machine does not meet', () => {
  assert.match(chosenWay([]), /directly/)
  const way = chosenWay(['Rust is missing, not 1.2.3', 'Git is missing'])
  assert.ok(
    /containers/.test(way) && way.includes('Rust is missing, not 1.2.3') && way.includes('Git is missing')
  )
})

test('a machine that is not ARM64 runs no check', () => {
  assert.throws(() => requireArm64('x64'), /ARM64/)
  requireArm64('arm64')
})

test('without Docker the full check fails, and names every check with the reason', () => {
  const bin = temporary()
  // Neither the tools a direct run needs nor a Docker that answers.
  writeFileSync(join(bin, 'docker'), '#!/bin/sh\nexit 1\n', { mode: 0o755 })
  const report = join(bin, 'report.json')
  const run = spawnSync(process.execPath, [join(ROOT, 'scripts/verify.mjs'), '--report', report], {
    cwd: ROOT,
    encoding: 'utf8',
    env: { PATH: bin },
  })
  assert.equal(run.status, 1)
  const result = JSON.parse(readFileSync(report, 'utf8'))
  assert.equal(result.status, 'failed')
  assert.equal(result.mode, 'containers')
  assert.ok(result.unmet.length > 0)
  assert.ok(result.results.length > 0)
  for (const check of result.results) {
    assert.equal(check.status, 'not run', check.check)
    assert.match(check.reason, /Docker/, check.check)
  }
  // The run's copy of the working tree is gone.
  const left = readdirSync(join(ROOT, '.milo')).filter((name) => name.startsWith(`checks-${run.pid}-`))
  assert.deepEqual(left, [])
})
