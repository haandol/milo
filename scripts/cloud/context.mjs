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
  // The control image's build: the Go control steps on the Lambda OS-only runtime.
  if (path === 'server/Control.Dockerfile') return true
  // The Go server: its module, its sources without tests or fixtures, and the contract documents it embeds,
  // the named definitions the store's record documents refer to included.
  if (/^server\/go\.(?:mod|sum)$/.test(path)) return true
  // The zone database the server reads every time zone from, so no host's zone files decide a time.
  if (path === 'server/internal/tz/zoneinfo.zip' || path === 'server/internal/tz/zones.json') return true
  // The canonical database schema the store embeds.
  if (path === 'server/internal/store/schema.sql') return true
  // The run candidate's shape the Runs service embeds.
  if (path === 'server/internal/api/features/runs/handler/candidate_shape.json') return true
  if (/^server\/(?:cmd|internal)\/(?:[a-z0-9-]+\/)*[a-z0-9_]+\.go$/.test(path) && !/_test\.go$/.test(path))
    return true
  if (
    /^server\/internal\/contract\/[a-z]+\/(?:schema|answers)\/(?:[a-z0-9-]+\/)*[A-Za-z0-9-]+\.json$/.test(
      path
    )
  )
    return true
  // The Code Runtime image's Dockerfile and the assets it copies beside the Go executables.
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
  requireValue(paths.includes('server/go.mod'), 'The Go server is not in the reviewed commit')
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
