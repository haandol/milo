// `bun run verify [--report <path>]`: the complete local gate (scripts/checks-run.mjs). The checks run directly on a
// machine that can, and otherwise all of them in containers (scripts/checks-container.mjs). The result, with each
// check's time and place, is printed and written to the report path (the CI build names the failed checks from it).
import { spawn } from 'node:child_process'
import { writeFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { requireArm64 } from './architecture.mjs'
import { CheckContainers, unmetConditions } from './checks-container.mjs'
import { chosenWay, runChecks } from './checks-run.mjs'

const args = process.argv.slice(2)
if (!(args.length === 0 || (args.length === 2 && args[0] === '--report')))
  throw new Error('Use bun run verify [--report <path>].')
requireArm64()

const started = performance.now()
const root = fileURLToPath(new URL('..', import.meta.url))
const unmet = unmetConditions(root)
const containers = unmet.length > 0 ? new CheckContainers(root) : null
console.log(chosenWay(unmet))
for (const [signal, code] of [
  ['SIGINT', 130],
  ['SIGTERM', 143],
])
  process.once(signal, async () => {
    await containers?.close()
    process.exit(code)
  })

function direct(name) {
  return new Promise((done) => {
    const child = spawn('bun', ['run', name], { stdio: 'inherit' })
    child.once('error', () => done(false))
    child.once('exit', (code) => done(code === 0))
  })
}

const { status, mode, results } = await runChecks({ containers, direct, log: console.log })
const result = {
  status,
  mode,
  ...(containers ? { unmet } : {}),
  seconds: (performance.now() - started) / 1000,
  results,
}
if (args[1]) writeFileSync(resolve(args[1]), JSON.stringify(result, null, 2) + '\n')
console.log(JSON.stringify(result))
if (status === 'failed') process.exitCode = 1
