import assert from 'node:assert/strict'
import { execFileSync } from 'node:child_process'
import { createHash } from 'node:crypto'
import { mkdirSync, mkdtempSync, readFileSync, rmSync, symlinkSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { afterEach, test } from 'vitest'
import { DEVELOPMENT_COMMANDS, LOCAL_APP_COMMANDS, executablesRevision } from './cloud/build-go.mjs'
import { ROOT } from './cloud/common.mjs'

const directories = []
afterEach(() => {
  for (const directory of directories.splice(0)) rmSync(directory, { recursive: true, force: true })
})

/** A new directory holding `files` (name to contents). */
function executables(files) {
  const directory = mkdtempSync(join(tmpdir(), 'milo-executables-'))
  directories.push(directory)
  for (const [name, contents] of Object.entries(files)) writeFileSync(join(directory, name), contents)
  return directory
}

/** The executables the named stages of `dockerfile` copy from the `milo-executables` context. */
function copiedExecutables(dockerfile, stages) {
  const copied = []
  let stage
  for (const line of readFileSync(join(ROOT, dockerfile), 'utf8').split('\n')) {
    const from = /^FROM\s.*\sAS\s+(\S+)\s*$/i.exec(line)
    if (from) stage = from[1]
    const copy = /^COPY\s+--from=milo-executables\s+(?:--\S+\s+)*(.+)\s+\S+\/\s*$/.exec(line)
    if (copy && stages.includes(stage)) copied.push(...copy[1].split(/\s+/))
  }
  return copied
}

test('the local full stack builds exactly the executables its images copy', () => {
  const copied = [
    ...copiedExecutables('packages/runner/AgentCore.Dockerfile', ['runtime', 'development']),
    ...copiedExecutables('server/Control.Dockerfile', ['local']),
  ]
  assert.deepEqual([...LOCAL_APP_COMMANDS].sort(), [...new Set(copied)].sort())
  assert.equal(new Set(LOCAL_APP_COMMANDS).size, LOCAL_APP_COMMANDS.length)
  for (const command of DEVELOPMENT_COMMANDS) assert.ok(LOCAL_APP_COMMANDS.includes(command), command)
})

test('the executables revision is one build revision that follows every byte and name', () => {
  const files = { api: 'api bytes', worker: 'worker bytes' }
  const revision = executablesRevision(executables(files))
  assert.match(revision, /^[0-9a-f]{40}$/)
  assert.notEqual(revision, '0'.repeat(40))
  assert.equal(executablesRevision(executables(files)), revision)
  assert.notEqual(executablesRevision(executables({ ...files, worker: 'worker bytez' })), revision)
  assert.notEqual(executablesRevision(executables({ api: 'api bytes', workers: 'worker bytes' })), revision)
  assert.notEqual(executablesRevision(executables({ ...files, operator: '' })), revision)
  // Moving bytes between names is another build.
  assert.notEqual(executablesRevision(executables({ api: 'api bytesworker', worker: ' bytes' })), revision)
})

test('the executables revision refuses what is no regular file', () => {
  const directory = executables({ api: 'api bytes' })
  mkdirSync(join(directory, 'nested'))
  assert.throws(() => executablesRevision(directory))
  const linked = executables({ api: 'api bytes' })
  symlinkSync(join(linked, 'api'), join(linked, 'worker'))
  assert.throws(() => executablesRevision(linked))
})

/** Whether this host has Docker Compose, which resolves compose.yaml as `pnpm local` runs it. */
const compose = (() => {
  try {
    execFileSync('docker', ['compose', 'version'], { stdio: 'ignore' })
    return true
  } catch {
    return false
  }
})()

/**
 * The full stack's services as Compose resolves compose.yaml with `environment` alone: no installation `.env`
 * and none of the caller's Compose or Milo settings.
 */
function resolvedServices(environment = {}) {
  const directory = mkdtempSync(join(tmpdir(), 'milo-compose-'))
  directories.push(directory)
  const envFile = join(directory, 'empty.env')
  writeFileSync(envFile, '')
  const inherited = Object.fromEntries(
    Object.entries(process.env).filter(([name]) => !/^(MILO_|COMPOSE_)/.test(name))
  )
  const output = execFileSync(
    'docker',
    ['compose', '--env-file', envFile, '--profile', 'app', 'config', '--format', 'json'],
    { cwd: ROOT, encoding: 'utf8', env: { ...inherited, ...environment } }
  )
  return JSON.parse(output).services
}

/** The services that send the Code Runtime controls. */
const runtimeClients = (services) =>
  Object.entries(services).filter(([, service]) => service.environment?.MILO_RUNTIME_URL)

test.skipIf(!compose)('the full stack binds its control services to the runtime of the same build', () => {
  const revision = createHash('sha256').update('a local build').digest('hex').slice(0, 40)
  const services = resolvedServices({ MILO_LOCAL_REVISION: revision })
  assert.equal(services.runtime.build.args.MILO_REVISION, revision)
  const clients = runtimeClients(services)
  assert.deepEqual(clients.map(([name]) => name).sort(), ['api', 'worker'])
  for (const [name, service] of clients) {
    assert.equal(service.environment.MILO_RUNTIME_REVISION, revision, name)
    assert.equal(service.environment.MILO_RUNTIME_CONTRACT, 'current', name)
  }
  // Without `pnpm local --app`'s revision both sides get the one placeholder, which the control services refuse.
  const placeholder = resolvedServices()
  const unset = placeholder.runtime.build.args.MILO_REVISION
  assert.match(unset, /^[0-9a-f]{40}$/)
  assert.notEqual(unset, revision)
  for (const [name, service] of runtimeClients(placeholder))
    assert.equal(service.environment.MILO_RUNTIME_REVISION, unset, name)
})

test.skipIf(!compose)('the full stack keeps its ports on loopback and its containers hardened', () => {
  const services = resolvedServices()
  for (const [name, service] of Object.entries(services)) {
    for (const port of service.ports ?? []) assert.equal(port.host_ip, '127.0.0.1', `${name} ${port.target}`)
    for (const volume of service.volumes ?? []) assert.doesNotMatch(volume.source ?? '', /docker\.sock/, name)
    assert.notEqual(service.privileged, true, name)
  }
  const hardened = Object.entries(services).filter(
    ([name, service]) => name === 'runtime' || service.image === services.api.image
  )
  assert.ok(hardened.length > 1)
  for (const [name, service] of hardened) {
    assert.deepEqual(service.cap_drop, ['ALL'], name)
    assert.equal(service.read_only, true, name)
    assert.ok(service.security_opt.includes('no-new-privileges:true'), name)
  }
  assert.ok(services.runtime.security_opt.some((option) => option.startsWith('seccomp:')))
})

test.skipIf(!compose)('the full stack comes back whole when Docker restarts its containers', () => {
  const services = resolvedServices()
  const lasting = (service) => service.restart === 'unless-stopped'
  for (const [name, service] of Object.entries(services)) {
    if (!lasting(service)) continue
    // What a long-lived service waits on lasts too, unless it is a step that completes.
    for (const [dependency, { condition }] of Object.entries(service.depends_on ?? {}))
      if (condition !== 'service_completed_successfully')
        assert.ok(lasting(services[dependency]), `${name} -> ${dependency}`)
    // A container that joins another's network namespace keeps the one it joined when that owner restarts, so
    // the owner owns no other's namespace and the joiner restarts with it.
    const owner = /^service:(.+)$/.exec(service.network_mode ?? '')?.[1]
    if (owner) {
      assert.equal(services[owner].network_mode, undefined, `${name} -> ${owner}`)
      assert.equal(service.depends_on[owner].restart, true, `${name} -> ${owner}`)
    }
  }
})
