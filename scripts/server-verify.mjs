// The Go server's gate: the generated contract files match the schemas that define them, the plugin's definition
// checker is the one this Go code builds, the Go code is
// formatted as gofmt formats it, go vet passes, no module or standard-library vulnerability the code reaches is
// known (govulncheck), and go test passes against the local DynamoDB and object store.
import { execFileSync } from 'node:child_process'
import { createHash } from 'node:crypto'
import { readFileSync } from 'node:fs'
import { connect } from 'node:net'
import { fileURLToPath } from 'node:url'
import { alwaysRun } from './go-tests.mjs'
import { setting as readSetting } from './settings.mjs'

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
const setting = (name) => readSetting(root, name)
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

// Two runs, and the second runs whatever the first found: what go test may answer from its cache when nothing it
// depends on changed, and what the cache cannot judge (scripts/go-tests.mjs), which runs every time. The tests on the
// table read the digest of its server's image, so another DynamoDB Local runs them again. A package can take longer
// than go test's default ten-minute limit on a slower machine; a hung test still ends the run.
const table = createHash('sha256').update(
  readFileSync(new URL('../config/Table.Dockerfile', import.meta.url))
)
const env = { ...process.env, ...services, MILO_TEST_DYNAMODB_IMAGE: table.digest('hex') }
const listed = (args) => execFileSync('go', ['list', ...args], { cwd: server, encoding: 'utf8' }).split('\n')
const always = listed(alwaysRun(server).map((directory) => './' + directory)).filter(Boolean)
const cacheable = listed(['./...']).filter((name) => name && !always.includes(name))
const passed = [cacheable, ['-count=1', ...always]].map((packages) => {
  try {
    run('go', ['test', '-timeout', '30m', ...packages], server, env)
    return true
  } catch {
    return false
  }
})
if (passed.includes(false)) fail('go test failed.')
