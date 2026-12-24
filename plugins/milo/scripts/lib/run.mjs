// One subcommand run: what it changed, reused and left to people, its plan of external changes and the
// session journal that lets a later step refuse to run after an earlier one failed. The journal holds no
// secret: only actions, resource names, remaining work and failure categories.
import { appendFileSync, existsSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs'
import { join } from 'node:path'
import { SetupError, sha256 } from './io.mjs'

/**
 * Refusals that changed nothing and stopped nothing: an apply without or with a stale confirmation, a malformed
 * command, and a step that declined to run after an earlier failure. They do not stop later steps.
 */
export const REFUSALS = new Set(['not_confirmed', 'plan_changed', 'invalid_input', 'earlier_step_failed'])

/** A plan's identity: the confirmed digest an apply must present, so it changes only what was shown. */
export function planDigest(step, changes) {
  return sha256(JSON.stringify([step, changes])).slice(0, 16)
}

/** The directory of one repository's setup sessions. */
export function stateDirectory(io, key, explicit) {
  if (explicit) return explicit
  const base = io.env.XDG_STATE_HOME || join(io.home, '.local', 'state')
  return join(base, 'milo-setup', key)
}

/** The session journal of one repository. */
export class Journal {
  constructor(directory, io) {
    this.directory = directory
    this.io = io
  }
  ensure() {
    mkdirSync(this.directory, { recursive: true, mode: 0o700 })
  }
  get sessionPath() {
    return join(this.directory, 'session.json')
  }
  get journalPath() {
    return join(this.directory, 'journal.jsonl')
  }
  /** The current session, or null before the first preflight. */
  session() {
    if (!existsSync(this.sessionPath)) return null
    try {
      return JSON.parse(readFileSync(this.sessionPath, 'utf8'))
    } catch {
      return null
    }
  }
  /** A new session: a preflight starts one, and earlier failures stop counting. */
  start() {
    this.ensure()
    const session = { id: this.io.uuid(), startedAt: new Date(this.io.now()).toISOString() }
    writeFileSync(this.sessionPath, JSON.stringify(session) + '\n', { mode: 0o600 })
    return session
  }
  current() {
    return this.session() ?? this.start()
  }
  record(entry) {
    this.ensure()
    const session = this.current()
    appendFileSync(this.journalPath, JSON.stringify({ session: session.id, ...entry }) + '\n', {
      mode: 0o600,
    })
  }
  /**
   * The current session's entries, oldest first.
   * @returns {any[]}
   */
  entries() {
    const session = this.session()
    if (!session || !existsSync(this.journalPath)) return []
    return readFileSync(this.journalPath, 'utf8')
      .split('\n')
      .filter(Boolean)
      .map((line) => {
        try {
          return JSON.parse(line)
        } catch {
          return null
        }
      })
      .filter((entry) => entry && entry.session === session.id)
  }
  /**
   * The first failure the current session recorded, or null.
   * @returns {any}
   */
  failure() {
    return this.entries().find((entry) => entry.failure && !REFUSALS.has(entry.failure.category)) ?? null
  }
}

/** What one subcommand did, as it reports it. */
export class Run {
  /**
   * @param {string} step
   * @param {{ io: any, options: any, aws: any, git: any }} context
   */
  constructor(step, { io, options, aws, git }) {
    this.step = step
    this.io = io
    this.options = options
    this.aws = aws
    this.git = git
    /** @type {{ action: string, target: string, detail?: string }[]} */
    this.changed = []
    /** @type {{ target: string, detail?: string }[]} */
    this.reused = []
    /** @type {{ id: string, text: string }[]} */
    this.remaining = []
    /** @type {Record<string, unknown>} */
    this.result = {}
    /** @type {{ changes: { action: string, target: string, detail?: string }[], digest: string | null, blocked?: { category: string, message: string } } | null} */
    this.plan = null
    /** @type {Journal | null} */
    this.journal = null
  }
  get mode() {
    return this.options.apply ? 'apply' : this.options.plan ? 'plan' : 'read'
  }
  change(action, target, detail) {
    this.changed.push(detail ? { action, target, detail } : { action, target })
  }
  reuse(target, detail) {
    this.reused.push(detail ? { target, detail } : { target })
  }
  remain(id, text) {
    if (!this.remaining.some((item) => item.id === id)) this.remaining.push({ id, text })
  }
  /**
   * Record the external changes this step would make. A blocked plan has no digest, so it cannot be applied.
   * @param {{ action: string, target: string, detail?: string }[]} changes
   * @param {{ category: string, message: string } | null} [blocked]
   */
  planned(changes, blocked = null) {
    this.plan = {
      changes,
      digest: blocked ? null : planDigest(this.step, changes),
      ...(blocked ? { blocked } : {}),
    }
    return this.plan
  }
  /**
   * Apply only the plan the operator confirmed: the recomputed plan must have the confirmed digest. Answers
   * whether to go on; in plan mode it answers false after recording the plan.
   * @param {{ action: string, target: string, detail?: string }[]} changes
   * @param {{ category: string, message: string } | null} [blocked]
   */
  confirm(changes, blocked = null) {
    const plan = this.planned(changes, blocked)
    if (!this.options.apply) return false
    if (blocked) throw new SetupError(blocked.category, blocked.message)
    // A plan without external changes has nothing to confirm.
    if (!changes.length) return true
    if (!this.options.confirmed)
      throw new SetupError(
        'not_confirmed',
        'apply needs --confirmed <digest> of the plan the operator confirmed'
      )
    if (this.options.confirmed !== plan.digest)
      throw new SetupError(
        'plan_changed',
        'the plan differs from the one the operator confirmed; nothing was changed, plan and confirm again'
      )
    return true
  }
  /** An apply refuses to run once an earlier step of the same session failed. */
  guard() {
    if (!this.journal || this.mode !== 'apply') return
    const earlier = this.journal.failure()
    if (earlier)
      throw new SetupError(
        'earlier_step_failed',
        `an earlier step (${earlier.step}) failed in this session; start again with preflight`,
        { step: earlier.step, category: earlier.failure.category }
      )
  }
  /**
   * The JSON this subcommand prints.
   * @param {{ category: string, message: string, details?: Record<string, unknown> } | null} [failure]
   */
  output(failure = null) {
    return {
      step: this.step,
      mode: this.mode,
      ok: failure === null,
      ...(this.plan ? { plan: this.plan } : {}),
      changed: this.changed,
      reused: this.reused,
      remaining: this.remaining,
      failure,
      result: this.result,
    }
  }
}
