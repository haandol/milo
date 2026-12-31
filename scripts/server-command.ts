// Builds the server's commands (the binaries of `server/crates`) and runs them with the repository's settings, as
// the local services read them: `.env`, with the process's own environment winning.
import { execFileSync, spawnSync } from 'node:child_process'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { development, renewTimes, requireToolchain, targetDirectory } from './cloud/build-server.mjs'
import { settings } from './settings.mjs'

const root = fileURLToPath(new URL('..', import.meta.url))
/** Where the commands run, and the workspace they are built from. */
export const server = join(root, 'server')

/** The repository's settings as the local services read them; the process's own environment wins. */
export function localEnvironment(): NodeJS.ProcessEnv {
  return { ...settings(root), ...process.env }
}

/** Builds the commands `names` for this machine and answers each one's executable, in their order. */
export function buildServerCommands(names: string[]): string[] {
  requireToolchain(server)
  const target = targetDirectory(server)
  renewTimes(server, target)
  // The settings of the services and the machine's credentials stay out of the build, which runs code of the crates.
  const { platform, env } = development(server, target)
  // Of the whole workspace only these are built, but with the features it gives the libraries: the tests' build has
  // compiled them, and a selection of the commands' packages would compile most of them once more.
  const chosen = ['--workspace', ...platform, ...names.flatMap((name) => ['--bin', name])]
  const answers = execFileSync(
    'cargo',
    ['build', '--locked', '--message-format', 'json-render-diagnostics', ...chosen],
    {
      cwd: server,
      env,
      encoding: 'utf8',
      stdio: ['ignore', 'pipe', 'inherit'],
      maxBuffer: 256 * 1024 * 1024,
    }
  )
  type Answer = { target?: { name: string }; executable?: string | null }
  const executables = new Map(
    answers
      .split('\n')
      .filter(Boolean)
      .map((line) => JSON.parse(line) as Answer)
      .flatMap(({ target, executable }) => (target && executable ? [[target.name, executable] as const] : []))
  )
  return names.map((name) => {
    const path = executables.get(name)
    if (!path) throw new Error(`cargo built no executable ${name}`)
    return path
  })
}

/** Runs the command `name` with `args` and answers its exit status. */
export function runServerCommand(name: string, args: readonly string[] = []): number {
  try {
    const [executable] = buildServerCommands([name]) as [string]
    const result = spawnSync(executable, args, { cwd: server, stdio: 'inherit', env: localEnvironment() })
    if (result.error) throw result.error
    return result.status ?? 1
  } catch (error) {
    // cargo has said on its own why a build failed.
    process.stderr.write(`The server's command ${name} did not run: ${(error as Error).message}\n`)
    return 1
  }
}
