import { constants, copyFileSync, mkdtempSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { afterAll } from 'vitest'
import { buildServerCommands } from '../../scripts/server-command.js'

/**
 * The bound on building a command of the server in a hook. With nothing compiled yet the fixture server alone takes
 * some minutes, and cargo lets a test file wait while another one builds.
 */
export const SERVER_BUILD_TIMEOUT_MS = 1_200_000

const built = new Map<string, string>()
let directory: string | undefined

afterAll(() => {
  if (directory) rmSync(directory, { recursive: true, force: true })
})

/**
 * A command of the server (a name of `PACKAGES` in scripts/cloud/build-server.mjs) as the working tree has it, built
 * once per test file. It is the file's own copy, since a later build replaces cargo's, and is removed after its tests.
 */
export function serverBinary(name: string): string {
  const known = built.get(name)
  if (known) return known
  const [executable] = buildServerCommands([name]) as [string]
  directory ??= mkdtempSync(join(tmpdir(), 'milo-server-'))
  const binary = join(directory, name)
  copyFileSync(executable, binary, constants.COPYFILE_FICLONE)
  built.set(name, binary)
  return binary
}
