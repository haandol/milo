// Runs one of the Go server's commands (`server/cmd/<name>`) with the repository's settings, as the local
// services read them: `.env`, with the process's own environment winning.
import { spawnSync } from 'node:child_process'
import { fileURLToPath } from 'node:url'
import { settings } from './settings.mjs'

export const root = fileURLToPath(new URL('..', import.meta.url))

/** The repository's settings as the local services read them; the process's own environment wins. */
export function localEnvironment(): NodeJS.ProcessEnv {
  return { ...settings(root), ...process.env }
}

/** Runs `go run ./cmd/<name> <args>` in `server/` and answers its exit status. */
export function runGoCommand(name: string, args: readonly string[] = []): number {
  const result = spawnSync('go', ['run', `./cmd/${name}`, ...args], {
    cwd: `${root}server`,
    stdio: 'inherit',
    env: localEnvironment(),
  })
  if (result.error)
    process.stderr.write(`Go (the release server/go.mod names) is required to run server/cmd/${name}.\n`)
  return result.status ?? 1
}
