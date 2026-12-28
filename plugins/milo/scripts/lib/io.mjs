// The setup scripts' contact with the operator's machine: running the aws, git, gh and bun CLIs without a
// shell, handing a secret to a CLI through a short-lived private file, and the failure categories every
// subcommand reports. Nothing here prints a secret or a provider's error text.
import { spawn } from 'node:child_process'
import { createHash, randomUUID } from 'node:crypto'
import { closeSync, mkdtempSync, openSync, rmSync, writeFileSync } from 'node:fs'
import { homedir, tmpdir } from 'node:os'
import { dirname, join, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'

/** The plugin's own directory (plugins/milo), whatever directory an agent installed it to. */
export const PLUGIN_ROOT = resolve(dirname(fileURLToPath(import.meta.url)), '../..')

export const sha256 = (value) => createHash('sha256').update(value).digest('hex')

/**
 * A failure a subcommand reports: a fixed category, a message written here (never a provider's text) and
 * details that hold only identifiers such as an AWS error code.
 */
export class SetupError extends Error {
  /**
   * @param {string} category
   * @param {string} message
   * @param {Record<string, unknown>} [details]
   */
  constructor(category, message, details = {}) {
    super(message)
    this.name = 'SetupError'
    this.category = category
    this.details = details
  }
}

/** Whether a value is a SetupError. */
export const isSetupError = (error) => error instanceof SetupError

/**
 * Run a program without a shell. Resolves with its exit code and output; a program that cannot start resolves
 * with code 127. `input` is written to its standard input, so a secret never needs to be an argument.
 * With `log`, its output is appended to that file instead of being captured.
 * @param {string} program
 * @param {string[]} args
 * @param {{ cwd?: string, env?: Record<string, string | undefined>, input?: string, timeout?: number, log?: string }} [options]
 * @returns {Promise<{ code: number, stdout: string, stderr: string }>}
 */
export function exec(program, args, { cwd, env, input, timeout = 300_000, log } = {}) {
  return new Promise((done) => {
    let child
    const fd = log ? openSync(log, 'a', 0o600) : null
    try {
      child = spawn(program, args, {
        cwd,
        env: env ?? process.env,
        stdio: ['pipe', fd ?? 'pipe', fd ?? 'pipe'],
      })
    } catch {
      done({ code: 127, stdout: '', stderr: '' })
      return
    } finally {
      // The child holds its own copy of the log descriptor.
      if (fd !== null) closeSync(fd)
    }
    let stdout = ''
    let stderr = ''
    child.stdout?.setEncoding('utf8').on('data', (chunk) => (stdout += chunk))
    child.stderr?.setEncoding('utf8').on('data', (chunk) => (stderr += chunk))
    const timer = setTimeout(() => child.kill('SIGTERM'), timeout)
    child.on('error', () => {
      clearTimeout(timer)
      done({ code: 127, stdout, stderr })
    })
    child.on('close', (code) => {
      clearTimeout(timer)
      done({ code: code ?? 1, stdout, stderr })
    })
    child.stdin?.on('error', () => {})
    child.stdin?.end(input ?? '')
  })
}

/**
 * Start `bun <args>` in its own process group, detached from this one; it writes its own log. The
 * installation takes longer than an agent's command may run, so it continues after this returns. Like the skill's own
 * command, it reads neither the .env nor the bunfig.toml of the repository it runs in.
 * @param {string[]} args
 * @param {{ env?: Record<string, string | undefined> }} [options]
 * @returns {Promise<number | undefined>}
 */
export async function detach(args, { env } = {}) {
  const child = spawn('bun', ['--no-env-file', '--config=/dev/null', ...args], {
    detached: true,
    env: env ?? process.env,
    stdio: ['ignore', 'ignore', 'ignore'],
  })
  child.unref()
  return child.pid
}

/** The operator's machine: the real programs, network, clock and directories. */
export function systemIo() {
  return {
    exec,
    detach,
    fetch: globalThis.fetch.bind(globalThis),
    env: process.env,
    home: homedir(),
    tmp: tmpdir(),
    now: () => Date.now(),
    sleep: (ms) => new Promise((done) => setTimeout(done, ms)),
    uuid: () => randomUUID(),
    stdout: process.stdout,
    pluginRoot: PLUGIN_ROOT,
    script: fileURLToPath(new URL('../milo-setup.mjs', import.meta.url)),
    alive: (pid) => {
      try {
        process.kill(pid, 0)
        return true
      } catch {
        return false
      }
    },
  }
}

/**
 * Hand `content` to `use` as the path of a file only this user can read, in a new private directory that is
 * removed afterwards whatever happens. Secrets reach a CLI this way, never through its arguments.
 * @template T
 * @param {{ tmp: string }} io
 * @param {string} content
 * @param {(path: string) => Promise<T>} use
 * @returns {Promise<T>}
 */
export async function withSecretFile(io, content, use) {
  const directory = mkdtempSync(join(io.tmp, 'milo-setup-'))
  try {
    const path = join(directory, 'input.json')
    writeFileSync(path, content, { mode: 0o600 })
    return await use(path)
  } finally {
    rmSync(directory, { recursive: true, force: true })
  }
}

/** The AWS error code a failed CLI call names, or a category of its own when the CLI names none. */
export function awsErrorCode(stderr) {
  const named = /An error occurred \(([A-Za-z0-9_.]+)\)/.exec(stderr)
  if (named) return named[1]
  if (/Unable to locate credentials|NoCredentialProviders/i.test(stderr)) return 'NoCredentials'
  if (/Could not connect|Connect timeout|Name or service not known/i.test(stderr))
    return 'EndpointUnreachable'
  if (/Token has expired|ExpiredToken/i.test(stderr)) return 'ExpiredToken'
  return 'Unknown'
}

const DENIED =
  /^(AccessDenied|AccessDeniedException|UnauthorizedOperation|UnauthorizedException|InvalidClientTokenId|UnrecognizedClientException|AuthorizationError)$/
const CREDENTIALS = /^(NoCredentials|ExpiredToken|ExpiredTokenException|RequestExpired)$/
const THROTTLED = /^(Throttling|ThrottlingException|TooManyRequestsException|RequestLimitExceeded)$/
const MISSING =
  /^(NoSuchEntity|ResourceNotFoundException|ValidationError|StackNotFound|RepositoryDoesNotExistException|ProjectNotFound)$/

/** An AWS CLI call that failed; only its service, operation and error code are kept. */
export class AwsError extends SetupError {
  constructor(code, service, operation) {
    const category = DENIED.test(code)
      ? 'aws_access_denied'
      : CREDENTIALS.test(code)
        ? 'aws_credentials'
        : THROTTLED.test(code)
          ? 'aws_throttled'
          : 'aws_call_failed'
    super(category, `aws ${service} ${operation} failed (${code})`, { service, operation, code })
    this.code = code
  }
  /** Whether the error says the resource does not exist. */
  get missing() {
    return MISSING.test(this.code)
  }
}

/**
 * The AWS CLI for one run. Answers the parsed JSON output; a failed call throws AwsError without its text.
 * @param {ReturnType<typeof systemIo>} io
 */
export function awsCli(io) {
  /**
   * @param {string} service
   * @param {string} operation
   * @param {string[]} [args]
   * @param {{ region?: string }} [options]
   */
  return async (service, operation, args = [], { region } = {}) => {
    const argv = [service, operation, ...args, ...(region ? ['--region', region] : []), '--output', 'json']
    const result = await io.exec('aws', argv, { env: { ...io.env, AWS_PAGER: '' } })
    if (result.code === 127) throw new SetupError('tool_missing', 'the AWS CLI is not installed')
    if (result.code !== 0) throw new AwsError(awsErrorCode(result.stderr), service, operation)
    const text = result.stdout.trim()
    if (!text) return null
    try {
      return JSON.parse(text)
    } catch {
      return text
    }
  }
}

/** Whether an AWS call failed because the resource is missing. */
export const missing = (error) => error instanceof AwsError && error.missing

/**
 * git in `cwd`, never prompting for credentials. Answers standard output; a failure throws `category`.
 * @param {ReturnType<typeof systemIo>} io
 */
export function gitCli(io) {
  /**
   * @param {string} cwd
   * @param {string[]} args
   * @param {{ category?: string, message?: string, allowFailure?: boolean }} [options]
   */
  return async (cwd, args, { category = 'repository_unreadable', message, allowFailure = false } = {}) => {
    const result = await io.exec('git', ['-C', cwd, ...args], {
      env: { ...io.env, GIT_TERMINAL_PROMPT: '0', GCM_INTERACTIVE: 'never' },
      timeout: 120_000,
    })
    if (result.code === 127) throw new SetupError('tool_missing', 'git is not installed')
    if (result.code !== 0) {
      if (allowFailure) return null
      throw new SetupError(category, message ?? `git ${args[0]} failed`)
    }
    return result.stdout
  }
}
