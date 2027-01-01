// One AWS Emulator in a container of its own, reachable on this machine's loopback only, and the environment
// that points a client at it with the credentials it made for this run.
import { spawnSync } from 'node:child_process'
import { randomBytes, randomInt } from 'node:crypto'
import { chmodSync, existsSync, mkdirSync } from 'node:fs'
import { createServer } from 'node:net'
import { devNull } from 'node:os'
import { join } from 'node:path'
import { requireValue } from '../cloud/common.mjs'
import { command, pause } from '../cloud/deploy/shell.mjs'

const VERSION = '1.0.1384'
const IMAGE = `milo-aws-emulator:${VERSION}`
/** The ports of the endpoints it opens for resources: the registry, the distribution and the Function URL. */
const ENDPOINT_PORTS = 20
/** The account of every resource in the emulator. */
export const EMULATOR_ACCOUNT = '000000000000'

const free = (port) =>
  new Promise((done) => {
    const server = createServer()
    server.once('error', () => done(false))
    server.listen(port, '127.0.0.1', () => server.close(() => done(true)))
  })

/** The first of `count` ports in a row that nothing on this machine's loopback listens on. */
async function freePorts(count) {
  for (let attempt = 0; attempt < 50; attempt += 1) {
    const first = randomInt(20_000, 32_000 - count)
    const all = await Promise.all(Array.from({ length: count }, (_, index) => free(first + index)))
    if (all.every(Boolean)) return first
  }
  throw new Error(`No ${count} free ports in a row on 127.0.0.1`)
}

/** The variables an AWS identity can come from, besides the two files. */
const IDENTITY = [
  'AWS_PROFILE',
  'AWS_DEFAULT_PROFILE',
  'AWS_ACCESS_KEY_ID',
  'AWS_SECRET_ACCESS_KEY',
  'AWS_SESSION_TOKEN',
  'AWS_ROLE_ARN',
  'AWS_WEB_IDENTITY_TOKEN_FILE',
  'AWS_CONTAINER_CREDENTIALS_RELATIVE_URI',
  'AWS_CONTAINER_CREDENTIALS_FULL_URI',
]

/**
 * Take this machine's AWS identity away from this process and all it starts. A call that is made without the emulator's
 * environment by mistake then has no credentials, where it would have changed the account this machine is signed in to.
 */
export function withoutAwsIdentity(env = process.env) {
  for (const name of IDENTITY) delete env[name]
  env.AWS_SHARED_CREDENTIALS_FILE = devNull
  env.AWS_CONFIG_FILE = devNull
  env.AWS_EC2_METADATA_DISABLED = 'true'
}

/**
 * The variables that point the AWS CLI, the CDK and an SDK at the emulator. The machine's own profiles and
 * credentials are taken away, not only overridden, so no call can reach an AWS account.
 */
export function emulatorEnvironment({ endpoint, files, region }) {
  return {
    AWS_ENDPOINT_URL: endpoint,
    AWS_SHARED_CREDENTIALS_FILE: join(files, 'emulator_credentials'),
    AWS_CONFIG_FILE: join(files, 'config'),
    AWS_CA_BUNDLE: join(files, 'ca.pem'),
    NODE_EXTRA_CA_CERTS: join(files, 'ca.pem'),
    AWS_REGION: region,
    AWS_DEFAULT_REGION: region,
    AWS_DISABLE_HOST_PREFIX_INJECTION: 'true',
    AWS_EC2_METADATA_DISABLED: 'true',
    AWS_IGNORE_CONFIGURED_ENDPOINT_URLS: undefined,
    ...Object.fromEntries(IDENTITY.map((name) => [name, undefined])),
  }
}

/** Build the emulator's image and start it; `work` is this run's private directory. */
export async function startEmulator({ work, region }) {
  await command('docker', ['build', '-q', '-t', IMAGE, '-f', 'config/Emulator.Dockerfile', 'config'])
  const name = `milo-connections-${randomBytes(4).toString('hex')}`
  const home = join(work, 'emulator')
  mkdirSync(home)
  chmodSync(home, 0o700)
  const user = process.platform === 'linux' ? ['--user', `${process.getuid()}:${process.getgid()}`] : []
  const stop = () => command('docker', ['rm', '--force', '--volumes', name]).then(() => {})
  const run = async (attempts = 3) => {
    const port = await freePorts(ENDPOINT_PORTS + 1)
    const endpoints = `${port + 1}-${port + ENDPOINT_PORTS}`
    const container = [
      '--detach',
      '--name',
      name,
      ...user,
      '--memory=3g',
      '--memory-swap=3g',
      '--cap-drop=ALL',
      '--security-opt=no-new-privileges',
      '--publish',
      `127.0.0.1:${port}:${port}`,
      '--publish',
      `127.0.0.1:${endpoints}:${endpoints}`,
      '--env',
      `EMULATOR_LISTENER_PORT_RANGE=${endpoints}`,
      '--volume',
      `${home}:/home/emulator/.aws/emulator`,
    ]
    const options = ['--port', String(port), '--telemetry', 'off']
    try {
      await command('docker', ['run', ...container, IMAGE, ...options], { errors: true })
      return port
    } catch (error) {
      // Another program, or another emulator that starts now, took one of the ports after they were found free.
      if (attempts === 1 || !/port is already allocated|address already in use/i.test(error.errors))
        throw error
      await stop()
      return run(attempts - 1)
    }
  }
  try {
    const port = await run()
    const files = join(home, String(port))
    const endpoint = `https://127.0.0.1:${port}`
    const environment = emulatorEnvironment({ endpoint, files, region })
    const deadline = Date.now() + 60_000
    for (;;) {
      if (existsSync(join(files, 'emulator_credentials'))) {
        const identity = await command('aws', ['sts', 'get-caller-identity', '--output', 'json'], {
          env: environment,
          errors: true,
        }).catch(() => null)
        if (identity) {
          requireValue(
            JSON.parse(identity).Account === EMULATOR_ACCOUNT,
            'The endpoint is not the emulator: it answered with another account'
          )
          break
        }
      }
      requireValue(Date.now() < deadline, `AWS Emulator did not start; see docker logs ${name}`)
      await pause(300)
    }
    return { name, port, endpoint, files, environment, stop, logs: () => containerLogs(name) }
  } catch (error) {
    await stop().catch(() => {})
    throw error
  }
}

/** A container's log, both streams. */
export function containerLogs(name) {
  const { stdout, stderr } = spawnSync('docker', ['logs', name], { encoding: 'utf8', maxBuffer: 1 << 28 })
  return `${stdout}${stderr}`
}
