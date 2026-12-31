// The cargo-deny the server's gate judges the crates with: the release the repository pins, from PATH or, on macOS,
// from its published archive.
import { createHash } from 'node:crypto'
import { execFileSync } from 'node:child_process'
import { existsSync, mkdirSync, mkdtempSync, renameSync, rmSync, writeFileSync } from 'node:fs'
import { join } from 'node:path'
import { CHECK_TOOLCHAINS, DENY_MACOS } from '../packages/infra/src/toolchains.ts'
import { ROOT, requireValue } from './cloud/common.mjs'

export const DENY_VERSION = CHECK_TOOLCHAINS.deny.version

/** The version `program` answers, or null when it is missing. */
export function denyVersion(program = 'cargo-deny') {
  try {
    const answer = execFileSync(program, ['--version'], {
      encoding: 'utf8',
      stdio: ['ignore', 'pipe', 'ignore'],
    })
    return answer.trim().split(' ')[1] ?? null
  } catch {
    return null
  }
}

/**
 * The program: cargo-deny of PATH at the pinned version, or on an ARM64 Mac the one under `directory`, which is
 * downloaded once and unpacked only when the archive has the pinned digest.
 */
export async function cargoDeny({
  directory = join(ROOT, '.milo/tools'),
  archive = DENY_MACOS,
  platform = `${process.platform}-${process.arch}`,
} = {}) {
  if (denyVersion() === DENY_VERSION) return 'cargo-deny'
  requireValue(
    platform === 'darwin-arm64',
    `cargo-deny ${DENY_VERSION} (packages/infra/src/toolchains.ts) is missing on PATH`
  )
  const target = join(directory, `cargo-deny-${DENY_VERSION}`)
  const program = join(target, 'cargo-deny')
  if (existsSync(program)) return program
  const response = await fetch(archive.url, { signal: AbortSignal.timeout(120_000) })
  requireValue(response.ok, `${archive.url} answered ${response.status}`)
  const bytes = Buffer.from(await response.arrayBuffer())
  requireValue(
    createHash('sha256').update(bytes).digest('hex') === archive.sha256,
    `${archive.url} is not the pinned archive`
  )
  mkdirSync(directory, { recursive: true, mode: 0o700 })
  const work = mkdtempSync(join(directory, 'preparing-'))
  try {
    writeFileSync(join(work, 'archive'), bytes)
    mkdirSync(join(work, 'unpacked'))
    execFileSync('tar', [
      ...['-xf', join(work, 'archive'), '-C', join(work, 'unpacked')],
      ...['--strip-components', String(CHECK_TOOLCHAINS.deny.strip), '--no-same-owner'],
    ])
    renameSync(join(work, 'unpacked'), target)
  } finally {
    rmSync(work, { recursive: true, force: true })
  }
  return program
}
