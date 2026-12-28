// Running the AWS CLI, the CDK CLI and local tools for the installation command, without a shell.
import { spawn } from 'node:child_process'
import { ROOT } from '../common.mjs'

/**
 * Run a program; resolves with its standard output, read as `encoding`, and rejects when it fails or outlives
 * `timeout`. `input` is its standard input. With `errors`, its standard error is kept on the rejection as
 * `errors` instead of being shown.
 */
export function command(
  program,
  args,
  { env, capture = true, errors = false, input, encoding = 'utf8', timeout = 1_800_000 } = {}
) {
  return new Promise((done, fail) => {
    const child = spawn(program, args, {
      cwd: ROOT,
      env: { ...process.env, ...env },
      stdio: capture
        ? [input === undefined ? 'ignore' : 'pipe', 'pipe', errors ? 'pipe' : 'inherit']
        : 'inherit',
    })
    let output = ''
    let errorOutput = ''
    child.stdout?.setEncoding(encoding).on('data', (chunk) => (output += chunk))
    child.stderr?.setEncoding('utf8').on('data', (chunk) => (errorOutput += chunk))
    // A program that ends without reading all its input reports that itself.
    child.stdin?.on('error', () => {}).end(input)
    const timer = setTimeout(() => child.kill('SIGTERM'), timeout)
    child.on('error', (error) => {
      clearTimeout(timer)
      fail(error)
    })
    child.on('close', (code) => {
      clearTimeout(timer)
      if (code === 0) done(output)
      else
        fail(
          Object.assign(new Error(`${program} ${args.slice(0, 3).join(' ')} failed`), { errors: errorOutput })
        )
    })
  })
}

export const pause = (ms) => new Promise((done) => setTimeout(done, ms))

/** What the AWS CLI reports when the named resource does not exist. */
export const NOT_FOUND = /NotFound|NoSuch|DoesNotExist|\(404\)|does not exist/

/**
 * The AWS and CDK calls of one run, with this process's credentials. `environment` replaces variables of theirs,
 * as the connection test does to reach its emulator and nothing else.
 */
export function clients(environment = {}) {
  const env = { AWS_PAGER: '', ...environment }
  return {
    env,
    aws: async (...parts) =>
      JSON.parse((await command('aws', [...parts, '--output', 'json'], { env })) || 'null'),
    // A read that must answer quickly, such as a service a Region may lack: short timeouts and one retry.
    probe: async (...parts) =>
      JSON.parse(
        (await command(
          'aws',
          [...parts, '--output', 'json', '--cli-connect-timeout', '5', '--cli-read-timeout', '20'],
          { env: { ...env, AWS_MAX_ATTEMPTS: '2' }, timeout: 120_000 }
        )) || 'null'
      ),
    // A read of something that may be gone: null when AWS answers that it does not exist.
    find: async (...parts) => {
      try {
        return JSON.parse(
          (await command('aws', [...parts, '--output', 'json'], { env, errors: true })) || 'null'
        )
      } catch (error) {
        if (NOT_FOUND.test(error.errors ?? '')) return null
        process.stderr.write(error.errors ?? '')
        throw error
      }
    },
    cdk: (...parts) =>
      command('bun', ['--bun', 'run', '--cwd', 'packages/infra', 'cdk', ...parts], { env, capture: false }),
  }
}
