// The pinned adr-writer and ontology-writer release (tools.lock.json, the one place its version is written) and
// the checkout `bun run tools:prepare` makes of it.
import { readFileSync } from 'node:fs'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'

const ROOT = fileURLToPath(new URL('..', import.meta.url))

/** tools.lock.json of the repository at `root`. */
export function toolsLock(root = ROOT) {
  return JSON.parse(readFileSync(join(root, 'tools.lock.json'), 'utf8'))
}

/** The checkout of the locked tools under the repository's `.milo/tools`. */
export function toolsCheckout(root = ROOT) {
  return join(root, '.milo/tools', `alps-writer-${toolsLock(root).version}`)
}
