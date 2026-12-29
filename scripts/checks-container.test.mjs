import assert from 'node:assert/strict'
import { execFileSync, spawnSync } from 'node:child_process'
import {
  chmodSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  readlinkSync,
  readdirSync,
  rmSync,
  statSync,
  symlinkSync,
  utimesSync,
  writeFileSync,
} from 'node:fs'
import { tmpdir } from 'node:os'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { afterEach, test } from 'vitest'
import { requireArm64 } from './architecture.mjs'
import { alwaysRun } from './go-tests.mjs'
import { copyWorkingTree, imageSettings, moduleProxy, unmetConditions } from './checks-container.mjs'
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
  go: /^go (\S+)$/m.exec(read('server/go.mod'))[1],
}
/** A machine that has every declared tool, changed by `changes`. */
function machine({ tools = {}, ...changes } = {}) {
  const answers = {
    bun: declared.bun,
    go: `go${declared.go}`,
    git: 'git version 2.50.0',
    '/usr/bin/bwrap': 'bubblewrap 0.9.0',
    '/usr/bin/unshare': 'unshare from util-linux 2.39',
    ...tools,
  }
  return { platform: 'linux', tool: (name) => answers[name], ...changes }
}

test('a Linux machine with every declared tool runs the checks directly', () => {
  assert.deepEqual(unmetConditions(ROOT, machine()), [])
})

test('one missing tool, another version, or another system takes the checks to containers and is named', () => {
  for (const [changes, named] of [
    [{ platform: 'darwin' }, /macOS/],
    [{ tools: { bun: null } }, /Bun is missing/],
    [{ tools: { bun: '1.0.0' } }, /Bun is 1\.0\.0/],
    [{ tools: { go: 'go1.0.1' } }, /Go is 1\.0\.1/],
    [{ tools: { go: null } }, /Go is missing/],
    [{ tools: { git: null } }, /Git/],
    [{ tools: { '/usr/bin/bwrap': null } }, /bubblewrap/],
    [{ tools: { '/usr/bin/unshare': null } }, /util-linux/],
  ]) {
    const unmet = unmetConditions(ROOT, machine(changes))
    assert.equal(unmet.length, 1, String(named))
    assert.match(unmet[0], named)
  }
  assert.equal(unmetConditions(ROOT, machine({ tools: { go: null, git: null } })).length, 2)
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

test('a file and a directory have the same time in every copy, until the file changes', () => {
  const root = temporary()
  execFileSync('git', ['init', '--quiet', root])
  mkdirSync(join(root, 'testdata'))
  writeFileSync(join(root, 'testdata/a.json'), '1')
  writeFileSync(join(root, 'testdata/b.json'), '1')
  const times = () => {
    const copy = temporary()
    copyWorkingTree(root, copy)
    return ['testdata', 'testdata/a.json', 'testdata/b.json'].map(
      (path) => statSync(join(copy, path)).mtimeMs
    )
  }
  const [directory, a, b] = times()
  // As after `git switch` and back.
  utimesSync(join(root, 'testdata/a.json'), 1, 1)
  assert.deepEqual(times(), [directory, a, b])
  writeFileSync(join(root, 'testdata/a.json'), '2')
  const [, edited, kept] = times()
  assert.notEqual(edited, a)
  assert.equal(kept, b)
})

test('a Go package whose tests use what the test cache cannot see runs every time', () => {
  const server = temporary()
  const write = (path, text) => {
    mkdirSync(dirname(join(server, path)), { recursive: true })
    writeFileSync(join(server, path), text)
  }
  write('internal/plain/a_test.go', 'package plain')
  write('internal/runs/a_test.go', 'import "os/exec"')
  write('internal/files/a_test.go', 'raw, err := os.ReadFile(filepath.Join(apitest.Root(), "SPEC.md"))')
  write('internal/runtime/task/a_test.go', 'package task')
  assert.deepEqual(alwaysRun(server), ['internal/files', 'internal/runs', 'internal/runtime/task'])
})

test('the check image is built from the versions the repository declares', async () => {
  const settings = await imageSettings(ROOT)
  assert.ok(settings.MILO_CHECKS_BUN_URL.includes(`bun-linux-aarch64-${declared.bun}.`))
  assert.ok(settings.MILO_CHECKS_GO_URL.includes(`go${declared.go}.linux-arm64`))
  // The base Milo's own part of the Code Runtime image stands on, which has no Node.js.
  const image = read('packages/runner/AgentCore.Dockerfile')
  assert.ok(image.includes(`${settings.MILO_CHECKS_BASE_IMAGE} AS runtime\n`))
  assert.doesNotMatch(settings.MILO_CHECKS_BASE_IMAGE, /node/)
})

test('Go modules come from where this machine takes them, unless the address holds a credential', () => {
  const host = (value) => () => value
  assert.equal(moduleProxy({}, host('direct')), 'direct')
  assert.equal(
    moduleProxy({ GOPROXY: 'https://proxy.example,direct' }, host('off')),
    'https://proxy.example,direct'
  )
  assert.equal(moduleProxy({ GOPROXY: 'https://user:secret@proxy.example' }, host('direct')), '')
  // A machine without Go.
  assert.equal(moduleProxy({}, host(null)), '')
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
  // Only where Go modules come from.
  assert.deepEqual(services.checks.environment, { GOPROXY: '' })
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

/** Runs the checks with those of `failing` failing, and answers the result and what each way was asked to run. */
async function checked({ contained, failing = [], start = async () => {}, reason = () => undefined }) {
  const asked = { containers: [], direct: [] }
  const way = (name) => async (check) => {
    asked[name].push(check)
    return !failing.includes(check)
  }
  let closed = 0
  const containers = { start, run: way('containers'), reason, close: async () => void closed++ }
  const result = await runChecks({ containers: contained ? containers : null, direct: way('direct') })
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

test('the way taken is named with each condition the machine does not meet', () => {
  assert.match(chosenWay([]), /directly/)
  const way = chosenWay(['Go is missing, not 1.2.3', 'Git is missing'])
  assert.ok(
    /containers/.test(way) && way.includes('Go is missing, not 1.2.3') && way.includes('Git is missing')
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
