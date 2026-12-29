// Which packages' tests `go test` may answer from its cache. The cache knows a test by its code, the variables it
// reads and the files it opens inside server/; what a test takes from anywhere else can change unseen.
import { readFileSync, readdirSync } from 'node:fs'
import { dirname, join } from 'node:path'

/** What a test file that depends on something the cache does not know says. */
const OUTSIDE = [
  // A program it runs, itself or as a Git remote.
  /"os\/exec"/,
  /\/connectors\/internal\/gittest"/,
  // The repository's files outside server/.
  /\bapitest\.Root\(\)/,
  // The object store it writes to.
  /\bMILO_TEST_OBJECT_ENDPOINT\b/,
]
/** The runtime's packages, whose code runs the machine's own programs. */
const RUNTIME = /^internal\/runtime(\/|$)/

/** The packages of the module at `server`, by directory, whose tests run every time. */
export function alwaysRun(server) {
  const packages = new Set()
  for (const file of readdirSync(server, { recursive: true })) {
    if (!file.endsWith('_test.go')) continue
    const text = readFileSync(join(server, file), 'utf8')
    if (RUNTIME.test(dirname(file)) || OUTSIDE.some((sign) => sign.test(text))) packages.add(dirname(file))
  }
  return [...packages].sort()
}
