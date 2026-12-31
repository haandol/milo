import { writeFileSync } from 'node:fs'
import { join, resolve } from 'node:path'
import {
  ROOT,
  COMMIT,
  exportInventory,
  hash,
  json,
  main,
  options,
  requireValue,
  run,
  verifyInventory,
} from './common.mjs'

const MARKER = '.milo-build-context.json'

/** A crate's own test modules, which compile for its tests alone. */
const RUST_TESTS = /\/(?:tests|[a-z0-9_]+_tests)\.rs$/

/** Export only reviewed source/build inputs; user configuration, caches, keys and dependency trees never enter COPY. */
export function buildInput(path) {
  if (/(^|\/)(?:node_modules|dist|\.git|\.milo|\.local|\.aws|\.ssh|tests|__tests__)(\/|$)/.test(path))
    return false
  if (/(?:^|\/)(?:\.env(?:\..*)?|[^/]+\.env|credentials(?:\.json)?|config\.json|id_[^/]+)$/.test(path))
    return false
  if (/\.(?:pem|key|p12|pfx|sqlite|db)$/.test(path) || /\.(?:test|spec)\.[cm]?[jt]s$/.test(path)) return false
  // The pinned tools the Code Runtime image carries.
  if (path === 'tools.lock.json') return true
  if (/^scripts\/.*\.(?:ts|mjs|cjs|js)$/.test(path)) return true
  // The control image's build: the control steps on the Lambda OS-only runtime.
  if (path === 'server/Control.Dockerfile') return true
  // The server's workspace: its manifests, its sources without tests or fixtures, and the documents they embed.
  // Every crate enters as a whole, since one without a manifest or a source fails the build of all. The rules between
  // the crates stay out as a whole: that crate has only tests, and no other names it.
  if (/^server\/(?:Cargo\.toml|Cargo\.lock|rust-toolchain\.toml)$/.test(path)) return true
  const [, crate = '', file = ''] = /^server\/crates\/([a-z0-9-]+)\/(.+)$/.exec(path) ?? []
  if (crate === 'architecture') return false
  if (file === 'Cargo.toml' || file === 'build.rs') return true
  if (/^src\/(?:[a-z0-9_-]+\/)*[a-z0-9_-]+\.rs$/.test(file)) return !RUST_TESTS.test(file)
  // What a crate embeds is in its `data/`, and the generated contract documents in the contract crates.
  if (/^data\/(?:[A-Za-z0-9_-]+\/)*[A-Za-z0-9_-][A-Za-z0-9._-]*$/.test(file)) return true
  if (['chttp', 'cruntime', 'cstore'].includes(crate))
    return /^(?:schema|answers)\/(?:[a-z0-9-]+\/)*[A-Za-z0-9-]+\.json$/.test(file)
  // The Code Runtime image's Dockerfile and the assets it copies beside the server's executables.
  if (path === 'packages/runner/AgentCore.Dockerfile') return true
  return /^packages\/runner\/assets\/.*\.(?:mjs|cjs|js)$/.test(path)
}

export function prepareContext(root, output, revision, git = (args) => run('git', args, { cwd: root })) {
  requireValue(COMMIT.test(revision ?? ''), 'Source revision must be 40 lowercase hex characters')
  requireValue(
    git(['rev-parse', 'HEAD']).trim() === revision,
    'Source revision must be the checked-out commit'
  )
  requireValue(
    // Scoped to Milo's directory, like the listing below: other projects in the repository are not inputs.
    git(['status', '--porcelain=v1', '--untracked-files=all', '--', '.']).trim() === '',
    'Commit/review source changes before creating a release image context'
  )
  const paths = git(['ls-files', '-z']).split('\0').filter(buildInput).sort()
  requireValue(paths.includes('server/Cargo.toml'), 'The server is not in the reviewed commit')
  const { destination, files } = exportInventory(root, output, paths, {
    sizes: true,
    notFile: (path) => `Build inputs must be regular files: ${path}`,
  })
  const manifest = {
    version: 1,
    sourceCommit: revision,
    sourceTreeSha256: hash(JSON.stringify(files)),
    files,
  }
  writeFileSync(join(destination, MARKER), JSON.stringify(manifest, null, 2) + '\n')
  verifyContext(destination)
  return manifest
}

/** Verify both listed bytes and absence of extra files before anything is built from the context. */
export function verifyContext(root) {
  const manifest = json(join(root, MARKER))
  requireValue(manifest.version === 1 && COMMIT.test(manifest.sourceCommit ?? ''), 'Invalid context manifest')
  requireValue(Array.isArray(manifest.files) && manifest.files.length > 0, 'Context has no source evidence')
  verifyInventory(root, manifest.files, {
    markers: [MARKER],
    safe: (path) => buildInput(path) && !path.split('/').includes('..') && !path.startsWith('/'),
    sizes: true,
    messages: {
      unsafe: 'Unsafe context path',
      duplicate: 'Duplicate context file',
      notFile: (path) => `Non-file context entry: ${path}`,
      changed: (path) => `Changed context input: ${path}`,
      symlink: 'Context cannot contain symlinks',
      unexpected: (path) => `Unexpected context input: ${path}`,
    },
  })
  requireValue(
    hash(JSON.stringify(manifest.files)) === manifest.sourceTreeSha256,
    'Context inventory hash mismatch'
  )
  return manifest
}

main(import.meta.url, (argv) => {
  const args = options(argv)
  if (args.verify) {
    const verified = verifyContext(resolve(args.verify))
    console.log(
      JSON.stringify({
        sourceCommit: verified.sourceCommit,
        sourceTreeSha256: verified.sourceTreeSha256,
        files: verified.files.length,
      })
    )
  } else {
    requireValue(args.out && args.revision, 'Use --out directory --revision source-commit')
    const result = prepareContext(ROOT, args.out, args.revision)
    console.log(
      JSON.stringify({
        output: resolve(args.out),
        sourceCommit: result.sourceCommit,
        files: result.files.length,
      })
    )
  }
})
