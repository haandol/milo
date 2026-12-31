// The server's executables of one release, built once from the verified source context of its commit: every Lambda
// zip and both images take their executables from this one build, so a commit gives the same bytes in each and
// the workspace compiles once per release. The installation builder and a local build run this same script:
//   bun scripts/cloud/context.mjs --out <context> --revision <commit>
//   bun scripts/cloud/build-server.mjs --context <context> --revision <commit> \
//     --components 'go-api worker runtime' --out <executables>
import { createHash } from 'node:crypto'
import {
  existsSync,
  lstatSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  readdirSync,
  renameSync,
  rmSync,
  statSync,
  symlinkSync,
  utimesSync,
  writeFileSync,
} from 'node:fs'
import { availableParallelism, homedir, totalmem } from 'node:os'
import { dirname, join, relative, resolve, sep } from 'node:path'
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
 * The Rust release every executable is built with, which server/rust-toolchain.toml names. The builder downloads
 * exactly this release, and rustup installs it on a developer's machine.
 */
export const RUST_VERSION = /^channel = "(\d+\.\d+\.\d+)"$/m.exec(
  readFileSync(join(ROOT, 'server/rust-toolchain.toml'), 'utf8')
)[1]
/** The platform of every executable: linux/arm64 with musl, so each is static and runs on any Linux. */
export const TARGET = 'aarch64-unknown-linux-musl'
/** The workspace package that holds each command, a binary of the command's name. */
export const PACKAGES = {
  api: 'milo-api',
  'conductor-step': 'milo-conductor-step',
  'contract-check': 'milo-contract-check',
  'deploy-step': 'milo-deploystep',
  dispatcher: 'milo-dispatcher',
  fixtureserver: 'milo-fixtureserver',
  'local-console': 'milo-local-console',
  'local-setup': 'milo-persistence',
  operator: 'milo-operator',
  runtime: 'milo-rt-app',
  'runtime-development': 'milo-rt-app',
  'runtime-verify': 'milo-rt-verify',
  'runtime-worker': 'milo-rt-worker',
  worker: 'milo-worker',
}
/**
 * The commands each released component holds: a zip holds its one command as its `bootstrap`, an image its
 * commands under `/opt/milo/bin/`.
 */
export const COMMANDS = {
  'go-api': ['api'],
  'deploy-steps': ['deploy-step'],
  worker: ['dispatcher', 'conductor-step'],
  runtime: ['runtime', 'runtime-worker'],
}
/**
 * Every released command. A release always builds all of them at once, whatever it ships: cargo chooses the
 * features of a shared crate by the commands of one build, so another selection gives a command other bytes.
 */
export const RELEASED = Object.values(COMMANDS).flat()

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
 * What a build takes over from the machine: where programs, temporary files, crates and toolchains are, how to
 * reach the network and how many jobs to run. Everything else stays out, a developer's compiler settings and the
 * credentials of the account included: crates run code of their own while they build.
 */
const KEPT =
  /^(?:PATH|HOME|TMPDIR|CARGO_HOME|RUSTUP_HOME|CARGO_BUILD_JOBS|CARGO_(?:HTTP|NET)_\w+|SSL_CERT_(?:FILE|DIR)|(?:HTTPS?|ALL|NO)_PROXY|(?:https?|all|no)_proxy)$/
/**
 * What decides the bytes, server/Cargo.toml's release profile above all. Cargo reads configuration files of the
 * machine too, in every directory above the workspace and in its home; these settings win over theirs.
 */
const CARGO_SETTINGS = {
  CARGO_ENCODED_RUSTFLAGS: '',
  CARGO_INCREMENTAL: '0',
  CARGO_PROFILE_RELEASE_CODEGEN_UNITS: '1',
  CARGO_PROFILE_RELEASE_DEBUG: 'false',
  CARGO_PROFILE_RELEASE_DEBUG_ASSERTIONS: 'false',
  CARGO_PROFILE_RELEASE_LTO: 'thin',
  CARGO_PROFILE_RELEASE_OPT_LEVEL: 's',
  CARGO_PROFILE_RELEASE_OVERFLOW_CHECKS: 'false',
  CARGO_PROFILE_RELEASE_PANIC: 'unwind',
  CARGO_PROFILE_RELEASE_STRIP: 'true',
  CARGO_PROFILE_RELEASE_TRIM_PATHS: 'all',
  RUSTC_WORKSPACE_WRAPPER: '',
  RUSTC_WRAPPER: '',
}

/**
 * How many crates compile at once unless CARGO_BUILD_JOBS says so: one per processor, but no more than one per
 * 3 GiB of memory, since an AWS SDK crate takes up to 3.5 GiB and none waits for another.
 */
const JOBS = Math.max(1, Math.min(availableParallelism(), Math.floor(totalmem() / (3 * 2 ** 30))))

/** The environment of a cargo command whose output does not depend on the machine's own settings. */
export function cargoEnvironment(base = process.env) {
  return {
    CARGO_BUILD_JOBS: String(JOBS),
    ...Object.fromEntries(Object.entries(base).filter(([key]) => KEPT.test(key))),
    ...CARGO_SETTINGS,
  }
}

/**
 * The environment of a cargo command whose output is a developer's and is kept, above all the tests' and the local
 * commands'. They compile as server/Cargo.toml's dev profile says, incrementally, unless CARGO_INCREMENTAL says
 * otherwise. It sets nothing that would give a crate of the workspace another identity than a plain `cargo` in `server`
 * does, as an empty RUSTC_WORKSPACE_WRAPPER would, so that each goes on with what the other compiled.
 */
export function developmentEnvironment(base = process.env) {
  const { CARGO_INCREMENTAL: _, RUSTC_WORKSPACE_WRAPPER: __, ...settings } = cargoEnvironment(base)
  const chosen = base.CARGO_INCREMENTAL
  return chosen === undefined ? settings : { ...settings, CARGO_INCREMENTAL: chosen }
}

/** A program of the toolchain in the directory `toolchain`, or of the one PATH names. */
const program = (name, toolchain) => (toolchain ? join(toolchain, name) : name)

/** Refuse any other compiler than the declared one. rustup picks it by itself in `server`. */
export function requireToolchain(server, toolchain) {
  for (const name of ['rustc', 'cargo']) {
    let found = 'missing'
    try {
      const answer = run(program(name, toolchain), ['--version'], { cwd: server, env: cargoEnvironment() })
      found = answer.trim().split(' ')[1] ?? found
    } catch (error) {
      if (error.code !== 'ENOENT') throw error
    }
    requireValue(
      found === RUST_VERSION,
      `The server is built with ${name} ${RUST_VERSION} (server/rust-toolchain.toml); this ${name} is ${found}`
    )
  }
}

/**
 * The compiler, archiver and linker for TARGET. Rust brings the linker and musl itself; a C compiler is needed for
 * the assembly and C of `ring`. The one of an ARM64 Linux compiles for it as it is. Anywhere else, macOS above all,
 * clang does with Rust's own archiver (the component llvm-tools) and `stddef.h` from `target`, since the header of
 * Apple's clang asks for one of the system.
 */
function targetTools(server, target, toolchain) {
  const tools = (cc, ar, flags) => ({
    CC_aarch64_unknown_linux_musl: cc,
    AR_aarch64_unknown_linux_musl: ar,
    // Escaped as for a shell, since the path of a checkout may hold a space.
    ...(flags ? { CC_SHELL_ESCAPED_FLAGS: '1', CFLAGS_aarch64_unknown_linux_musl: flags } : {}),
    CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER: 'rust-lld',
  })
  if (process.platform === 'linux' && process.arch === 'arm64') return tools('cc', 'ar')
  const rustc = (...args) => run(program('rustc', toolchain), args, { cwd: server, env: cargoEnvironment() })
  const host = /^host: (\S+)$/m.exec(rustc('-vV'))[1]
  const archiver = join(rustc('--print', 'sysroot').trim(), 'lib/rustlib', host, 'bin/llvm-ar')
  requireValue(existsSync(archiver), 'Install the Rust component llvm-tools (server/rust-toolchain.toml)')
  const headers = join(target, 'c-headers')
  mkdirSync(headers, { recursive: true })
  const header = join(headers, 'stddef.h')
  // Written once: a newer header would compile the C code and all that depends on it again.
  if (!existsSync(header)) writeFileSync(header, STDDEF)
  return tools('clang', archiver, `--target=aarch64-linux-musl -ffreestanding -idirafter '${headers}'`)
}
const STDDEF = `#pragma once
typedef __SIZE_TYPE__ size_t;
typedef __PTRDIFF_TYPE__ ptrdiff_t;
typedef __WCHAR_TYPE__ wchar_t;
#define NULL ((void *)0)
#define offsetof(type, member) __builtin_offsetof(type, member)
`

/**
 * Give every source of the workspace `server` whose own time does not tell that it changed since `target` was last built
 * from it the present time: another file in its place, put there itself or with a directory above it, and one written with
 * an old time. cargo judges by these times what of a kept target directory it has to compile again, and would otherwise go
 * on with what it compiled from the file that was there before. The root of a test program also gets it when its directory,
 * or one in it, changed after it: the root takes its modules from there (server/crates/testmods), and cargo does not see a
 * file that was added.
 */
export function renewTimes(server, target) {
  const crates = join(server, 'crates')
  const entries = readdirSync(crates, { recursive: true, withFileTypes: true }).map((entry) => ({
    path: join(entry.parentPath, entry.name),
    isDirectory: entry.isDirectory(),
    isFile: entry.isFile(),
  }))
  // Which file was at each path when `target` was last built from it. Beside the directory, which cargo makes itself: it
  // then keeps it out of backups.
  const record = `${target}-sources.json`
  const known = existsSync(target) ? recorded(record) : null
  const directories = entries.filter((entry) => entry.isDirectory).map(({ path }) => path)
  const changed = new Map(directories.map((path) => [path, statSync(path, { bigint: true }).mtimeNs]))
  const isBehind = (root, { mtimeNs }) =>
    [...changed].some(([path, time]) => [path, dirname(path)].includes(dirname(root)) && time > mtimeNs)
  const files = entries.filter((entry) => entry.isFile).map(({ path }) => path)
  const found = {}
  for (const path of [join(server, 'Cargo.toml'), ...files]) {
    // An inode may be past what a number holds exactly.
    const times = statSync(path, { bigint: true })
    const name = relative(server, path)
    found[name] = String(times.ino)
    const isAnother = known !== null && known[name] !== found[name]
    // Asked for each file: the start of a long listing would make each renewed file one to renew at the next call too.
    if (isAnother || isWrittenAfter(times) || (TEST_ROOT.test(path) && isBehind(path, times)))
      utimesSync(path, new Date(), new Date())
  }
  mkdirSync(dirname(record), { recursive: true })
  const partial = `${record}.${process.pid}`
  writeFileSync(partial, JSON.stringify(found))
  renameSync(partial, record)
}
/** What the file at `path` records; nothing when it is missing or cannot be read. */
function recorded(path) {
  try {
    return JSON.parse(readFileSync(path, 'utf8'))
  } catch {
    return {}
  }
}
/**
 * Whether a file was written or put in place after the time it carries. The system notes itself when it last changed in
 * any way; a tenth of a second is a write that took time.
 */
const isWrittenAfter = ({ ctimeMs, mtimeMs }) => ctimeMs - mtimeMs > 100n
const TEST_ROOT = /\/tests\/[^/]+\/main\.rs$/

/**
 * The target directory a developer's builds keep: the workspace's own, or CARGO_TARGET_DIR. Below one that lies outside
 * the checkout each checkout gets a directory of its own: cargo tells the crates of two checkouts apart by nothing but
 * the times of their files, and would run for one what it compiled for the other.
 */
export function targetDirectory(server) {
  const directory = resolve(server, process.env.CARGO_TARGET_DIR || 'target')
  const checkout = dirname(server)
  if (directory.startsWith(checkout + sep)) return directory
  return join(directory, `milo-${hash(checkout).slice(0, 12)}`)
}

/** The environment of a cargo command for TARGET in the workspace `server`, whose target directory is `target`. */
export const targetEnvironment = (server, target, toolchain, environment = cargoEnvironment()) => ({
  ...environment,
  ...targetTools(server, target, toolchain),
  RUSTC: program('rustc', toolchain),
})

/**
 * How a developer's cargo command in the workspace `server` compiles what this machine runs: the arguments that choose
 * the platform and the environment. On Linux it is the platform of the executables, for the tests and for the local
 * commands alike, so that each library compiles once for both; no other system runs those.
 */
export function development(server, target) {
  const env = { ...developmentEnvironment(), CARGO_TARGET_DIR: target }
  if (process.platform !== 'linux' || process.arch !== 'arm64') return { platform: [], env }
  return { platform: ['--target', TARGET], env: { ...env, ...targetTools(server, target) } }
}

/** What selects the packages of `commands` in a cargo command. */
export const packagesOf = (commands) =>
  [...new Set(commands.map((name) => PACKAGES[name]))].flatMap((name) => ['--package', name])

/** What selects `commands` in a cargo command: their packages, and of these only their binaries. */
export const selected = (commands) => [
  ...packagesOf(commands),
  ...commands.flatMap((name) => ['--bin', name]),
]

/**
 * A build of `commands` from the workspace in `server` as a release compiles them, or with another `profile` of
 * server/Cargo.toml, with `target` as cargo's target directory, which must not be inside a release context. Answers the
 * directory that holds the executables.
 */
function cargoBuild({ server, commands, target, toolchain, home, profile = 'release' }) {
  // A build of a release never goes on with a part of an earlier one.
  const environment = profile === 'release' ? cargoEnvironment() : developmentEnvironment()
  run(
    program('cargo', toolchain),
    [
      ...['build', '--locked', '--profile', profile, '--target', TARGET, '--target-dir', target],
      ...selected(commands),
    ],
    {
      cwd: server,
      env: {
        ...targetEnvironment(server, target, toolchain, environment),
        ...(home ? { CARGO_HOME: home } : {}),
      },
      stdio: ['ignore', 'inherit', 'inherit'],
      timeout: 2_400_000,
    }
  )
  return join(target, TARGET, profile)
}

const CRATES_IO = 'registry+https://github.com/rust-lang/crates.io-index'

/**
 * Check that a Cargo.lock takes every foreign crate from crates.io by its SHA-256 and that each crate file the
 * cache `registry` already holds has it: cargo checks a crate it downloads, but not one it finds there.
 */
export function verifyCrates(lock, registry) {
  const cache = join(registry, 'cache')
  const indexes = existsSync(cache) ? readdirSync(cache) : []
  for (const entry of lock.split('[[package]]').slice(1)) {
    const value = (key) => new RegExp(`^${key} = "([^"]+)"$`, 'm').exec(entry)?.[1]
    const crate = `${value('name')}-${value('version')}`
    // A package of the workspace has no source.
    if (value('source') === undefined) continue
    requireValue(
      value('source') === CRATES_IO && /^[0-9a-f]{64}$/.test(value('checksum') ?? ''),
      `Not a crate of crates.io with a checksum: ${crate}`
    )
    for (const index of indexes) {
      const file = join(cache, index, `${crate}.crate`)
      if (existsSync(file))
        requireValue(hash(readFileSync(file)) === value('checksum'), `Changed crate in the cache: ${file}`)
    }
  }
}

/**
 * A cargo home of this build alone in `work`, which shares only the crate files and the index with the machine's.
 * So cargo unpacks every source from a crate file that was just checked, never one that was unpacked before.
 */
function releaseHome(work, lock) {
  const registry = join(process.env.CARGO_HOME ?? join(homedir(), '.cargo'), 'registry')
  verifyCrates(lock, registry)
  const home = join(work, 'cargo')
  mkdirSync(join(home, 'registry'), { recursive: true })
  for (const part of ['cache', 'index']) {
    mkdirSync(join(registry, part), { recursive: true })
    symlinkSync(join(registry, part), join(home, 'registry', part))
  }
  return home
}

/**
 * Whether `bytes` is a 64-bit little-endian ELF executable for AArch64 that names no interpreter: it is static and
 * runs on every linux/arm64 system.
 */
export function isStaticArm64Elf(bytes) {
  if (
    bytes.length < 64 ||
    !bytes.subarray(0, 4).equals(Buffer.from([0x7f, 0x45, 0x4c, 0x46])) ||
    bytes[4] !== 2 ||
    bytes[5] !== 1 ||
    bytes.readUInt16LE(18) !== 183
  )
    return false
  const [start, size, count] = [
    Number(bytes.readBigUInt64LE(32)),
    bytes.readUInt16LE(54),
    bytes.readUInt16LE(56),
  ]
  if (count === 0 || start + size * count > bytes.length) return false
  const types = Array.from({ length: count }, (_, index) => bytes.readUInt32LE(start + index * size))
  return !types.includes(PT_INTERP)
}
/** The type of the program header that names a dynamic executable's interpreter. */
const PT_INTERP = 3

const MARKER = '.milo-executables.json'
/**
 * Build the commands of `components` from a verified context into the new directory `out`, with a manifest
 * that binds each executable's digest to the context's commit and tree. Nothing of an earlier build is reused but
 * downloaded crates. `toolchain` is the directory of the pinned `rustc` and `cargo`, PATH's when absent.
 */
export function buildExecutables({ context, revision, components, out, toolchain }) {
  requireValue(
    COMMIT.test(revision ?? '') &&
      components.length > 0 &&
      components.every((component) => Object.hasOwn(COMMANDS, component)),
    `Choose components of ${Object.keys(COMMANDS).join(', ')} and a 40-hex revision`
  )
  const source = verifyContext(context)
  requireValue(source.sourceCommit === revision, 'Executables revision does not match the prepared source')
  const server = join(context, 'server')
  requireToolchain(server, toolchain)
  const destination = newDirectory(out)
  const work = mkdtempSync(`${destination}-build-`)
  try {
    const built = cargoBuild({
      server,
      commands: RELEASED,
      target: join(work, 'target'),
      toolchain,
      home: releaseHome(work, readFileSync(join(server, 'Cargo.lock'), 'utf8')),
    })
    const commands = [...new Set(components.flatMap((component) => COMMANDS[component]))].sort()
    const manifest = {
      version: 2,
      sourceCommit: revision,
      sourceTreeSha256: source.sourceTreeSha256,
      rust: RUST_VERSION,
      platform: 'linux/arm64',
      files: commands.map((path) => {
        const bytes = copyExecutable(built, destination, path)
        return { path, sha256: hash(bytes), bytes: bytes.length }
      }),
    }
    writeFileSync(join(destination, MARKER), JSON.stringify(manifest, null, 2) + '\n', { flag: 'wx' })
    return manifest
  } catch (error) {
    rmSync(destination, { recursive: true, force: true })
    throw error
  } finally {
    rmSync(work, { recursive: true, force: true })
  }
}

/** Copy one built command into `out` and answer its bytes. */
function copyExecutable(built, out, name) {
  const bytes = readFileSync(join(built, name))
  requireValue(isStaticArm64Elf(bytes), `The built ${name} is not a static linux/arm64 executable`)
  writeFileSync(join(out, name), bytes, { flag: 'wx', mode: 0o755 })
  return bytes
}

/**
 * Verify that `directory` holds the unchanged executables of the context `source` describes, and every
 * command `names` lists, before a zip or an image takes them.
 */
export function verifyExecutables(directory, source, names) {
  const manifest = json(join(directory, MARKER))
  requireValue(
    manifest.version === 2 &&
      manifest.sourceCommit === source.sourceCommit &&
      manifest.sourceTreeSha256 === source.sourceTreeSha256 &&
      manifest.rust === RUST_VERSION,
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
 * The local images' executables, built from the working tree into `out` (replaced as a whole; a failed build leaves the
 * earlier ones), for Compose to build its images from: `commands` is DEVELOPMENT_COMMANDS for the development runtime
 * alone, LOCAL_APP_COMMANDS for the local full stack. `profile` is `release` for what judges the server as it is
 * released, and `local` for what a developer starts again after every change. The target directory is kept, so only what
 * changed compiles again.
 */
export function buildDevelopmentExecutables({
  out = join(ROOT, '.milo/executables'),
  commands = DEVELOPMENT_COMMANDS,
  profile = 'release',
} = {}) {
  const server = join(ROOT, 'server')
  requireToolchain(server)
  mkdirSync(dirname(out), { recursive: true })
  const work = mkdtempSync(`${out}-`)
  try {
    const target = targetDirectory(server)
    renewTimes(server, target)
    const built = cargoBuild({ server, commands, profile, target })
    for (const name of commands) copyExecutable(built, work, name)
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
    toolchain: args.toolchain && resolve(args.toolchain),
  })
  console.log(
    JSON.stringify({
      executables: resolve(args.out),
      files: Object.fromEntries(manifest.files.map((file) => [file.path, file.sha256])),
    })
  )
})
