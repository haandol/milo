import assert from 'node:assert/strict'
import { spawnSync } from 'node:child_process'
import {
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  realpathSync,
  rmSync,
  writeFileSync,
} from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { onTestFinished, test } from 'vitest'

const SCRIPT = fileURLToPath(new URL('container-push.mjs', import.meta.url))
// Stands in for git, docker and bunx: it records its arguments, and `docker ps` finds the container only when it
// runs already or `bunx` started it.
const STAND_IN = `#!/bin/sh
name=$(basename "$0")
{ printf '%s\\t' "$name" "$@"; echo; } >> "$STATE/calls"
case "$name $1" in
  "git rev-parse") echo "$CHECKOUT" ;;
  "bunx "*) [ -z "$START_FAILS" ] || exit 1; touch "$STATE/running" ;;
  "docker ps") if [ -e "$STATE/running" ]; then echo c0ffee; fi ;;
  "docker inspect") echo "$MOUNTS" ;;
  "docker exec") exit "\${PUSH_STATUS:-0}" ;;
esac
`

function push(args, { running = true, worktree = false, mounted = true, environment = {} } = {}) {
  const state = realpathSync(mkdtempSync(join(tmpdir(), 'milo-container-push-')))
  onTestFinished(() => rmSync(state, { recursive: true, force: true }))
  const checkout = join(state, 'milo')
  mkdirSync(checkout)
  if (worktree) writeFileSync(join(checkout, '.git'), 'gitdir: /elsewhere/.git/worktrees/x\n')
  else mkdirSync(join(checkout, '.git'))
  mkdirSync(join(state, 'bin'))
  for (const name of ['git', 'docker', 'bunx'])
    writeFileSync(join(state, 'bin', name), STAND_IN, { mode: 0o755 })
  if (running) writeFileSync(join(state, 'running'), '')
  const mounts = [
    { Source: '/home/someone/.ssh', Destination: '/root/.ssh' },
    ...(mounted ? [{ Source: checkout, Destination: '/workspaces/milo' }] : []),
  ]
  const result = spawnSync(process.execPath, [SCRIPT, ...args], {
    encoding: 'utf8',
    env: {
      ...process.env,
      PATH: `${join(state, 'bin')}:${process.env.PATH}`,
      STATE: state,
      CHECKOUT: checkout,
      MOUNTS: JSON.stringify(mounts),
      ...environment,
    },
  })
  const log = join(state, 'calls')
  const calls = existsSync(log)
    ? readFileSync(log, 'utf8')
        .split('\n')
        .slice(0, -1)
        .map((line) => line.split('\t').slice(0, -1))
    : []
  return { ...result, calls, checkout }
}
const pushes = (calls) => calls.filter(([program, verb]) => program === 'docker' && verb === 'exec')
const inContainer = (...args) => [
  ['docker', 'exec', '--workdir', '/workspaces/milo', 'c0ffee', 'git', 'push', ...args],
]

test('the arguments reach git push in the running container of this checkout', () => {
  const { status, stderr, calls, checkout } = push(['origin', 'main', '--follow-tags'])
  assert.equal(status, 0, stderr)
  assert.ok(calls.some((call) => call.includes(`label=devcontainer.local_folder=${checkout}`)))
  assert.ok(!calls.some(([program]) => program === 'bunx'))
  assert.deepEqual(pushes(calls), inContainer('origin', 'main', '--follow-tags'))
})

test('a container that does not run is started before the push', () => {
  const { status, stderr, calls, checkout } = push(['origin', 'main'], { running: false })
  assert.equal(status, 0, stderr)
  const [start] = calls.filter(([program]) => program === 'bunx')
  assert.match(start[2], /^@devcontainers\/cli@\d+\.\d+\.\d+$/)
  assert.deepEqual(start.slice(3), ['up', '--workspace-folder', checkout])
  assert.deepEqual(pushes(calls), inContainer('origin', 'main'))
})

test('a rejected push keeps its exit status', () => {
  assert.equal(push(['origin', 'main'], { environment: { PUSH_STATUS: '7' } }).status, 7)
})

test.each([
  ['a linked worktree', { worktree: true }],
  ['a container without this checkout', { mounted: false }],
  ['a container that does not start', { running: false, environment: { START_FAILS: '1' } }],
])('%s pushes nothing, from the machine neither', (_, options) => {
  const { status, calls } = push(['origin', 'main'], options)
  assert.notEqual(status, 0)
  assert.deepEqual(pushes(calls), [])
  assert.ok(!calls.some(([program, verb]) => program === 'git' && verb === 'push'))
})
