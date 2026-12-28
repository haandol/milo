#!/usr/bin/env -S bun --no-env-file --config=/dev/null
// The Milo setup skill's helper. Each subcommand prints one JSON result without secrets:
//
//   preflight                     tools, AWS identity and region, repository, existing installation
//   install      --plan|--apply   install or update Milo from this plugin's commit (--wait to follow it)
//   pr-ci        --plan|--apply   pull request CI: reuse, create (CodeCommit with a buildspec) or report
//   source-role  --plan|--apply   the CodeCommit delegation role
//   first-commit --plan|--apply   an empty repository's README-only first commit on its base branch (--branch)
//   draft                         the MILO.md draft from repository evidence and the tracker
//   hook         --plan|--apply   the clone's local pre-push hook that checks MILO.md and .milo/factory/MILO.md
//   milo <setup|status|wait|publish|finish> [--plan|--apply]   the installation agent's Milo API steps
//   report                        the session's changes, remaining work and installation address
//
// An apply changes only what the confirmed plan listed (--confirmed <digest>), and refuses to run after an
// earlier step of the session failed. Nothing is ever deleted or rolled back.
import { pathToFileURL } from 'node:url'
import { SetupError, awsCli, gitCli, isSetupError, systemIo } from './lib/io.mjs'
import { Journal, Run, stateDirectory } from './lib/run.mjs'
import { commitTree, remoteSource, repositoryFacts } from './lib/repo.mjs'
import { firstCommitStep } from './lib/first-commit.mjs'
import { callerIdentity, installation as readInstallation, operatingRegion } from './lib/installation.mjs'
import { preflightStep, toolVersions } from './lib/preflight.mjs'
import { installRunner, installStep } from './lib/install.mjs'
import { codecommitRepository, prCiStep, pullRequestCi, requestedEnvironment } from './lib/pr-ci.mjs'
import { sourceRoleArn, sourceRoleName, sourceRoleStep } from './lib/source-role.mjs'
import { FACTORY_PATH, buildDraft } from './lib/draft.mjs'
import { trackerChoice, trackerVocabulary } from './lib/tracker.mjs'
import { hookStep } from './lib/hook.mjs'
import { miloStep } from './lib/milo.mjs'
import { reportStep } from './lib/report.mjs'

const COMMANDS = [
  'preflight',
  'first-commit',
  'install',
  'pr-ci',
  'source-role',
  'draft',
  'hook',
  'milo',
  'report',
  'install-run',
]
const FLAGS = new Set(['plan', 'apply', 'allowUpdate', 'wait'])
const VALUES = new Set([
  'repo',
  'remote',
  'region',
  'namespace',
  'stateDir',
  'confirmed',
  'operator',
  'alarmEmail',
  'miloSource',
  'timeoutMinutes',
  'roleName',
  'tracker',
  'trackerScope',
  'trackerOrigin',
  'trackerTokenEnv',
  'trackerUserEnv',
  'label',
  'sourceTokenEnv',
  'projectName',
  'commit',
  'action',
  'deployOptions',
  'branch',
  'ciArch',
  'ciImage',
  'ciCompute',
  'ciPrivileged',
  'ciTimeout',
])
/** Options that may be given more than once; their values are kept in order. */
const LISTS = new Set(['ciEnv'])
const EMAIL = /^[^@\s]+@[^@\s]+\.[^@\s]+$/
const ENV_NAME = /^[A-Za-z_][A-Za-z0-9_]*$/

/** The subcommand, its operation and options; option values are names and choices, never secrets. */
export function parseArguments(argv) {
  const [command, ...rest] = argv
  if (!COMMANDS.includes(command ?? ''))
    throw new SetupError('invalid_input', `the first argument is one of ${COMMANDS.slice(0, -1).join(', ')}`)
  /** @type {Record<string, any>} */
  const options = {}
  let index = 0
  if (command === 'milo' && rest[0] && !rest[0].startsWith('--')) options.operation = rest[index++]
  for (; index < rest.length; index++) {
    const key = String(rest[index])
      .replace(/^--/, '')
      .replace(/-([a-z])/g, (_, letter) => letter.toUpperCase())
    if (FLAGS.has(key)) options[key] = true
    else if (VALUES.has(key) && rest[index + 1] !== undefined) options[key] = rest[++index]
    else if (LISTS.has(key) && rest[index + 1] !== undefined) (options[key] ??= []).push(rest[++index])
    else throw new SetupError('invalid_input', `unknown or empty option ${rest[index]}`)
  }
  if (options.plan && options.apply) throw new SetupError('invalid_input', 'choose --plan or --apply')
  for (const key of ['operator', 'alarmEmail'])
    if (options[key] && !EMAIL.test(options[key]))
      throw new SetupError('invalid_input', `--${key} is not an email`)
  for (const key of ['trackerTokenEnv', 'trackerUserEnv', 'sourceTokenEnv'])
    if (options[key] && !ENV_NAME.test(options[key]))
      throw new SetupError('invalid_input', `--${key} names an environment variable, never its value`)
  if (options.timeoutMinutes && !(Number(options.timeoutMinutes) > 0))
    throw new SetupError('invalid_input', '--timeout-minutes is a positive number')
  requestedEnvironment(options)
  return { command, options }
}

/** What a step needs, read once per run and only when asked. */
function context(run) {
  /** @type {Map<string, Promise<any>>} */
  const cache = new Map()
  const once = (key, read) => {
    if (!cache.has(key)) cache.set(key, read())
    return /** @type {Promise<any>} */ (cache.get(key))
  }
  const value = {
    region: () => once('region', () => operatingRegion(run)),
    identity: () => once('identity', () => callerIdentity(run)),
    facts: () => once('facts', async () => repositoryFacts(run, { fallbackRegion: await value.region() })),
    tree: () => once('tree', async () => commitTree(run, (await value.facts()).sha)),
    installation: () => once('installation', async () => readInstallation(run, await value.region())),
    ci: () =>
      once('ci', async () =>
        pullRequestCi(run, await value.facts(), {
          tree: await value.tree(),
          partition: (await value.identity()).partition,
        })
      ),
    tracker: () => once('tracker', async () => trackerChoice(run)),
    roleArn: () =>
      once('roleArn', async () => {
        const facts = await value.facts()
        if (facts.provider !== 'codecommit') return null
        const { account } = await codecommitRepository(run, facts)
        return sourceRoleArn(
          (await value.identity()).partition,
          account,
          sourceRoleName(facts.name, run.options.roleName)
        )
      }),
    draft: () =>
      once('draft', async () => {
        const tree = await value.tree()
        if (tree.has(FACTORY_PATH)) return null
        const choice = await value.tracker()
        const vocabulary = choice ? await trackerVocabulary(run, choice) : null
        return buildDraft(tree, vocabulary, { label: run.options.label })
      }),
  }
  return value
}

/**
 * Run one subcommand and answer its JSON result.
 * @param {string[]} argv
 * @param {any} [io] the operator's machine; tests give stand-ins
 * @returns {Promise<ReturnType<Run['output']>>}
 */
export async function main(argv, io = systemIo()) {
  const blank = { io, options: {}, aws: awsCli(io), git: gitCli(io) }
  let run = new Run(argv[0] ?? 'setup', blank)
  let journal = null
  try {
    const { command, options } = parseArguments(argv)
    options.repo = options.repo ?? process.cwd()
    run = new Run(command, { io, options, aws: awsCli(io), git: gitCli(io) })
    if (command === 'install-run') {
      journal = new Journal(options.stateDir, io)
      run.journal = journal
      run.step = 'install'
      run.options.apply = true
      await installRunner(run)
      return finish(run, journal, null)
    }
    const read = context(run)
    // An empty repository has no default branch to read yet; this step alone works without one.
    if (command === 'first-commit') {
      const source = await remoteSource(run, { fallbackRegion: await read.region() })
      journal = new Journal(stateDirectory(io, source.key, options.stateDir), io)
      run.journal = journal
      run.guard()
      await firstCommitStep(run, source)
      return finish(run, journal, null)
    }
    const facts = await read.facts()
    journal = new Journal(stateDirectory(io, facts.key, options.stateDir), io)
    run.journal = journal
    if (command === 'preflight') journal.start()
    run.guard()
    if (command === 'preflight')
      await preflightStep(run, {
        tools: await toolVersions(run),
        identity: await read.identity(),
        region: await read.region(),
        facts,
        tree: await read.tree(),
        installation: await read.installation(),
      })
    else if (command === 'install') {
      const choice = options.tracker ? trackerChoiceWithoutToken(run) : null
      await installStep(run, {
        facts,
        region: await read.region(),
        installation: await read.installation(),
        roleArn: options.wait ? null : await read.roleArn(),
        tracker: choice,
        directory: journal.directory,
      })
    } else if (command === 'pr-ci')
      await prCiStep(run, { facts, tree: await read.tree(), identity: await read.identity() })
    else if (command === 'source-role')
      await sourceRoleStep(run, {
        facts,
        identity: await read.identity(),
        installation: await read.installation(),
        ci: facts.provider === 'codecommit' ? await read.ci() : null,
      })
    else if (command === 'draft') {
      const draft = await read.draft()
      if (!draft) {
        run.result.existing = true
        run.result.draft = null
        run.remain(
          'milo_md_exists',
          'MILO.md already exists on the default branch: no draft is submitted; the baseline reports how each of its checks fared.'
        )
      } else {
        run.result.existing = false
        run.result.draft = draft.text
        run.result.digest = draft.digest
        run.result.items = draft.items
        run.result.leftOut = draft.leftOut
        if (!options.tracker)
          run.remain(
            'no_tracker',
            'No tracker was chosen, so the draft selects no ticket states or labels; tickets can be connected later on your management screen.'
          )
        if (draft.trackerGaps.includes('label'))
          run.remain(
            'tracker_label',
            'The tracker has no label the draft could require, so every ticket in an active state would be taken: create a label (for example milo) in the tracker or name one with --label, and plan again.'
          )
      }
    } else if (command === 'hook') await hookStep(run)
    else if (command === 'milo') {
      const operation = options.operation
      const installation = await read.installation()
      const setup = operation === 'setup'
      await miloStep(run, {
        facts,
        identity: await read.identity(),
        installation,
        ci: setup ? await read.ci() : { requiredCi: [] },
        draft: setup ? await read.draft() : null,
        tracker: setup ? await read.tracker() : null,
      })
    } else if (command === 'report') {
      const installation = await read.installation().catch(() => null)
      reportStep(run, { journal, installation })
      return finish(run, null, null)
    }
    return finish(run, journal, null)
  } catch (error) {
    const failure = isSetupError(error)
      ? {
          category: error.category,
          message: error.message,
          ...(Object.keys(error.details).length ? { details: error.details } : {}),
        }
      : { category: 'internal_error', message: `unexpected ${error instanceof Error ? error.name : 'error'}` }
    return finish(run, journal, failure)
  }
}

/** The tracker's provider and origin for the installation's allowed origins; no token is needed for that. */
function trackerChoiceWithoutToken(run) {
  const { tracker, trackerOrigin } = run.options
  const origin = (trackerOrigin ?? '').replace(/\/+$/, '')
  if (tracker === 'jira' && !/^https:\/\/[^/\s]+$/.test(origin))
    throw new SetupError(
      'invalid_input',
      'a Jira tracker needs its site origin with --tracker-origin https://<site>'
    )
  return { provider: tracker, origin }
}

/**
 * Record the run in the session journal and print its result.
 * @param {Run} run
 * @param {Journal | null} journal
 * @param {{ category: string, message: string, details?: Record<string, unknown> } | null} failure
 */
function finish(run, journal, failure) {
  const output = run.output(failure)
  if (failure?.category === 'repository_empty')
    output.remaining.push({
      id: 'first_commit',
      text: 'The repository has no commit yet. Plan first-commit, show it, and only after the operator confirms apply it; then run preflight again.',
    })
  else if (failure && run.remaining.every((item) => item.id !== 'after_failure'))
    output.remaining.push({
      id: 'after_failure',
      text: 'This step stopped; later steps must not run. Nothing was rolled back or deleted. Fix the cause and run the setup skill again from preflight.',
    })
  if (journal)
    try {
      journal.record({
        step: run.step,
        ...(run.options.operation ? { operation: run.options.operation } : {}),
        mode: run.mode,
        at: new Date(run.io.now()).toISOString(),
        ok: failure === null,
        changed: run.changed,
        reused: run.reused,
        remaining: output.remaining.filter((item) => item.id !== 'after_failure'),
        failure,
        address: run.result.address ?? /** @type {any} */ (run.result.installation)?.address ?? undefined,
      })
    } catch {
      // A journal that cannot be written does not hide the result.
    }
  run.io.stdout.write(JSON.stringify(output, null, 2) + '\n')
  return output
}

if (import.meta.url === pathToFileURL(process.argv[1] ?? '').href)
  main(process.argv.slice(2)).then((output) => {
    process.exitCode = output.ok ? 0 : 1
  })
