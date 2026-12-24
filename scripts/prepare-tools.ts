import { access, mkdir, mkdtemp, readFile, rename, rm } from 'node:fs/promises'
import { join, resolve } from 'node:path'
import { spawn } from 'node:child_process'
import assert from 'node:assert/strict'
import { toolsCheckout, toolsLock } from './tools-lock.mjs'

const lock = toolsLock() as {
  repository: string
  version: string
  tag: string
  commit: string
  plugins: string[]
}
const base = resolve('.milo/tools')
await mkdir(base, { recursive: true, mode: 0o700 })
const target = toolsCheckout()
async function git(args: string[], cwd?: string) {
  return new Promise<string>((resolve, reject) => {
    const child = spawn('git', args, {
      cwd,
      stdio: ['ignore', 'pipe', 'pipe'],
      env: {
        PATH: process.env.PATH,
        GIT_CONFIG_GLOBAL: '/dev/null',
        GIT_CONFIG_NOSYSTEM: '1',
        GIT_TERMINAL_PROMPT: '0',
      },
    })
    let output = ''
    child.stdout.on('data', (part) => {
      output += String(part)
    })
    child.stderr.on('data', () => {})
    child.on('error', reject)
    child.on('close', (code) =>
      code === 0 ? resolve(output.trim()) : reject(new Error('Unable to prepare the pinned tool repository.'))
    )
  })
}
let present = false
try {
  await access(target)
  present = true
} catch {
  /* Prepare an absent dependency in an exclusively owned directory. */
}
if (!present) {
  const temporary = await mkdtemp(join(base, 'preparing-'))
  try {
    const checkout = join(temporary, 'checkout')
    await git(['clone', '--depth', '1', '--branch', lock.tag, '--', lock.repository, checkout])
    assert.equal(
      await git(['rev-parse', 'HEAD'], checkout),
      lock.commit,
      'Tool tag no longer matches the pinned commit.'
    )
    await rename(checkout, target)
  } finally {
    await rm(temporary, { recursive: true, force: true })
  }
}
assert.equal(
  await git(['rev-parse', 'HEAD'], target),
  lock.commit,
  'Existing tools do not match the lock; preserve them and select a clean cache path.'
)
assert.equal(await git(['status', '--porcelain'], target), '', 'Pinned tool files have local modifications.')
for (const name of lock.plugins) {
  const root = join(target, 'plugins', name)
  const manifest = JSON.parse(await readFile(join(root, '.codex-plugin/plugin.json'), 'utf8')) as {
    name: string
    version: string
  }
  assert.equal(manifest.name, name)
  assert.equal(manifest.version, lock.version)
  process.stdout.write(`${name} ${manifest.version}: ${root}\n`)
}
process.stdout.write('Pinned tool preparation complete. Run pnpm run setup to create local configuration.\n')
