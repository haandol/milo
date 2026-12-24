#!/usr/bin/env node
// Checks the repository's factory definitions (MILO.md and .milo/factory/MILO.md) with the parser Milo's
// observation uses, bundled next to this file, before they leave the machine. It needs no network and no
// credential, and runs on Node.js with its standard library only, so the pre-push hook runs a copy of this
// directory from the clone's git directory.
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
import { TextDecoder } from 'node:util'
import { DEFINITION_PATHS, checkDefinition } from './parser.mjs'

/** @typedef {{ path: string, status: 'absent' | 'valid' | 'invalid', problems: string[], ignored: string[], adjusted: { key: string, value: unknown }[] }} DefinitionCheck */

export const PATHS = /** @type {string[]} */ (Object.keys(DEFINITION_PATHS))
const CHECK_KIND = /^checks\.\d+\.kind$/
const UI_TEST = /^uiTest(\.|$)/
/** The definition Milo reads the UI test key from: the product goal's. */
const PRODUCT_PATH = PATHS.find((path) => DEFINITION_PATHS[path] === 'product')
/** Why a definition holding a secret-shaped value is invalid, as Milo's observation words it. */
export const SECRET_PROBLEM = '정의에 비밀처럼 보이는 값이 있습니다.'

/**
 * Whether text holds what looks like a credential, by the rule Milo's observation applies to a definition: an
 * OpenAI, GitHub or GitLab token prefix (sk-, ghp_, glpat-) or a private key header (BEGIN ... PRIVATE KEY on one
 * line), ASCII letters matched without regard to case.
 * @param {string} text
 */
export function secretShaped(text) {
  const lowered = text.replace(/[A-Z]/g, (letter) => letter.toLowerCase())
  if (lowered.includes('sk-') || lowered.includes('ghp_') || lowered.includes('glpat-')) return true
  return lowered.split(/[\n\r\u2028\u2029]/).some((line) => {
    const begin = line.indexOf('begin')
    return begin >= 0 && line.slice(begin + 'begin'.length).includes('private key')
  })
}

/**
 * The front matter lines of the `uiTest` key, from its line to the next unindented line, without the lines that
 * are whole comments; '' for a file that is no UTF-8 text or has no front matter. A comment at a line's end stays,
 * so it may be refused with the values, and a value written with escapes is not decoded: Milo's observation
 * judges the merged values again.
 * @param {Uint8Array} bytes
 */
export function uiTestText(bytes) {
  let text
  try {
    text = new TextDecoder('utf-8', { fatal: true }).decode(bytes)
  } catch {
    return ''
  }
  const lines = text.split(/\r?\n/)
  if (lines[0] !== '---') return ''
  const block = []
  let inside = false
  for (const line of lines.slice(1)) {
    if (line.startsWith('---')) break
    if (/^\s*#/.test(line)) continue
    if (inside && line.trim() !== '' && !/^\s/.test(line)) inside = false
    if (!inside && /^["']?uiTest["']?\s*:/.test(line)) inside = true
    if (inside) block.push(line)
  }
  return block.join('\n')
}

/**
 * A definition's check by the bundled parser. The bundle predates a check's `kind`, which Milo reads (a value
 * outside Milo's kinds reads as other and Milo's observation names it), so the bundle's report of it as an
 * ignored key is left out. The bundle predates `uiTest` too: its values are checked by Milo's observation after
 * merge, so the key stays reported, and this check refuses secret-shaped values in it before they leave the
 * machine.
 * @param {string} path
 * @param {Uint8Array | null} bytes
 * @returns {DefinitionCheck}
 */
function checked(path, bytes) {
  const check = checkDefinition(path, bytes)
  const result = { ...check, ignored: check.ignored.filter((key) => !CHECK_KIND.test(key)) }
  if (
    path === PRODUCT_PATH &&
    bytes &&
    result.status === 'valid' &&
    result.ignored.some((key) => UI_TEST.test(key)) &&
    secretShaped(uiTestText(bytes))
  )
    return { ...result, status: 'invalid', problems: [SECRET_PROBLEM] }
  return result
}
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
  return PATHS.map((path) => checked(path, git(repo, ['cat-file', 'blob', `${commit}:${path}`])))
}

/**
 * The definitions as the working tree holds them.
 * @param {string} repo
 * @returns {DefinitionCheck[]}
 */
export function checkWorktree(repo) {
  return PATHS.map((path) => {
    const file = join(repo, path)
    return checked(path, existsSync(file) ? readFileSync(file) : null)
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
    for (const key of check.ignored)
      lines.push(
        check.path === PRODUCT_PATH && UI_TEST.test(key)
          ? `Milo: ${at}: key ${key} is checked by Milo after merge (this check looks only for secret-shaped values)`
          : `Milo: ${at}: key ${key} is ignored`
      )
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
        'Milo: push refused. Fix the definition, check it with `node "$(git rev-parse --git-common-dir)/milo/check.mjs" check`, and push again. ' +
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
