// One command runs Milo's own installation commands against AWS Emulator, before they are run against AWS:
//   bun run test:installation [--from <commit>] [--only <scenario>]
// Each scenario (./installation/scenarios.mjs) does what an operator does in an emulated account of its own: installs,
// runs the command again, updates, rolls back, recovers the data, removes, and deploys the development CI, with the
// commands `cloud:deploy`, `cloud:destroy` and `ci:deploy` as they are. `--from` is the release the update starts from,
// HEAD without it. MILO_REGION is the operating Region, as for the commands. It needs Docker, the AWS CLI and the tools of
// a build, no AWS credentials, and cannot reach an AWS account. It fails and names what did not hold.
import { mkdtempSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { DEFAULT_REGION } from '../packages/infra/src/config.ts'
import { buildDevelopmentExecutables } from './cloud/build-server.mjs'
import { main, requireValue } from './cloud/common.mjs'
import { pause } from './cloud/deploy/shell.mjs'
import { withoutAwsIdentity } from './connections/emulator.mjs'
import { buildLambdaImage } from './connections/relay.mjs'
import { ADJUSTMENTS, SERVER_FUNCTIONS } from './connections/template.mjs'
import { STAND_INS, openAccount, releaseOf, workingTree } from './installation/account.mjs'
import { SCENARIOS } from './installation/scenarios.mjs'

const USAGE = `Usage: bun run test:installation [--from <commit>] [--only <scenario>], a scenario being one of: ${SCENARIOS.map(({ name }) => `"${name}"`).join(', ')}`
/** How many scenarios run at once: each keeps an emulator, the functions of its installations and a CDK CLI busy. */
const AT_ONCE = 2

/** The command's options. */
export function parseArguments(argv) {
  const values = { from: 'HEAD', only: null }
  for (let index = 0; index < argv.length; index += 2) {
    const name = argv[index].slice(2)
    const value = argv[index + 1]
    requireValue(argv[index].startsWith('--') && Object.hasOwn(values, name) && value, USAGE)
    requireValue(name !== 'only' || SCENARIOS.some((scenario) => scenario.name === value), USAGE)
    values[name] = value
  }
  return values
}

/** What ends a scenario whose remaining checks would have nothing to stand on. */
class Unmet extends Error {}

/**
 * Run one scenario with what it is given and answer what did not hold, each with its reason. `report` hears of every
 * check as it ends.
 */
export async function runScenario({ name, run }, given, report) {
  const broken = []
  const check = async (what, hold) => {
    try {
      await hold()
      report(name, what, null)
      return true
    } catch (error) {
      const reason = [error.message, error.errors?.trim()].filter(Boolean).join('\n')
      broken.push({ scenario: name, what, reason })
      report(name, what, reason)
      return false
    }
  }
  const need = async (what, hold) => {
    if (!(await check(what, hold))) throw new Unmet(what)
  }
  const skip = (what, why) => process.stdout.write(`skipped ${name}: ${what}: ${why}\n`)
  try {
    await run({ ...given, check, need, skip })
  } catch (error) {
    if (!(error instanceof Unmet)) await check('the scenario runs to its end', () => Promise.reject(error))
    else process.stdout.write(`stopped ${name}: what follows needs "${error.message}"\n`)
  }
  return broken
}

export async function installation(argv) {
  const { from, only } = parseArguments(argv)
  withoutAwsIdentity()
  // Every scenario installs the default model, whatever this shell would deploy.
  delete process.env.MILO_MODEL
  const region = process.env.MILO_REGION || DEFAULT_REGION
  const started = Date.now()
  const elapsed = () => `+${Math.round((Date.now() - started) / 1000)}s`
  const step = (name) => process.stdout.write(`\n== ${name} (${elapsed()})\n`)
  const work = mkdtempSync(join(tmpdir(), 'milo-installation-'))
  const waiting = SCENARIOS.filter((scenario) => !only || scenario.name === only)
  /** The accounts that are open or about to be. */
  const accounts = new Set()
  const release = async () => {
    await Promise.allSettled([...accounts].map(async (account) => (await account).close()))
    rmSync(work, { recursive: true, force: true })
  }
  const interrupted = () => {
    waiting.length = 0
    void release().finally(() => process.exit(130))
  }
  process.once('SIGINT', interrupted)
  process.once('SIGTERM', interrupted)
  try {
    step("Building Milo's executables")
    const executables = join(work, 'executables')
    await Promise.all([
      buildLambdaImage(),
      pause(0).then(() =>
        buildDevelopmentExecutables({
          out: executables,
          commands: [...Object.values(SERVER_FUNCTIONS).map((one) => one.command), 'deploy-step'],
        })
      ),
    ])
    const [tree, previous] = await Promise.all([workingTree(), releaseOf(from, join(work, 'previous'))])

    step(`Running ${waiting.length} scenarios in ${region}, the update from ${previous.revision.slice(0, 7)}`)
    const broken = []
    const serve = async () => {
      for (let scenario = waiting.shift(); scenario; scenario = waiting.shift()) {
        const opening = openAccount({ work: mkdtempSync(join(work, 'account-')), executables, region })
        accounts.add(opening)
        try {
          const found = await runScenario(
            {
              ...scenario,
              run: async (given) => {
                let account
                await given.need('its account opens', async () => {
                  account = await opening
                  await account.prepare({ used: !scenario.bare })
                })
                await scenario.run({ ...given, account })
                await given.check('IAM refused no call', async () => {
                  const refused = account.refusals()
                  requireValue(refused.length === 0, refused.join('\n'))
                })
              },
            },
            { tree, previous },
            (name, what, reason) =>
              process.stdout.write(
                `${reason ? 'BROKEN' : 'ok    '} ${name}: ${what} (${elapsed()})\n` +
                  // The whole reason follows at the end, when the other scenarios no longer print between its lines.
                  (reason ? `       ${reason.split('\n')[0]}\n` : '')
              )
          )
          broken.push(...found)
        } finally {
          // An account that did not open has closed what it started, and its scenario has said so.
          const account = await opening.catch(() => null)
          await account?.close().finally(() => accounts.delete(opening))
        }
      }
    }
    await Promise.all(Array.from({ length: AT_ONCE }, serve))

    step('Differences from AWS')
    for (const { stack, what, why } of ADJUSTMENTS)
      process.stdout.write(`adjusted ${stack}: ${what}: ${why}\n`)
    for (const [what, why] of STAND_INS) process.stdout.write(`stood in for ${what}: ${why}\n`)
    for (const { scenario, what, reason } of broken)
      process.stdout.write(`\nBROKEN ${scenario}: ${what}\n${reason}\n`)
    requireValue(
      broken.length === 0,
      `${broken.length} did not hold: ${broken.map(({ scenario, what }) => `${scenario}: ${what}`).join('; ')}`
    )
    step('Every scenario holds')
  } finally {
    process.off('SIGINT', interrupted)
    process.off('SIGTERM', interrupted)
    await release()
  }
}

main(import.meta.url, installation)
