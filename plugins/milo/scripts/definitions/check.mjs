#!/usr/bin/env -S bun --no-env-file --config=/dev/null
// Checks the repository's factory definitions (MILO.md and .milo/factory/MILO.md) with the parser and the rules
// Milo observes them with (checker.mjs), before they leave the machine. It needs no network and no credential,
// and runs on Bun alone, so the pre-push hook runs a copy of this directory from the clone's git directory.
//
//   check.mjs check [--commit <sha>]     the working tree's files, or a commit's; exits 1 on an invalid one
//   check.mjs pre-push <remote> [<url>]  the git pre-push hook: reads the pushed refs on standard input
//
// It judges what the file alone decides. Whether a definition applies at once or becomes a candidate, and the
// problems that depend on the project (workflow compatibility, extensions, its stored secrets), are left to
// Milo's observation of the merged definition.
import { execFileSync } from 'node:child_process'
import { existsSync, readFileSync } from 'node:fs'
import { join } from 'node:path'
import { pathToFileURL } from 'node:url'
import { checkDefinition } from './checker.mjs'

/** @typedef {import('./checker.mjs').DefinitionCheck} DefinitionCheck */

/** The two definition files Milo reads. */
export const PATHS = ['MILO.md', '.milo/factory/MILO.md']
const ZERO = /^0+$/

/**
 * Runs git in `cwd` and answers its output, or null when it fails.
 * @param {string} cwd
 * @param {string[]} args
 * @returns {Buffer | null}
 */
function git(cwd, args) {
  try {
    return execFileSync('git', ['-C', cwd, ...args], { stdio: ['ignore', 'pipe', 'ignore'] })
  } catch {
    return null
  }
}

/**
 * The definitions as one commit holds them.
 * @param {string} repo
 * @param {string} commit
 * @returns {DefinitionCheck[]}
 */
export function checkCommit(repo, commit) {
  if (git(repo, ['rev-parse', '--verify', '--quiet', `${commit}^{commit}`]) === null)
    throw new Error(`${commit} is not a commit of this repository`)
  return PATHS.map((path) => checkDefinition(path, git(repo, ['cat-file', 'blob', `${commit}:${path}`])))
}

/**
 * The definitions as the working tree holds them.
 * @param {string} repo
 * @returns {DefinitionCheck[]}
 */
export function checkWorktree(repo) {
  return PATHS.map((path) => {
    const file = join(repo, path)
    return checkDefinition(path, existsSync(file) ? readFileSync(file) : null)
  })
}

/**
 * The configured remote a push goes to: git names the remote, or gives its URL when the push named a URL.
 * @param {string} repo
 * @param {string} remote
 * @returns {string | null}
 */
function remoteName(repo, remote) {
  const names = (git(repo, ['remote'])?.toString() ?? '').split('\n').filter(Boolean)
  if (names.includes(remote)) return remote
  return (
    names.find((name) => git(repo, ['remote', 'get-url', '--push', name])?.toString().trim() === remote) ??
    null
  )
}

/**
 * A file's blob id at a revision, or null when the revision does not hold it.
 * @param {string} repo
 * @param {string} revision
 * @param {string} path
 */
const blob = (repo, revision, path) =>
  git(repo, ['rev-parse', '--verify', '--quiet', `${revision}:${path}`])
    ?.toString()
    .trim() ?? null

/**
 * The definition paths a pushed ref changes in commits the remote does not have yet. A ref the remote holds at
 * a commit this clone knows is compared with that commit. A new ref, or one at a commit this clone does not
 * know, is compared with the remote's default branch as last fetched, since its other remote-tracking refs may
 * name branches the remote no longer has. A clone that has no such ref compares with every remote-tracking ref
 * of the remote, and a push to a URL no remote has checks every definition the tip holds.
 * @param {string} repo
 * @param {string} remote the remote's name, or its URL when the push names one
 * @param {string} local the pushed commit
 * @param {string} remoteSha the commit the remote ref is at, zeros when it is new
 */
function changedPaths(repo, remote, local, remoteSha) {
  const changedSince = (...excluded) =>
    PATHS.filter((path) => {
      const found = git(repo, ['log', '-1', '--format=%H', local, ...excluded, '--', path])
      return found === null || found.toString().trim() !== ''
    })
  if (!ZERO.test(remoteSha) && git(repo, ['cat-file', '-e', `${remoteSha}^{commit}`]) !== null)
    return changedSince(`^${remoteSha}`)
  const name = remoteName(repo, remote)
  const base = name
    ? git(repo, ['rev-parse', '--verify', '--quiet', `refs/remotes/${name}/HEAD`])
        ?.toString()
        .trim()
    : undefined
  if (base)
    return PATHS.filter((path) => {
      const tip = blob(repo, local, path)
      return tip !== null && tip !== blob(repo, base, path)
    })
  // A clone that never learned the remote's default branch compares with all its remote-tracking refs.
  return name
    ? changedSince('--not', `--remotes=${name}`)
    : PATHS.filter((path) => blob(repo, local, path) !== null)
}

/**
 * The pre-push hook's judgement: each pushed ref that changes a definition, with the checks of its tip. A ref
 * being deleted and a ref that changes neither definition are not checked.
 * @param {string} repo
 * @param {string} remote
 * @param {string} input the hook's standard input: `<local ref> <local sha> <remote ref> <remote sha>` lines
 */
export function prePush(repo, remote, input) {
  /** @type {{ ref: string, commit: string, checks: DefinitionCheck[] }[]} */
  const refs = []
  for (const line of input.split('\n')) {
    const [localRef, local, remoteRef, remoteSha] = line.trim().split(/\s+/)
    if (!localRef || !local || !remoteSha || ZERO.test(local)) continue
    const paths = changedPaths(repo, remote, local, remoteSha)
    if (!paths.length) continue
    const checks = checkCommit(repo, local).filter((check) => paths.includes(check.path))
    refs.push({ ref: remoteRef ?? localRef, commit: local, checks })
  }
  return { refs, ok: refs.every((ref) => ref.checks.every((check) => check.status !== 'invalid')) }
}

/**
 * Lines a person reads: each invalid definition with its problems, and what Milo will ignore or adjust.
 * @param {DefinitionCheck[]} checks
 * @param {string} [where]
 */
export function describe(checks, where = '') {
  const lines = []
  for (const check of checks) {
    const at = where ? `${check.path} at ${where}` : check.path
    if (check.status === 'invalid') {
      lines.push(`Milo: ${at} is not a valid factory definition:`)
      for (const problem of check.problems) lines.push(`  - ${problem}`)
    }
    for (const key of check.ignored) lines.push(`Milo: ${at}: key ${key} is ignored`)
    for (const { key, value } of check.adjusted)
      lines.push(`Milo: ${at}: ${key} is outside Milo's range and is read as ${JSON.stringify(value)}`)
  }
  return lines
}

/**
 * Runs one command and answers its exit code.
 * @param {string[]} argv
 * @param {{ cwd: string, stdin: () => string, out: (line: string) => void, err: (line: string) => void }} io
 */
export function main(argv, io) {
  const [command, ...rest] = argv
  if (command === 'check') {
    const at = rest[0] === '--commit' ? rest[1] : undefined
    if ((rest.length && !at) || rest.length > 2) {
      io.err('usage: check.mjs check [--commit <sha>]')
      return 2
    }
    // The definitions sit at the repository root, wherever in it this runs.
    const root = git(io.cwd, ['rev-parse', '--show-toplevel'])?.toString().trim()
    if (!root) {
      io.err('Milo: run the check inside the repository whose definitions it checks')
      return 2
    }
    let checks
    try {
      checks = at ? checkCommit(root, at) : checkWorktree(root)
    } catch (error) {
      io.err(`Milo: ${error instanceof Error ? error.message : 'the commit cannot be read'}`)
      return 2
    }
    io.out(JSON.stringify({ ok: checks.every((check) => check.status !== 'invalid'), checks }, null, 2))
    return checks.some((check) => check.status === 'invalid') ? 1 : 0
  }
  if (command === 'pre-push' && rest[0]) {
    const result = prePush(io.cwd, rest[0], io.stdin())
    for (const ref of result.refs) for (const line of describe(ref.checks, ref.ref)) io.err(line)
    if (!result.ok)
      io.err(
        'Milo: push refused. Fix the definition, check it with `"$(git rev-parse --git-common-dir)/milo/check.mjs" check`, and push again. ' +
          '`git push --no-verify` skips this check; Milo then keeps the last valid settings when it reads the merged file.'
      )
    return result.ok ? 0 : 1
  }
  io.err('usage: check.mjs check [--commit <sha>] | check.mjs pre-push <remote> [<url>]')
  return 2
}

if (import.meta.url === pathToFileURL(process.argv[1] ?? '').href)
  process.exitCode = main(process.argv.slice(2), {
    cwd: process.cwd(),
    stdin: () => readFileSync(0, 'utf8'),
    out: (line) => process.stdout.write(line + '\n'),
    err: (line) => process.stderr.write(line + '\n'),
  })
