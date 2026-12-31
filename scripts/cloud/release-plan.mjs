import { COMMIT, DOCKERFILES, IMAGES, requireValue } from './common.mjs'
import { buildInput } from './context.mjs'
import { LAMBDA_PACKAGES } from '../../packages/infra/src/lambda-packages.ts'

// The one build every image and zip takes its executables from, and the context verification it runs from.
const SERVER_BUILD = [
  'scripts/cloud/build-server.mjs',
  'scripts/cloud/common.mjs',
  'scripts/cloud/context.mjs',
]
// The verified build every image goes through: a change to it rebuilds every image.
const BUILD = [
  ...SERVER_BUILD,
  'scripts/architecture.mjs',
  'scripts/cloud/build-image.mjs',
  'scripts/cloud/probe-image.cjs',
  'scripts/cloud/tools-context.mjs',
]
// The verified zip build: the packing script and the build of the executables.
const ZIP_BUILD = [...SERVER_BUILD, 'scripts/cloud/build-zip.mjs']
const within = (prefixes) => (path) =>
  prefixes.some((prefix) => (prefix.endsWith('/') ? path.startsWith(prefix) : path === prefix))
// The control image's Dockerfile, which sits beside the workspace whose executables it holds but is no part of it.
const CONTROL_DOCKERFILE = DOCKERFILES.worker
/** The server's workspace as the build context carries it: manifests, non-test sources and embedded documents. */
const serverSources = (path) => path.startsWith('server/') && path !== CONTROL_DOCKERFILE && buildInput(path)
const ZIPS = Object.keys(LAMBDA_PACKAGES)

/**
 * The source inputs each released component is built from. A component whose inputs did not change between
 * its deployed commit and the release keeps its deployed commit, so the platform update leaves it alone.
 */
export const COMPONENT_INPUTS = {
  // The runtime image is the server's runtime executables with the runner's assets beside them.
  runtime: (path) =>
    within([...BUILD, 'tools.lock.json', DOCKERFILES.runtime, 'packages/runner/assets/'])(path) ||
    serverSources(path),
  // The control image: the server's control steps, with git, on the Lambda OS-only runtime.
  worker: (path) => within([...BUILD, CONTROL_DOCKERFILE])(path) || serverSources(path),
  // The Lambda zips (the API and the deployment steps) are built from the workspace alone.
  ...Object.fromEntries(ZIPS.map((zip) => [zip, (path) => within(ZIP_BUILD)(path) || serverSources(path)])),
  configuration: within(['packages/infra/']),
}
const PARAMETERS = {
  worker: 'WorkerSourceCommit',
  runtime: 'RuntimeSourceCommit',
  ...Object.fromEntries(ZIPS.map((component) => [component, LAMBDA_PACKAGES[component].commit])),
  configuration: 'ConfigurationSourceCommit',
}

/**
 * Which images and Lambda zips a release rebuilds and which platform parameters it changes. `changed(from)`
 * answers the paths that differ between a deployed commit and the release, or null when that commit is unknown
 * here, in which case the component is rebuilt.
 */
export function releasePlan({ revision, deployed, changed }) {
  requireValue(COMMIT.test(revision), 'Release revision must be 40 hex')
  const differs = (component, from) => {
    if (!COMMIT.test(from ?? '')) return true
    if (from === revision) return false
    const paths = changed(from)
    return paths === null || paths.some(COMPONENT_INPUTS[component])
  }
  const images = IMAGES.filter((component) => differs(component, deployed[component]))
  const zips = ZIPS.filter((component) => differs(component, deployed[component]))
  const rebuild = [...images, ...zips]
  const configuration = differs('configuration', deployed.configuration)
  const parameters = Object.fromEntries(
    Object.entries(PARAMETERS).map(([component, name]) => [
      name,
      component === 'configuration'
        ? configuration
          ? revision
          : deployed.configuration
        : rebuild.includes(component)
          ? revision
          : deployed[component],
    ])
  )
  return {
    revision,
    images,
    zips,
    parameters,
    // A release that changes no platform parameter needs no stack update at all.
    stack: Object.entries(PARAMETERS).some(([component, name]) => parameters[name] !== deployed[component]),
  }
}

/** The canonical record schemas, which the API and the control steps read and write their records by. */
const RECORDS = (path) =>
  path.startsWith('contracts/store/') && path.endsWith('.json') && path !== 'contracts/store/examples.json'

/** What `next` writes that a release of `previous` refuses: a required field it does not know, or one it misses. */
function refusedFields(previous, next, path) {
  if (!previous || !next || typeof previous !== 'object' || typeof next !== 'object') return []
  if (
    Array.isArray(previous) !== Array.isArray(next) ||
    (Array.isArray(next) && next.length !== previous.length)
  )
    return []
  const found = []
  if (previous.type === 'object' && next.type === 'object') {
    const known = previous.properties ?? {}
    const written = next.properties ?? {}
    for (const name of next.required ?? [])
      if (!Object.hasOwn(known, name)) found.push(`${path} requires the new field ${name}`)
    for (const name of previous.required ?? [])
      if (!Object.hasOwn(written, name))
        found.push(`${path} drops the field ${name} the deployed release requires`)
  }
  return found.concat(...Object.keys(next).map((key) => refusedFields(previous[key], next[key], path)))
}

/**
 * The record changes with which a rollback could not go back: Platform's rollback runs the deployed release on
 * the records this one wrote, so a field becomes required, or goes away, only in the release after one that
 * wrote it as optional. `show(commit, path)` answers a file of a commit, or null when it has none.
 */
export function recordBreaks({ revision, deployed, changed, show }) {
  const commits = new Set(['worker', ...ZIPS].map((component) => deployed[component]))
  const found = [...commits]
    .filter((from) => COMMIT.test(from ?? '') && from !== revision)
    .flatMap((from) =>
      (changed(from) ?? []).filter(RECORDS).flatMap((path) => {
        const [previous, next] = [from, revision].map((commit) => JSON.parse(show(commit, path) ?? 'null'))
        return refusedFields(previous, next, path)
      })
    )
  return [...new Set(found)]
}
