// Installing or updating Milo from the commit this plugin belongs to. That commit is the HEAD of a clean Milo
// checkout whose plugins/milo is byte-for-byte this plugin: the plugin's own checkout, the marketplace clone
// an agent installed it from, or a checkout the operator names. An installation that runs another commit is
// left alone until the operator confirms the update. The installation command runs detached, because it
// takes longer than an agent's command may.
import { createHash } from 'node:crypto'
import { existsSync, readFileSync, readdirSync, realpathSync, statSync, writeFileSync } from 'node:fs'
import { dirname, join, relative, resolve, sep } from 'node:path'
import { pathToFileURL } from 'node:url'
import { SetupError } from './io.mjs'
import {
  DEFAULT_PROVIDER_ORIGINS,
  LINEAR_API,
  GITHUB_API,
  DEFAULT_NAMESPACE,
  installation as readInstallation,
  installationNamespace,
} from './installation.mjs'

const COMMIT = /^[0-9a-f]{40}$/
/** What a plan calls the installation: the default namespace's by its region alone. */
const installationTarget = (namespace, region) =>
  namespace === DEFAULT_NAMESPACE
    ? `Milo installation in ${region}`
    : `Milo installation ${namespace} in ${region}`
const PLUGIN_PATH = 'plugins/milo'

/** git's blob id of some bytes. */
const blobId = (bytes) =>
  createHash('sha1')
    .update(Buffer.concat([Buffer.from(`blob ${bytes.length}\0`), bytes]))
    .digest('hex')

/** The plugin's files as git would store them, by path inside the plugin. */
/** Entries an agent host writes at the root of a plugin it runs: Claude Code's `.in_use/` and `.orphaned_at`. */
const HOST_MARKERS = new Set(['.in_use', '.orphaned_at'])

export function pluginBlobs(root) {
  /** @type {Map<string, string>} */
  const blobs = new Map()
  const visit = (directory) => {
    for (const name of readdirSync(directory)) {
      if (name === 'node_modules' || name === '.git') continue
      // The agent host keeps its own bookkeeping in the plugin's install path: a session marker per running
      // session and a mark once a newer version replaced this one. They are not the plugin's files.
      if (directory === root && HOST_MARKERS.has(name)) continue
      const path = join(directory, name)
      const stat = statSync(path)
      if (stat.isDirectory()) visit(path)
      else if (stat.isFile()) blobs.set(relative(root, path).split(sep).join('/'), blobId(readFileSync(path)))
    }
  }
  visit(root)
  return blobs
}

/** Checkouts that may hold this plugin's commit, in the order they are tried. */
function candidateCheckouts(run) {
  const candidates = []
  candidates.push({ path: run.io.pluginRoot, how: 'plugin checkout' })
  // Claude Code keeps each marketplace as a git clone and records where.
  const known = join(run.io.home, '.claude', 'plugins', 'known_marketplaces.json')
  if (existsSync(known))
    try {
      for (const entry of Object.values(JSON.parse(readFileSync(known, 'utf8'))))
        if (typeof entry?.installLocation === 'string')
          candidates.push({ path: entry.installLocation, how: 'marketplace clone' })
    } catch {
      // An unreadable record names no candidate.
    }
  return candidates
}

/**
 * A checkout's commit when it is a clean Milo checkout whose plugins/milo is exactly this plugin, or why not:
 * the commit holds the same plugin paths, none missing and none more, each with the same bytes.
 * @returns {Promise<{ path: string, commit: string } | { problem: string }>}
 */
async function inspect(run, path, plugin) {
  if (!existsSync(path)) return { problem: 'milo_source_unresolved' }
  const top = (await run.git(path, ['rev-parse', '--show-toplevel'], { allowFailure: true }))?.trim()
  if (!top) return { problem: 'milo_source_unresolved' }
  const commit = (await run.git(top, ['rev-parse', 'HEAD'], { allowFailure: true }))?.trim() ?? ''
  if (!COMMIT.test(commit)) return { problem: 'milo_source_unresolved' }
  const found = await miloRoot(run, path, top)
  if (!found) return { problem: 'milo_source_mismatch' }
  const { root, tracked } = found
  if (tracked.length !== plugin.size) return { problem: 'milo_source_mismatch' }
  const same = tracked.every(([, blob, file]) => plugin.get(file.slice(PLUGIN_PATH.length + 1)) === blob)
  if (!same) return { problem: 'milo_source_mismatch' }
  // Only the Milo directory is built, so only its changes make the checkout dirty: a repository holding Milo
  // beside other projects may have work in progress elsewhere.
  if (!(await cleanAt(run, root))) return { problem: 'milo_source_dirty' }
  return { path: root, commit }
}

/**
 * The Milo directory a path is in, and the plugin files its commit tracks: the nearest directory from `path` up
 * to the repository's top whose committed tree holds plugins/milo. A standalone checkout is its own top; a
 * repository that keeps Milo in a subdirectory holds it below.
 * @returns {Promise<{ root: string, tracked: RegExpExecArray[] } | null>}
 */
async function miloRoot(run, path, top) {
  // The walk keeps the path as given, and compares real paths only to know where the repository ends.
  const end = realpathSync(top)
  for (let directory = resolve(path); ; directory = dirname(directory)) {
    // Paths given to ls-tree and the names it prints are relative to the directory it runs in.
    const listing =
      (await run.git(directory, ['ls-tree', '-r', '-z', 'HEAD', '--', PLUGIN_PATH], {
        allowFailure: true,
      })) ?? ''
    const tracked = listing
      .split('\0')
      .map((entry) => /^\d+ blob ([0-9a-f]{40})\t(.+)$/s.exec(entry))
      .filter((match) => match !== null)
    if (tracked.length) return { root: directory, tracked }
    if (realpathSync(directory) === end || dirname(directory) === directory) return null
  }
}

/** Whether the Milo directory has no uncommitted or untracked change; null output (a failure) is not clean. */
async function cleanAt(run, root) {
  const status = await run.git(root, ['status', '--porcelain', '--untracked-files=all', '--', '.'], {
    allowFailure: true,
  })
  return status !== null && !status.trim()
}

const SOURCE_MESSAGES = {
  milo_source_unresolved:
    'no Milo checkout of this plugin was found; pass --milo-source <clean Milo checkout>',
  milo_source_mismatch:
    "the checkout's plugins/milo differs from this plugin, so it is not this plugin's commit; update the plugin or check out its commit",
  milo_source_dirty:
    'the Milo checkout has uncommitted changes; an installation is built from one clean commit',
}

/**
 * The Milo checkout and commit this plugin belongs to.
 * @param {import('./run.mjs').Run} run
 */
export async function miloSource(run) {
  const plugin = pluginBlobs(run.io.pluginRoot)
  const explicit = run.options.miloSource
  const candidates = explicit ? [{ path: explicit, how: 'operator checkout' }] : candidateCheckouts(run)
  let problem = 'milo_source_unresolved'
  for (const candidate of candidates) {
    const found = await inspect(run, candidate.path, plugin)
    if ('commit' in found) return { ...found, how: candidate.how }
    if (explicit || found.problem !== 'milo_source_unresolved') problem = found.problem
  }
  throw new SetupError(problem, SOURCE_MESSAGES[problem])
}

/**
 * Whether the installation runs `commit`: the release plan of that commit against the deployed component
 * commits rebuilds nothing and changes no component commit, which is how the installation command itself
 * decides that a release is already deployed. Unknown deployed commits count as different.
 */
export async function runsCommit(run, checkout, commit, deployed) {
  const planner = join(checkout, 'scripts', 'cloud', 'release-plan.mjs')
  if (!existsSync(planner)) return false
  const { releasePlan } = await import(pathToFileURL(planner).href)
  /** @type {Map<string, string[] | null>} */
  const diffs = new Map()
  for (const from of new Set(Object.values(deployed))) {
    if (!COMMIT.test(from ?? '') || from === commit) continue
    // Paths relative to the Milo directory, and only its own: the planner reads Milo's layout, and a repository
    // holding Milo in a subdirectory changes other projects too.
    const listed = await run.git(checkout, ['diff', '--name-only', '--relative', `${from}..${commit}`], {
      allowFailure: true,
    })
    diffs.set(from, listed === null ? null : listed.split('\n').filter(Boolean))
  }
  const plan = releasePlan({ revision: commit, deployed, changed: (from) => diffs.get(from) ?? null })
  return plan.images.length === 0 && (plan.zips ?? []).length === 0 && !plan.stack
}

/** The environment without the variables the operator named for tokens: the installation needs none of them. */
function withoutSecrets(run) {
  const env = { ...run.io.env }
  for (const name of [run.options.trackerTokenEnv, run.options.trackerUserEnv, run.options.sourceTokenEnv])
    if (name) delete env[name]
  return env
}

const union = (base, extra) => [...new Set([...base, ...extra])]

/** The provider origins the project needs that an installation allows only when told. */
export function neededOrigins(facts, region, tracker) {
  const origins = []
  if (facts.provider === 'codecommit' && facts.region !== region)
    origins.push(
      `https://codecommit.${facts.region}.amazonaws.com`,
      `https://codebuild.${facts.region}.amazonaws.com`
    )
  if (facts.provider === 'github') origins.push(GITHUB_API)
  if (tracker?.provider === 'linear') origins.push(LINEAR_API)
  if (tracker?.provider === 'github') origins.push(GITHUB_API)
  if (tracker?.provider === 'jira') origins.push(tracker.origin)
  return [...new Set(origins)]
}

/** The installation command's options that bring the installation to what the project needs. */
export function deployOptions({ installation, roleArn, origins, operator, alarmEmail }) {
  const options = []
  if (!installation.exists || installation.parameters.InstallationAgent !== 'enabled')
    options.push('--agent', 'enabled')
  const roles = installation.exists ? installation.sourceRoles : []
  if (roleArn && !roles.includes(roleArn)) options.push('--source-roles', union(roles, [roleArn]).join(','))
  const allowed = installation.exists ? installation.providerOrigins : DEFAULT_PROVIDER_ORIGINS
  if (!origins.every((origin) => allowed.includes(origin)))
    options.push('--provider-origins', union(allowed, origins).join(','))
  if (!installation.exists) options.push('--operator', operator)
  if (alarmEmail && (!installation.exists || installation.parameters.AlarmEmail !== alarmEmail))
    options.push('--alarm-email', alarmEmail)
  return options
}

const describeCommits = (commits) =>
  Object.entries(commits)
    .map(([component, commit]) => `${component} ${commit ? String(commit).slice(0, 12) : 'none'}`)
    .join(', ')

const statusPath = (directory) => join(directory, 'install-status.json')
const pidPath = (directory) => join(directory, 'install.pid')
/** The detached installation's process id, or null. */
function installPid(directory) {
  if (!existsSync(pidPath(directory))) return null
  const pid = Number(readFileSync(pidPath(directory), 'utf8').trim())
  return Number.isInteger(pid) && pid > 0 ? pid : null
}
export const logPath = (directory) => join(directory, 'install.log')

/** The detached installation's state, or null before one started. */
export function installStatus(directory) {
  const path = statusPath(directory)
  if (!existsSync(path)) return null
  try {
    return JSON.parse(readFileSync(path, 'utf8'))
  } catch {
    return null
  }
}
const writeStatus = (directory, status) =>
  writeFileSync(statusPath(directory), JSON.stringify(status) + '\n', { mode: 0o600 })

/**
 * The `install` subcommand: plan, apply (start the installation command detached) or wait for it.
 * @param {import('./run.mjs').Run} run
 * @param {{ facts: any, region: string, installation: any, roleArn: string | null, tracker: any, directory: string }} context
 */
export async function installStep(run, { facts, region, installation, roleArn, tracker, directory }) {
  if (run.options.wait) return await waitForInstall(run, directory)
  const source = await miloSource(run)
  const namespace = installationNamespace(run)
  const origins = neededOrigins(facts, region, tracker)
  const sameCommit = installation.exists
    ? await runsCommit(run, source.path, source.commit, installation.commits)
    : false
  run.result.milo = { commit: source.commit, checkout: source.path, how: source.how }
  run.result.installation = installation.exists
    ? {
        exists: true,
        region,
        namespace,
        commits: installation.commits,
        runsPluginCommit: sameCommit,
        address: installation.address,
      }
    : { exists: false, region, namespace }
  const options = deployOptions({
    installation,
    roleArn,
    origins,
    operator: run.options.operator,
    alarmEmail: run.options.alarmEmail,
  })
  const target = installationTarget(namespace, region)
  const settings = options.length ? options.join(' ') : 'no option changes'
  /** @type {{ action: string, target: string, detail?: string }[]} */
  let changes = []
  let blocked = null
  if (!installation.exists && !run.options.operator)
    blocked = {
      category: 'invalid_input',
      message: 'a first installation needs the first operator: --operator <email>',
    }
  else if (!installation.exists)
    changes = [{ action: 'install', target, detail: `commit ${source.commit}; ${settings}` }]
  else if (!sameCommit) {
    if (run.options.allowUpdate)
      changes = [
        {
          action: 'update',
          target,
          detail: `from ${describeCommits(installation.commits)} to ${source.commit}; ${settings}`,
        },
      ]
    else {
      blocked = {
        category: 'installation_commit_differs',
        message: `the installation runs ${describeCommits(installation.commits)}, not this plugin's commit ${source.commit}; it was left unchanged`,
      }
      run.remain(
        'confirm_update',
        `Confirm updating the installation in ${region} to ${source.commit}, then rerun install with --allow-update.`
      )
    }
  } else if (options.length)
    changes = [{ action: 'update-parameters', target, detail: `commit ${source.commit}; ${settings}` }]
  if (!changes.length && !blocked) run.reuse(target, `runs ${source.commit}`)
  if (!run.confirm(changes, blocked) || !changes.length) return
  const running = installStatus(directory)
  const runningPid = installPid(directory)
  if (running?.state === 'running' && runningPid && run.io.alive(runningPid))
    throw new SetupError('install_running', 'an installation started earlier is still running; wait for it')
  writeFileSync(logPath(directory), '', { mode: 0o600 })
  writeFileSync(pidPath(directory), '', { mode: 0o600 })
  const status = {
    state: 'running',
    commit: source.commit,
    region,
    action: changes[0].action,
    startedAt: new Date(run.io.now()).toISOString(),
  }
  writeStatus(directory, status)
  const pid = await run.io.detach(
    [
      run.io.script,
      'install-run',
      '--state-dir',
      directory,
      '--milo-source',
      source.path,
      '--commit',
      source.commit,
      '--region',
      region,
      '--namespace',
      namespace,
      '--action',
      changes[0].action,
      '--deploy-options',
      JSON.stringify(options),
    ],
    { env: withoutSecrets(run) }
  )
  // The runner owns the status file; the process id goes to a file of its own.
  if (pid) writeFileSync(pidPath(directory), `${pid}\n`, { mode: 0o600 })
  run.result.install = { state: 'running', log: logPath(directory) }
  run.remain(
    'wait_install',
    'The installation is running; wait for it with install --wait before the next step.'
  )
}

/** Wait for the detached installation to end, up to --timeout-minutes. */
async function waitForInstall(run, directory) {
  const deadline = run.io.now() + Number(run.options.timeoutMinutes ?? 8) * 60_000
  for (;;) {
    const status = installStatus(directory)
    if (!status) throw new SetupError('install_missing', 'no installation was started in this session')
    const pid = installPid(directory)
    if (status.state === 'running' && pid && !run.io.alive(pid)) {
      writeStatus(directory, { ...status, state: 'failed', category: 'install_interrupted' })
      continue
    }
    if (status.state !== 'running') {
      run.result.install = { ...status, log: logPath(directory) }
      if (status.state === 'failed')
        throw new SetupError(
          status.category ?? 'install_failed',
          'the installation command did not finish; see the install log',
          {
            log: logPath(directory),
          }
        )
      // The detached installation recorded what it changed in the session journal itself.
      return
    }
    if (run.io.now() >= deadline) {
      run.result.install = { state: 'running', log: logPath(directory) }
      run.remain('wait_install', 'The installation is still running; run install --wait again.')
      return
    }
    await run.io.sleep(10_000)
  }
}

/**
 * The detached installation: the checkout must still be clean at the planned commit; then the frozen install
 * and the installation command, and finally the installation must run that commit.
 * @param {import('./run.mjs').Run} run
 */
export async function installRunner(run) {
  const { stateDir: directory, miloSource: checkout, commit, region, action } = run.options
  const log = logPath(directory)
  const status = installStatus(directory) ?? {}
  /** @type {(state: string, category?: string | null) => void} */
  const finish = (state, category = null) =>
    writeStatus(directory, { ...status, state, category, endedAt: new Date(run.io.now()).toISOString() })
  try {
    const head = (await run.git(checkout, ['rev-parse', 'HEAD'], { allowFailure: true }))?.trim()
    if (head !== commit || !(await cleanAt(run, checkout)))
      throw new SetupError('milo_source_moved', 'the Milo checkout is no longer clean at the planned commit')
    const env = { ...run.io.env, MILO_REGION: region, AWS_PAGER: '' }
    const install = await run.io.exec('bun', ['install', '--frozen-lockfile'], {
      cwd: checkout,
      env,
      log,
      timeout: 1_800_000,
    })
    if (install.code !== 0)
      throw new SetupError('install_failed', 'bun install --frozen-lockfile failed in the Milo checkout')
    const options = JSON.parse(run.options.deployOptions ?? '[]')
    const namespace = installationNamespace(run)
    const deployed = await run.io.exec('bun', ['run', 'cloud:deploy', '--namespace', namespace, ...options], {
      cwd: checkout,
      env,
      log,
      timeout: 4 * 3_600_000,
    })
    if (deployed.code !== 0) throw new SetupError('install_failed', 'bun run cloud:deploy failed')
    const after = await readInstallation(run, region)
    if (!after.exists || !(await runsCommit(run, checkout, commit, after.commits)))
      throw new SetupError(
        'installed_commit_mismatch',
        'after the installation command the installation does not run the planned commit'
      )
    finish('succeeded')
    run.change(
      action === 'install' ? 'installed' : 'updated',
      installationTarget(namespace, region),
      `commit ${commit}`
    )
  } catch (error) {
    finish('failed', error instanceof SetupError ? error.category : 'install_failed')
    throw error
  }
}
