// `pnpm verify [--report <path>]`: the complete local gate. Stages run one after another, a stage's lanes side by
// side, and a lane's checks one at a time. After a failure no lane starts another check and no later stage
// starts; the checks already running finish. The result, with each check's time, is printed and written to the
// report path (the CI build names the failed checks from it).
import { spawn } from 'node:child_process'
import { writeFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { requireArm64 } from './architecture.mjs'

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

const args = process.argv.slice(2)
if (!(args.length === 0 || (args.length === 2 && args[0] === '--report')))
  throw new Error('Use pnpm verify [--report <path>].')
requireArm64()

const results = []
let failed = false
async function check(name) {
  console.log(`Check: pnpm run ${name}`)
  const started = performance.now()
  const passed = await new Promise((done) => {
    const child = spawn('pnpm', ['run', name], { stdio: 'inherit' })
    child.once('error', () => done(false))
    child.once('exit', (code) => done(code === 0))
  })
  results.push({
    check: name,
    status: passed ? 'passed' : 'failed',
    seconds: (performance.now() - started) / 1000,
  })
  if (!passed) failed = true
}

const started = performance.now()
for (const stage of STAGES) {
  await Promise.all(
    stage.map(async (lane) => {
      for (const name of lane) if (!failed) await check(name)
    })
  )
  if (failed) break
}
const result = {
  status: failed ? 'failed' : 'passed',
  seconds: (performance.now() - started) / 1000,
  results,
}
if (args[1]) writeFileSync(resolve(args[1]), JSON.stringify(result, null, 2) + '\n')
console.log(JSON.stringify(result))
if (failed) process.exitCode = 1
