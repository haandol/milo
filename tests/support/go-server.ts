import { execFileSync, type ChildProcess } from 'node:child_process'
import { mkdtempSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { basename, join } from 'node:path'

const server = join(import.meta.dirname, '../../server')
const built = new Map<string, string>()

/** Builds a package of the Go server outside the repository: its executable, and the removal of the build. */
export function goBuild(pkg: string): { binary: string; remove(): void } {
  const directory = mkdtempSync(join(tmpdir(), `milo-${basename(pkg)}-`))
  const binary = join(directory, basename(pkg))
  try {
    execFileSync('go', ['build', '-o', binary, pkg], { cwd: server, stdio: ['ignore', 'inherit', 'inherit'] })
  } catch (error) {
    rmSync(directory, { recursive: true, force: true })
    throw error
  }
  return { binary, remove: () => rmSync(directory, { recursive: true, force: true }) }
}

/** The bound on building a Go test executable in a hook: a cold build of the fixture server takes about 22 s on 8 idle cores. */
export const GO_BUILD_TIMEOUT_MS = 120_000

/** A package of the Go server built once per test process, removed when the process exits. */
export function goBinary(pkg: string): string {
  const known = built.get(pkg)
  if (known) return known
  const { binary, remove } = goBuild(pkg)
  process.once('exit', remove)
  built.set(pkg, binary)
  return binary
}

/** Waits until the fixture server `child` started at `url` answers its health check. */
export async function healthy(url: string, child: ChildProcess, timeoutMs = 60_000) {
  const deadline = Date.now() + timeoutMs
  for (;;) {
    if (child.exitCode !== null) throw new Error('The Go fixture server exited before it was ready.')
    try {
      if ((await fetch(url + '/health')).ok) return
    } catch {
      // Not listening yet.
    }
    if (Date.now() > deadline) throw new Error('The Go fixture server did not become ready.')
    await new Promise((resolve) => setTimeout(resolve, 100))
  }
}
