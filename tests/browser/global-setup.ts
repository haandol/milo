import { goBuild } from '../support/go-server.js'

/**
 * Builds the Go browser fixture server (server/internal/api/browserfixture) once for the run, outside the
 * repository; every worker starts its own from it (see test.ts). The answer removes the build.
 */
export default function globalSetup() {
  const { binary, remove } = goBuild('./internal/api/browserfixture')
  process.env.MILO_BROWSER_FIXTURE = binary
  return remove
}
