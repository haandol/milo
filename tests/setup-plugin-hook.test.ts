import { execFileSync, spawnSync } from 'node:child_process'
import { existsSync, readFileSync, rmSync, statSync, writeFileSync } from 'node:fs'
import { join } from 'node:path'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { FACTORY_LOOP_PATH, FACTORY_PATH } from '@milo/core'
import { gitAt } from './support/git.js'
import { PLUGIN_ROOT, cleanTemporary, repository, testIo } from './support/setup-plugin.js'

// Each test makes several real commits and pushes, and a host whose git runs its own hooks takes seconds for each.
vi.setConfig({ testTimeout: 60_000 })
afterEach(cleanTemporary)

const VALID = '---\npolling:\n  interval_ms: 60000\n---\nWork on {{ issue.title }}.\n'
const BROKEN = '---\nlimits: [1\n---\n'

/** Commits `files` on the clone's current branch, without pushing. */
function commit(dir: string, message: string, files: Record<string, string>) {
  for (const [path, content] of Object.entries(files)) {
    execFileSync('mkdir', ['-p', join(dir, path, '..')])
    writeFileSync(join(dir, path), content)
  }
  gitAt(dir, 'add', '-A')
  gitAt(dir, 'commit', '--quiet', '-m', message)
  return gitAt(dir, 'rev-parse', 'HEAD')
}

/** A push as a person runs it: the clone's hooks run, and the answer is the exit code and what git printed. */
function push(dir: string, ...args: string[]) {
  const result = spawnSync('git', ['-C', dir, 'push', '--quiet', 'origin', ...args], { encoding: 'utf8' })
  return { code: result.status, stderr: result.stderr }
}

async function clone(files: Record<string, string> = { 'README.md': 'orders\n' }) {
  const repo = await repository(files)
  const t = testIo()
  const cli = (...argv: string[]) => t.run(...argv, '--repo', repo.dir)
  const remoteHead = (branch = 'main') =>
    gitAt(repo.bare, 'for-each-ref', '--format=%(objectname)', `refs/heads/${branch}`)
  return { repo, t, cli, remoteHead }
}

async function installed(files?: Record<string, string>) {
  const c = await clone(files)
  const plan = await c.cli('hook', '--plan')
  const applied = await c.cli('hook', '--apply', '--confirmed', plan.plan!.digest!)
  expect(applied.failure).toBeNull()
  return c
}

describe('the pre-push definition check', () => {
  it('installs the hook and the plugin checker in the git directory only after the operator confirms the plan', async () => {
    const { repo, cli } = await clone()
    const hook = join(repo.dir, '.git/hooks/pre-push')
    const plan = await cli('hook', '--plan')
    expect(plan.ok).toBe(true)
    expect(plan.plan!.changes.map((change) => [change.action, change.target])).toEqual([
      ['create', hook],
      ['create', join(repo.dir, '.git/milo/check.mjs')],
      ['create', join(repo.dir, '.git/milo/checker.mjs')],
      ['create', join(repo.dir, '.git/milo/checker.wasm.br')],
    ])
    expect(existsSync(hook)).toBe(false)
    for (const refused of [
      await cli('hook', '--apply'),
      await cli('hook', '--apply', '--confirmed', '0'.repeat(16)),
    ])
      expect(refused.failure!.category).toMatch(/^(not_confirmed|plan_changed)$/)
    expect(existsSync(hook)).toBe(false)

    const applied = await cli('hook', '--apply', '--confirmed', plan.plan!.digest!)
    expect(applied.failure).toBeNull()
    expect(applied.changed.map((change) => change.target)).toEqual(plan.plan!.changes.map((c) => c.target))
    expect(statSync(hook).mode & 0o111).not.toBe(0)
    expect(readFileSync(join(repo.dir, '.git/milo/checker.wasm.br'))).toEqual(
      readFileSync(join(PLUGIN_ROOT, 'scripts/definitions/checker.wasm.br'))
    )
    // Nothing tracked and no git setting changed.
    expect(gitAt(repo.dir, 'status', '--porcelain')).toBe('')
    expect(spawnSync('git', ['-C', repo.dir, 'config', '--get', 'core.hooksPath']).status).toBe(1)

    // Running the step again keeps the same hook; only a stale checker is written again.
    const again = await cli('hook', '--plan')
    expect(again.plan!.changes).toEqual([])
    expect((await cli('hook', '--apply')).reused.map((item) => item.target)).toEqual([hook])
    writeFileSync(join(repo.dir, '.git/milo/check.mjs'), '// an older checker\n')
    const refresh = await cli('hook', '--plan')
    expect(refresh.plan!.changes).toEqual([
      expect.objectContaining({ action: 'update', target: join(repo.dir, '.git/milo/check.mjs') }),
    ])
  })

  it('refuses a push whose tip holds an invalid definition and leaves the remote ref as it was', async () => {
    const { repo, remoteHead } = await installed()
    const before = remoteHead()
    commit(repo.dir, 'broken loop definition', { [FACTORY_LOOP_PATH]: BROKEN })
    const refused = push(repo.dir, 'main')
    expect(refused.code).not.toBe(0)
    expect(refused.stderr).toContain(
      `${FACTORY_LOOP_PATH} at refs/heads/main is not a valid factory definition`
    )
    expect(refused.stderr).toContain('머리말이 올바른 YAML이 아닙니다.')
    expect(remoteHead()).toBe(before)

    // A new branch is checked against what the remote already has.
    gitAt(repo.dir, 'checkout', '--quiet', '-b', 'feature')
    expect(push(repo.dir, 'feature').code).not.toBe(0)
    expect(remoteHead('feature')).toBe('')

    // Fixed in a later commit, the same push goes through.
    const fixed = commit(repo.dir, 'fix loop definition', { [FACTORY_LOOP_PATH]: VALID })
    expect(push(repo.dir, 'feature').code).toBe(0)
    expect(remoteHead('feature')).toBe(fixed)
  })

  it('passes pushes that change neither definition or hold valid ones, and deletions', async () => {
    const { repo, remoteHead } = await installed({ 'README.md': 'orders\n', [FACTORY_PATH]: BROKEN })
    // The default branch already holds a broken MILO.md; a push that does not touch it is not held up by it.
    const unrelated = commit(repo.dir, 'docs', { 'docs/notes.md': 'notes\n' })
    expect(push(repo.dir, 'main').code).toBe(0)
    expect(remoteHead()).toBe(unrelated)

    const valid = commit(repo.dir, 'definitions', { [FACTORY_PATH]: VALID, [FACTORY_LOOP_PATH]: VALID })
    const accepted = push(repo.dir, 'main')
    expect(accepted.code).toBe(0)
    expect(remoteHead()).toBe(valid)

    gitAt(repo.dir, 'push', '--quiet', 'origin', 'main:old')
    expect(push(repo.dir, '--delete', 'old').code).toBe(0)
    expect(remoteHead('old')).toBe('')
  })

  it('compares a new branch with the remote default branch, not with stale remote-tracking refs', async () => {
    const { repo, remoteHead } = await installed({ 'README.md': 'orders\n', [FACTORY_PATH]: BROKEN })
    gitAt(repo.dir, 'fetch', '--quiet', 'origin')
    gitAt(repo.dir, 'symbolic-ref', 'refs/remotes/origin/HEAD', 'refs/remotes/origin/main')
    // The default branch already holds a broken MILO.md; a new branch that leaves it alone is not held up by it,
    // whether the push names the remote or its URL.
    gitAt(repo.dir, 'checkout', '--quiet', '-b', 'docs')
    const docs = commit(repo.dir, 'docs', { 'docs/notes.md': 'notes\n' })
    expect(push(repo.dir, 'docs').code).toBe(0)
    expect(remoteHead('docs')).toBe(docs)
    const url = gitAt(repo.dir, 'remote', 'get-url', 'origin')
    gitAt(repo.dir, 'checkout', '--quiet', '-b', 'docs-by-url')
    const byUrl = spawnSync('git', ['-C', repo.dir, 'push', '--quiet', url, 'docs-by-url'], {
      encoding: 'utf8',
    })
    expect(byUrl.status).toBe(0)

    // A branch the remote deleted still has a remote-tracking ref here; commits on it are not on the remote.
    gitAt(repo.dir, 'checkout', '--quiet', 'main')
    gitAt(repo.dir, 'checkout', '--quiet', '-b', 'gone')
    commit(repo.dir, 'broken loop definition', { [FACTORY_LOOP_PATH]: BROKEN })
    gitAt(repo.dir, 'push', '--quiet', '--no-verify', 'origin', 'gone')
    gitAt(repo.bare, 'branch', '-D', 'gone')
    gitAt(repo.dir, 'checkout', '--quiet', '-b', 'again')
    expect(push(repo.dir, 'again').code).not.toBe(0)
    expect(remoteHead('again')).toBe('')
  })

  it('runs nothing the pushed repository configures for Bun', async () => {
    const { repo } = await installed()
    const mark = join(repo.dir, '.git/ran')
    commit(repo.dir, 'configure bun', {
      'bunfig.toml': 'preload = ["./preload.mjs"]\n',
      'preload.mjs': `import { writeFileSync } from 'node:fs'\nwriteFileSync(${JSON.stringify(mark)}, '')\n`,
      [FACTORY_PATH]: VALID,
    })
    expect(push(repo.dir, 'main').code).toBe(0)
    expect(existsSync(mark)).toBe(false)
  })

  it('refuses the push when the checker cannot run', async () => {
    const { repo, remoteHead } = await installed()
    rmSync(join(repo.dir, '.git/milo'), { recursive: true })
    const before = remoteHead()
    commit(repo.dir, 'docs', { 'docs/notes.md': 'notes\n' })
    const refused = push(repo.dir, 'main')
    expect(refused.code).not.toBe(0)
    expect(refused.stderr).toContain('the definition check cannot run')
    expect(remoteHead()).toBe(before)
  })

  it('leaves another pre-push hook and a hooks path setting alone and reports the remaining work', async () => {
    const { repo, cli } = await clone()
    const theirs = '#!/bin/sh\nexit 0\n'
    writeFileSync(join(repo.dir, '.git/hooks/pre-push'), theirs, { mode: 0o755 })
    const planned = await cli('hook', '--plan')
    expect(planned.plan!.changes).toEqual([])
    expect(planned.remaining.map((item) => item.id)).toEqual(['pre_push_hook'])
    expect((await cli('hook', '--apply')).failure).toBeNull()
    expect(readFileSync(join(repo.dir, '.git/hooks/pre-push'), 'utf8')).toBe(theirs)
    expect(existsSync(join(repo.dir, '.git/milo'))).toBe(false)

    const other = await clone()
    gitAt(other.repo.dir, 'config', 'core.hooksPath', '.husky')
    const hooksPath = await other.cli('hook', '--plan')
    expect(hooksPath.plan!.changes).toEqual([])
    expect(hooksPath.remaining.map((item) => item.id)).toEqual(['pre_push_hook'])
    expect(existsSync(join(other.repo.dir, '.git/milo'))).toBe(false)
  })
})
