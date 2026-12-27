// `pnpm verify [--report <path>]`: the complete local gate. Stages run one after another, a stage's lanes side by
// side, and a lane's checks one at a time. After a failure no lane starts another check and no later stage
// starts; the checks already running finish. The checks run directly on a machine that can, and otherwise all of them
// in containers (scripts/checks-container.mjs). The result, with each check's time and place, is printed and
// written to the report path (the CI build names the failed checks from it).
import { spawn } from 'node:child_process'
import { writeFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { requireArm64 } from './architecture.mjs'
import { CheckContainers, unmetConditions } from './checks-container.mjs'

const STAGES = [
  [
    // `go test`, vitest, the native runtime gate and TLC each load every core, so none runs beside another.
    ['server:verify', 'test', 'test:runtime', 'verify:tla:protocols'],
    // `build` writes the same `tsc -b` output as `typecheck`.
    ['typecheck', 'build'],
    ['format', 'lint', 'quality', 'infra:verify'],
  ],
  // The browser checks serve the build's packages/web/dist and judge timed control passes, which miss their
  // polls on a loaded machine.
  [['test:e2e']],
]
/** The checks that run in a container of their own wherever the others run. */
const CONTAINED = ['test:runtime', 'verify:tla:protocols']

const args = process.argv.slice(2)
if (!(args.length === 0 || (args.length === 2 && args[0] === '--report')))
  throw new Error('Use pnpm verify [--report <path>].')
requireArm64()

const started = performance.now()
const root = fileURLToPath(new URL('..', import.meta.url))
const unmet = unmetConditions(root)
const containers = unmet.length > 0 ? new CheckContainers(root) : null
console.log(
  containers
    ? `The checks run in linux/arm64 containers: ${unmet.join('; ')}.`
    : 'The checks run directly: this machine has every tool they need.'
)
for (const [signal, code] of [
  ['SIGINT', 130],
  ['SIGTERM', 143],
])
  process.once(signal, async () => {
    await containers?.close()
    process.exit(code)
  })

const results = []
let failure
function direct(name) {
  return new Promise((done) => {
    const child = spawn('pnpm', ['run', name], { stdio: 'inherit' })
    child.once('error', () => done(false))
    child.once('exit', (code) => done(code === 0))
  })
}
async function check(name) {
  console.log(`Check: pnpm run ${name}`)
  const started = performance.now()
  const passed = await (containers ? containers.run(name) : direct(name))
  const reason = passed ? undefined : containers?.reason(name)
  results.push({
    check: name,
    status: passed ? 'passed' : 'failed',
    seconds: (performance.now() - started) / 1000,
    ranOn: containers || CONTAINED.includes(name) ? 'linux/arm64 container' : 'linux/arm64',
    ...(reason ? { reason } : {}),
  })
  if (!passed) failure ??= `${name} failed`
}

try {
  await containers?.start()
} catch (error) {
  failure = error.message
}
for (const stage of STAGES) {
  if (failure) break
  await Promise.all(
    stage.map(async (lane) => {
      for (const name of lane) if (!failure) await check(name)
    })
  )
}
await containers?.close()
for (const name of STAGES.flat(2))
  if (!results.some((result) => result.check === name))
    results.push({ check: name, status: 'not run', reason: failure })
const result = {
  status: failure ? 'failed' : 'passed',
  mode: containers ? 'containers' : 'direct',
  ...(containers ? { unmet } : {}),
  seconds: (performance.now() - started) / 1000,
  results,
}
if (args[1]) writeFileSync(resolve(args[1]), JSON.stringify(result, null, 2) + '\n')
console.log(JSON.stringify(result))
if (failure) process.exitCode = 1
