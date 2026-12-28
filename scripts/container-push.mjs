// `bun run git:push <git push arguments>`: runs `git push` in this checkout's Git-only devcontainer (.devcontainer),
// never on the machine itself. The arguments go to `git push` unchanged. Commit on the machine first.
import { spawnSync } from 'node:child_process'
import { statSync } from 'node:fs'
import { join } from 'node:path'

const DEVCONTAINER_CLI = '@devcontainers/cli@0.90.0'

function refuse(message, code = 1) {
  console.error(`container-push: ${message}`)
  process.exit(code)
}
/** Runs a program to its end and returns its output; a failure ends the push. */
function output(program, args, stdio = ['ignore', 'pipe', 'inherit']) {
  const result = spawnSync(program, args, { stdio, encoding: 'utf8' })
  if (result.error) refuse(`${program} could not run: ${result.error.message}`)
  if (result.status !== 0) refuse(`${program} ${args[0]} failed; do not push from the machine instead.`)
  return (result.stdout ?? '').trim()
}

const root = output('git', ['rev-parse', '--show-toplevel'])
// A linked worktree's .git is a file that names a directory outside the mount.
if (!statSync(join(root, '.git')).isDirectory())
  refuse(`run from the primary clone; ${root} is a linked worktree.`, 2)

const running = () =>
  output('docker', ['ps', '--quiet', '--filter', `label=devcontainer.local_folder=${root}`]).split('\n')[0]
let container = running()
if (!container) {
  // Starts the stopped container, or builds it on first use. Its output is progress, not the push's result.
  output('bunx', ['--bun', DEVCONTAINER_CLI, 'up', '--workspace-folder', root], ['ignore', 2, 2])
  container = running()
}
if (!container) refuse(`no devcontainer runs for ${root}; do not push from the machine instead.`)

const mounts = JSON.parse(output('docker', ['inspect', '--format', '{{json .Mounts}}', container]))
const workspace = mounts.find((mount) => mount.Source === root)?.Destination
if (!workspace) refuse(`container ${container} does not mount ${root}.`)

const push = spawnSync(
  'docker',
  ['exec', '--workdir', workspace, container, 'git', 'push', ...process.argv.slice(2)],
  { stdio: 'inherit' }
)
process.exit(push.status ?? 1)
