import { readFileSync, writeFileSync } from 'node:fs'
import { join, resolve } from 'node:path'
import {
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

const MARKER = '.milo-tools-context.json'
const safePath = (path) =>
  !path.split('/').includes('..') &&
  !path.startsWith('/') &&
  (path === 'LICENSE' || /^plugins\/(?:adr-writer|ontology-writer)\//.test(path)) &&
  !/(^|\/)(?:\.env(?:\..*)?|[^/]+\.env|\.aws|\.ssh|node_modules)(\/|$)/.test(path)

function toolLock(path) {
  const lock = json(path)
  requireValue(
    /^\d+\.\d+\.\d+$/.test(lock.version ?? '') &&
      lock.tag === `v${lock.version}` &&
      COMMIT.test(lock.commit ?? '') &&
      JSON.stringify(lock.plugins) === JSON.stringify(['adr-writer', 'ontology-writer']),
    'tools.lock.json must name a release, its tag and commit, and the adr-writer and ontology-writer plugins'
  )
  return lock
}

/** Export the exact local tools commit named in tools.lock.json; no checkout, clone, fetch or network operation occurs. */
export function prepareTools(
  checkout,
  output,
  lockPath,
  git = (args) => run('git', args, { cwd: checkout })
) {
  const lock = toolLock(lockPath)
  requireValue(
    git(['rev-parse', 'HEAD']).trim() === lock.commit,
    'Tool checkout commit differs from tools.lock.json'
  )
  requireValue(
    git(['rev-parse', `${lock.tag}^{commit}`]).trim() === lock.commit,
    'Tool tag differs from tools.lock.json'
  )
  requireValue(
    git(['remote', 'get-url', 'origin']).trim() === lock.repository,
    'Tool repository differs from tools.lock.json'
  )
  requireValue(
    git(['status', '--porcelain=v1', '--untracked-files=all']).trim() === '',
    'Tool checkout must be clean'
  )
  const paths = git(['ls-files', '-z']).split('\0').filter(safePath).sort()
  requireValue(paths.includes('LICENSE'), 'Tool license is required')
  const { destination, files } = exportInventory(checkout, output, paths, {
    notFile: () => 'Tool context rejects symlinks',
  })
  const manifest = {
    version: 1,
    commit: lock.commit,
    toolsVersion: lock.version,
    lockSha256: hash(readFileSync(lockPath)),
    files,
  }
  writeFileSync(join(destination, MARKER), JSON.stringify(manifest, null, 2) + '\n')
  verifyTools(destination, lockPath)
  return manifest
}

export function verifyTools(directory, lockPath) {
  const lock = toolLock(lockPath)
  const manifest = json(join(directory, MARKER))
  requireValue(
    manifest.version === 1 &&
      manifest.commit === lock.commit &&
      manifest.toolsVersion === lock.version &&
      manifest.lockSha256 === hash(readFileSync(lockPath)),
    'Tool context/lock evidence mismatch'
  )
  verifyInventory(directory, manifest.files, {
    markers: [MARKER],
    safe: safePath,
    messages: {
      unsafe: 'Unsafe or duplicate tool context path',
      duplicate: 'Unsafe or duplicate tool context path',
      notFile: () => 'Changed tool context input',
      changed: () => 'Changed tool context input',
      symlink: 'Tool context rejects symlinks',
      unexpected: () => 'Unexpected tool context input',
    },
  })
  for (const plugin of lock.plugins)
    requireValue(
      json(join(directory, 'plugins', plugin, '.codex-plugin/plugin.json')).version === lock.version,
      'Tool plugin version mismatch'
    )
  return manifest
}

main(import.meta.url, (argv) => {
  const args = options(argv, ['checkout', 'out', 'lock'])
  const proof = prepareTools(resolve(args.checkout), resolve(args.out), resolve(args.lock))
  console.log(
    JSON.stringify({
      output: resolve(args.out),
      commit: proof.commit,
      toolsVersion: proof.toolsVersion,
      lockSha256: proof.lockSha256,
    })
  )
})
