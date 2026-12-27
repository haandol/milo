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
  symlinkSync,
  writeFileSync,
} from 'node:fs'
import { tmpdir } from 'node:os'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { afterEach, test } from 'vitest'
import { copyWorkingTree, imageSettings, moduleProxy, unmetConditions } from './checks-container.mjs'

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
  node: /(\d+\.\d+\.\d+)/.exec(JSON.parse(read('package.json')).engines.node)[1],
  pnpm: JSON.parse(read('package.json')).packageManager.replace('pnpm@', ''),
  go: /^go (\S+)$/m.exec(read('server/go.mod'))[1],
}
/** A machine that has every declared tool, changed by `changes`. */
function machine({ tools = {}, ...changes } = {}) {
  const answers = {
    pnpm: declared.pnpm,
    go: `go${declared.go}`,
    git: 'git version 2.50.0',
    '/usr/bin/bwrap': 'bubblewrap 0.9.0',
    '/usr/bin/unshare': 'unshare from util-linux 2.39',
    ...tools,
  }
  return { platform: 'linux', node: declared.node, tool: (name) => answers[name], browser: true, ...changes }
}

test('a Linux machine with every declared tool runs the checks directly', () => {
  assert.deepEqual(unmetConditions(ROOT, machine()), [])
})

test('one missing tool, another version, or another system takes the checks to containers and is named', () => {
  const [major, minor, patch] = declared.node.split('.').map(Number)
  for (const [changes, named] of [
    [{ platform: 'darwin' }, /macOS/],
    [{ node: `${major}.${minor - 1}.${patch}` }, /Node\.js/],
    [{ node: `${major + 1}.0.0` }, /Node\.js/],
    [{ tools: { pnpm: '1.0.0' } }, /pnpm is 1\.0\.0/],
    [{ tools: { go: 'go1.0.1' } }, /Go is 1\.0\.1/],
    [{ tools: { go: null } }, /Go is missing/],
    [{ tools: { git: null } }, /Git/],
    [{ tools: { '/usr/bin/bwrap': null } }, /bubblewrap/],
    [{ tools: { '/usr/bin/unshare': null } }, /util-linux/],
    [{ browser: false }, /Chromium/],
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
  const index = readFileSync(join(root, '.git/index'))

  const copy = temporary()
  copyWorkingTree(root, copy)
  assert.deepEqual(readdirSync(copy).sort(), ['.gitignore', 'link', 'run.sh', 'src'])
  assert.deepEqual(readdirSync(join(copy, 'src')).sort(), ['Tracked.ts', 'new file.ts'])
  assert.equal(readFileSync(join(copy, 'src/Tracked.ts'), 'utf8'), 'edited')
  assert.equal(readlinkSync(join(copy, 'link')), 'src/Tracked.ts')
  assert.equal(spawnSync(join(copy, 'run.sh')).status, 0)
  assert.deepEqual(readFileSync(join(root, '.git/index')), index)
})

test('the check image is built from the versions the repository declares', async () => {
  const settings = await imageSettings(ROOT)
  assert.equal(settings.MILO_CHECKS_PACKAGE_MANAGER, `pnpm@${declared.pnpm}`)
  assert.ok(settings.MILO_CHECKS_GO_URL.includes(`go${declared.go}.linux-arm64`))
  assert.ok(settings.MILO_CHECKS_NODE_URL.includes(`v${declared.node}-linux-arm64`))
  const playwright = JSON.parse(read('package.json')).devDependencies['@playwright/test']
  assert.ok(settings.MILO_CHECKS_BROWSER_IMAGE.includes(`:v${playwright}-`))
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
  const files = ['compose.yaml', 'compose.checks.yaml', ...more].flatMap((file) => ['--file', file])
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
    assert.deepEqual(loose((await resolved()).checks), [])
    const chosen = await resolved('compose.unconfined.yaml', 'compose.checks.unconfined.yaml')
    assert.ok(loose(chosen.checks).length > 0)
    assert.ok(chosen.checks.security_opt.includes('no-new-privileges:true'))
    for (const name of ['dynamodb-test', 'objects']) assert.deepEqual(loose(chosen[name]), [], name)
  }
)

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
