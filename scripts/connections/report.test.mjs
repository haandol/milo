// The whole command of the connection check, with the emulator, the builds and the installed stacks replaced: what it
// prints and how it ends.
import assert from 'node:assert/strict'
import { mkdirSync, writeFileSync } from 'node:fs'
import { join } from 'node:path'
import { afterEach, test, vi } from 'vitest'
import { SKIPPED, connections } from '../connections.mjs'
import { CHECKS } from './checks.mjs'
import { ADJUSTMENTS } from './template.mjs'

const stop = vi.hoisted(() => vi.fn(async () => {}))

vi.mock('./emulator.mjs', async (original) => ({
  ...(await original()),
  startEmulator: async ({ work }) => {
    writeFileSync(join(work, 'ca.pem'), '')
    return { name: 'emulator', files: work, environment: {}, logs: () => '', stop }
  },
}))
vi.mock('./relay.mjs', () => ({
  buildLambdaImage: async () => {},
  createQueues: async () => {},
  startRelay: () => ({ exchanges: [], logs: () => '', stop: async () => {} }),
}))
vi.mock('./observability.mjs', () => ({
  SHARED_OBSERVABILITY: 'shared observability',
  sharedObservability: async () => {},
  turnOnTransactionSearch: async () => {},
}))
vi.mock('./template.mjs', async (original) => ({
  ...(await original()),
  adjust: (_stack, template) => template,
  serverFunctions: () => ({}),
}))
vi.mock('./checks.mjs', async (original) => ({
  ...(await original()),
  CHECKS: [{ connection: 'scheduler → dispatcher', run: vi.fn(async () => {}) }],
}))
vi.mock('../cloud/build-server.mjs', () => ({ buildDevelopmentExecutables: async () => {} }))
vi.mock('../cloud/deploy/stacks.mjs', () => ({
  stacks: () => ({ deploy: async () => {}, outputs: async () => ({}) }),
}))
vi.mock('../cloud/deploy/shell.mjs', () => ({
  clients: () => ({ aws: async () => ({}), env: {} }),
  pause: async () => {},
  command: async (_program, args) => {
    if (args[0] === 'rev-parse') return 'a'.repeat(40)
    if (!args.includes('synth')) return ''
    const assembly = args[args.indexOf('--output') + 1]
    mkdirSync(assembly)
    writeFileSync(join(assembly, 'manifest.json'), '{}')
    for (const stack of ['MiloFoundation', 'MiloEdge', 'MiloPlatform']) {
      const files = { [stack]: { source: { path: `${stack}.template.json` } } }
      writeFileSync(join(assembly, `${stack}.template.json`), '{}')
      writeFileSync(join(assembly, `${stack}.assets.json`), JSON.stringify({ files }))
    }
    return ''
  },
}))

afterEach(() => void vi.restoreAllMocks())

/** Runs the command and answers the lines it printed and the error it ended with. */
async function run() {
  const printed = []
  vi.spyOn(process.stdout, 'write').mockImplementation((text) => printed.push(text) > 0)
  const error = await connections([]).then(
    () => null,
    (failure) => failure
  )
  return { lines: printed.join('').split('\n'), error }
}

test('the connection check prints every adjustment and skipped step with its reason, whether or not a connection is broken', async () => {
  for (const broken of [false, true]) {
    stop.mockClear()
    if (broken) CHECKS[0].run.mockRejectedValueOnce(new Error('no message arrived'))
    const { lines, error } = await run()
    if (broken) assert.match(error?.message, /scheduler → dispatcher/)
    else assert.equal(error, null)
    assert.ok(ADJUSTMENTS.length && SKIPPED.length)
    for (const { what, why } of ADJUSTMENTS)
      assert.ok(
        lines.some((line) => line.includes(what) && line.includes(why)),
        what
      )
    for (const [what, why] of SKIPPED)
      assert.ok(
        lines.some((line) => /skipped/i.test(line) && line.includes(what) && line.includes(why)),
        what
      )
    assert.equal(stop.mock.calls.length, 1, 'the emulator is removed')
  }
})
