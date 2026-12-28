// The Go executables of one release, built once from the verified source context of its commit: every Lambda
// zip and both images take their executables from this one build, so a commit gives the same bytes in each and
// the module compiles once per release. The installation builder and a local build run this same script:
//   bun scripts/cloud/context.mjs --out <context> --revision <commit>
//   bun scripts/cloud/build-go.mjs --context <context> --revision <commit> \
//     --components 'go-api worker runtime' --out <executables>
import { createHash } from 'node:crypto'
import {
  lstatSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  readdirSync,
  renameSync,
  rmSync,
  writeFileSync,
} from 'node:fs'
import { dirname, join, resolve } from 'node:path'
import {
  COMMIT,
  ROOT,
  hash,
  json,
  main,
  newDirectory,
  options,
  requireValue,
  run,
  verifyInventory,
} from './common.mjs'
import { verifyContext } from './context.mjs'

/**
 * The Go toolchain every release executable is built with: the release server/go.mod's `go` line names, as
 * `go1.<minor>.<patch>`. The builder downloads exactly this release.
 */
export const GO_VERSION =
  'go' + /^go (\d+\.\d+\.\d+)$/m.exec(readFileSync(join(ROOT, 'server/go.mod'), 'utf8'))[1]
/**
 * The Go commands (under `server/cmd/`) each released component holds: a zip holds its one command as its
 * `bootstrap`, an image its commands under `/opt/milo/bin/`.
 */
export const COMMANDS = {
  'go-api': ['api'],
  'deploy-steps': ['deploy-step'],
  worker: ['dispatcher', 'conductor-step'],
  runtime: ['runtime', 'runtime-worker'],
}
/** A command that is not under `server/cmd/`: the test helper `bun run test:flow` runs in the runtime image. */
const PACKAGES = { fixtureserver: './internal/api/fixtureserver' }
/**
 * The local development runtime (Compose's `runtime`, `bun run test:runtime`, `bun run test:flow`): the runtime image's
 * commands with the development assembly, the native gate and the delivery flows, which the production image does
 * not carry.
 */
export const DEVELOPMENT_COMMANDS = [
  ...COMMANDS.runtime,
  'runtime-development',
  'runtime-verify',
  'fixtureserver',
]
/**
 * The local full stack (`bun run local:app`, Compose's `app` profile): the development runtime's commands and the
 * control services' the local control image (`server/Control.Dockerfile`'s `local` stage) holds.
 */
export const LOCAL_APP_COMMANDS = [
  ...DEVELOPMENT_COMMANDS,
  'api',
  'worker',
  'local-setup',
  'local-console',
  'operator',
]
/**
 * What goes into the build: no cgo, the release platform, the module's own pinned dependencies, no workspace
 * and only the local toolchain. Settings that only say where modules come from are kept; go.sum verifies them.
 */
const GO_SETTINGS = {
  CGO_ENABLED: '0',
  GOOS: 'linux',
  GOARCH: 'arm64',
  GOARM64: 'v8.0',
  GOFLAGS: '-mod=readonly',
  GOTOOLCHAIN: 'local',
  GOWORK: 'off',
}
const GO_SOURCES = new Set([
  'GOPATH',
  'GOMODCACHE',
  'GOCACHE',
  'GOPROXY',
  'GOSUMDB',
  'GONOSUMDB',
  'GOPRIVATE',
  'GONOPROXY',
  'GOINSECURE',
  'GOTMPDIR',
  'GOROOT',
])
/**
 * No paths, no VCS stamp, no symbol table or DWARF (`-s` implies `-w`) and an empty build ID; `lambda.norpc`
 * leaves out the RPC mode the OS-only runtime never uses.
 */
export const GO_BUILD_FLAGS = [
  '-trimpath',
  '-buildvcs=false',
  '-tags',
  'lambda.norpc',
  '-ldflags',
  '-s -buildid=',
]

export function goEnvironment(base = process.env) {
  const environment = Object.fromEntries(
    Object.entries(base).filter(([key]) => !/^(?:GO|CGO_)/.test(key) || GO_SOURCES.has(key))
  )
  return { ...environment, ...GO_SETTINGS }
}

/** Whether `bytes` is a 64-bit little-endian ELF executable for AArch64. */
export const isArm64Elf = (bytes) =>
  bytes.length > 20 &&
  bytes.subarray(0, 4).equals(Buffer.from([0x7f, 0x45, 0x4c, 0x46])) &&
  bytes[4] === 2 &&
  bytes[5] === 1 &&
  bytes.readUInt16LE(18) === 183

/** One `go build` of `commands` of the module in `server` into the existing directory `out`. */
export function goBuild({ server, commands, out, go = 'go' }) {
  const packages = commands.map((name) => PACKAGES[name] ?? `./cmd/${name}`)
  run(go, ['build', ...GO_BUILD_FLAGS, '-o', `${out}/`, ...packages], {
    cwd: server,
    env: goEnvironment(),
    stdio: ['ignore', 'inherit', 'inherit'],
    timeout: 900_000,
  })
}

const MARKER = '.milo-executables.json'

/**
 * Build the commands of `components` from a verified context into the new directory `out`, with a manifest
 * that binds each executable's digest to the context's commit and tree. `go` must be the pinned toolchain.
 */
export function buildExecutables({ context, revision, components, out, go = 'go' }) {
  requireValue(
    COMMIT.test(revision ?? '') &&
      components.length > 0 &&
      components.every((component) => Object.hasOwn(COMMANDS, component)),
    `Choose components of ${Object.keys(COMMANDS).join(', ')} and a 40-hex revision`
  )
  const source = verifyContext(context)
  requireValue(source.sourceCommit === revision, 'Executables revision does not match the prepared source')
  const version = run(go, ['env', 'GOVERSION'], { env: goEnvironment() }).trim()
  requireValue(
    version === GO_VERSION,
    `Release executables are built with ${GO_VERSION}, not ${version || 'no Go'}`
  )
  const commands = [...new Set(components.flatMap((component) => COMMANDS[component]))].sort()
  const server = join(context, 'server')
  // A module cache restored from elsewhere must still hold exactly the modules go.sum names.
  run(go, ['mod', 'verify'], { cwd: server, env: goEnvironment(), timeout: 900_000 })
  const destination = newDirectory(out)
  goBuild({ server, commands, out: destination, go })
  const files = commands.map((path) => {
    const bytes = readFileSync(join(destination, path))
    requireValue(isArm64Elf(bytes), `The built ${path} is not a linux/arm64 executable`)
    return { path, sha256: hash(bytes), bytes: bytes.length }
  })
  const manifest = {
    version: 1,
    sourceCommit: revision,
    sourceTreeSha256: source.sourceTreeSha256,
    go: version,
    platform: 'linux/arm64',
    files,
  }
  writeFileSync(join(destination, MARKER), JSON.stringify(manifest, null, 2) + '\n', { flag: 'wx' })
  return manifest
}

/**
 * Verify that `directory` holds the unchanged executables of the context `source` describes, and every
 * command `names` lists, before a zip or an image takes them.
 */
export function verifyExecutables(directory, source, names) {
  const manifest = json(join(directory, MARKER))
  requireValue(
    manifest.version === 1 &&
      manifest.sourceCommit === source.sourceCommit &&
      manifest.sourceTreeSha256 === source.sourceTreeSha256 &&
      manifest.go === GO_VERSION,
    'Executables were not built from this context'
  )
  verifyInventory(directory, manifest.files, {
    markers: [MARKER],
    safe: (path) => /^[a-z][a-z0-9-]*$/.test(path),
    sizes: true,
    messages: {
      unsafe: 'Unsafe executable name',
      duplicate: 'Duplicate executable',
      notFile: (path) => `Non-file executable: ${path}`,
      changed: (path) => `Changed executable: ${path}`,
      symlink: 'Executables cannot contain symlinks',
      unexpected: (path) => `Unexpected executable: ${path}`,
    },
  })
  const built = new Set(manifest.files.map((file) => file.path))
  for (const name of names) requireValue(built.has(name), `Missing executable: ${name}`)
  return manifest
}

/**
 * The local images' executables, built from the working tree with the release settings and flags into `out`
 * (replaced as a whole), for Compose to build its images from: `commands` is DEVELOPMENT_COMMANDS for the
 * development runtime alone, LOCAL_APP_COMMANDS for the local full stack. Any local Go of server/go.mod's release
 * builds them.
 */
export function buildDevelopmentExecutables(
  out = join(ROOT, '.milo/executables'),
  commands = DEVELOPMENT_COMMANDS
) {
  mkdirSync(dirname(out), { recursive: true })
  const work = mkdtempSync(`${out}-`)
  try {
    goBuild({ server: join(ROOT, 'server'), commands, out: work })
    rmSync(out, { recursive: true, force: true })
    renameSync(work, out)
  } catch (error) {
    rmSync(work, { recursive: true, force: true })
    throw error
  }
  return out
}

/**
 * The revision of the executables in `directory`: the first 40 hexadecimal digits of the SHA-256 over each file's
 * name, size and bytes in name order. The local full stack builds its runtime image and points its control
 * services at this one value, so the runtime refuses every control from another build.
 */
export function executablesRevision(directory) {
  const digest = createHash('sha256')
  for (const name of readdirSync(directory).sort()) {
    const path = join(directory, name)
    requireValue(lstatSync(path).isFile(), `Non-file executable: ${name}`)
    const bytes = readFileSync(path)
    digest.update(`${name}\0${bytes.length}\0`).update(bytes)
  }
  return digest.digest('hex').slice(0, 40)
}

main(import.meta.url, (argv) => {
  const args = options(argv, ['context', 'revision', 'components', 'out'])
  const manifest = buildExecutables({
    context: resolve(args.context),
    revision: args.revision,
    components: args.components.split(/[\s,]+/).filter(Boolean),
    out: resolve(args.out),
    ...(args.go ? { go: args.go } : {}),
  })
  console.log(
    JSON.stringify({
      executables: resolve(args.out),
      files: Object.fromEntries(manifest.files.map((file) => [file.path, file.sha256])),
    })
  )
})
