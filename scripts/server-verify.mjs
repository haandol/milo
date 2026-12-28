// The Go server's gate: the generated contract files match the schemas that define them, the plugin's definition
// checker is the one this Go code builds, the Go code is
// formatted as gofmt formats it, go vet passes, no module or standard-library vulnerability the code reaches is
// known (govulncheck), and go test passes against the local DynamoDB and object store.
import { execFileSync } from 'node:child_process'
import { readFileSync } from 'node:fs'
import { connect } from 'node:net'
import { basename, delimiter } from 'node:path'
import { fileURLToPath } from 'node:url'
import { parseEnv } from 'node:util'

const root = fileURLToPath(new URL('..', import.meta.url))
const server = fileURLToPath(new URL('../server', import.meta.url))
const run = (command, args, cwd, env = process.env) =>
  execFileSync(command, args, { cwd, stdio: 'inherit', env })
const fail = (message) => {
  process.stderr.write(message + '\n')
  process.exit(1)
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

// Only the services' addresses are read from .env; the rest of it never reaches the tests.
let local = {}
try {
  local = parseEnv(readFileSync(fileURLToPath(new URL('../.env', import.meta.url)), 'utf8'))
} catch (error) {
  if (error.code !== 'ENOENT') throw error
}
const setting = (name) => process.env[name] ?? local[name]
if (setting('MILO_ENVIRONMENT') === 'production') fail('The server gate requires local test services.')
// The store and artifact tests run against the services bun run local:up starts, or the loopback ones these
// variables name. With the variables set, a test that cannot reach its service fails instead of skipping.
const services = {
  MILO_TEST_DYNAMODB_ENDPOINT: process.env.MILO_TEST_DYNAMODB_ENDPOINT ?? 'http://127.0.0.1:8007',
  MILO_TEST_OBJECT_ENDPOINT:
    process.env.MILO_TEST_OBJECT_ENDPOINT ?? setting('MILO_OBJECT_ENDPOINT') ?? 'http://127.0.0.1:9006',
}
for (const [name, value] of Object.entries(services)) {
  if (!['127.0.0.1', 'localhost', '[::1]'].includes(new URL(value).hostname))
    fail(`${name} must name a loopback test service.`)
  // go test caches a passing package, so the gate checks the services itself: a cached pass is no evidence
  // that they run now.
  if (!(await reachable(value))) fail(`${name} (${value}) is not reachable; start it with bun run local:up.`)
}

run('bun', ['run', 'contracts', '--check'], root)
run('bun', ['run', 'plugin:checker', '--check'], root)
const unformatted = execFileSync('gofmt', ['-l', '.'], { cwd: server, encoding: 'utf8' }).trim()
if (unformatted) fail(`Go files gofmt would change:\n${unformatted}`)
run('go', ['vet', './...'], server)

// govulncheck, the version go.mod pins as a tool, reads the Go vulnerability database over the network. When the
// database cannot be read the gate fails and says so; it never passes without the check.
const database = 'https://vuln.go.dev'
try {
  const response = await fetch(`${database}/index/db.json`, { signal: AbortSignal.timeout(15_000) })
  if (!response.ok) throw new Error(`HTTP ${response.status}`)
  await response.arrayBuffer()
} catch (error) {
  fail(
    `govulncheck cannot read the Go vulnerability database (${database}: ${error.cause?.code ?? error.message}); ` +
      'the server gate needs network access to it.'
  )
}
try {
  run('go', ['tool', 'govulncheck', '-db', database, './...'], server)
} catch (error) {
  // govulncheck exits with 3 when the code reaches a known vulnerability, which it has listed above.
  fail(
    error.status === 3
      ? 'govulncheck found vulnerabilities the server code reaches.'
      : 'govulncheck did not complete.'
  )
}

// The Code Runtime's tests run hooks and checks with the machine's Node.js, as its image does. Bun puts itself on
// PATH under that name for the scripts it runs (bunfig.toml), which these tests must not take for it.
const path = process.env.PATH.split(delimiter)
  .filter((directory) => !/^bun-node/.test(basename(directory)))
  .join(delimiter)

// The control plane's package alone runs for several minutes, past go test's default ten-minute limit on a slower
// machine; a hung test still ends the run.
run('go', ['test', '-timeout', '30m', './...'], server, { ...process.env, PATH: path, ...services })
