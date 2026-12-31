// Programs a check starts: each ends within its time with everything it started, whatever becomes of the check.
import { spawn } from 'node:child_process'
import { basename } from 'node:path'

/** How long one may take, so that a hung test ends the gate, and how long it then has to end by itself. */
const LIMIT = 30 * 60_000
const GRACE = 10_000

const running = new Set()
const stop = (child, signal) => {
  try {
    process.kill(-child.pid, signal)
  } catch (error) {
    if (error.code !== 'ESRCH') throw error
  }
}
/** The signals that end a gate, a closed terminal's among them, and the status it then answers. */
export const ENDINGS = [
  ['SIGHUP', 129],
  ['SIGINT', 130],
  ['SIGTERM', 143],
]
/** Ends every program that still runs, at once: the caller ends next, and a test may ignore a milder signal. */
export const stopAll = () => {
  for (const child of running) stop(child, 'SIGKILL')
}

/**
 * Runs a program to its end and rejects unless it succeeds within `limit` milliseconds. It leads a process group of
 * its own, which is ended as a whole: cargo does not pass a signal on to the tests it runs. What it writes goes to
 * this process's own output, or, part by part, to `read`: its standard output, and with `errors` the other one too.
 */
export function runToEnd(program, args, { limit = LIMIT, grace = GRACE, read, errors = false, ...options }) {
  const name = [basename(program), args.find((argument) => !argument.startsWith('-'))].join(' ').trim()
  return new Promise((done, fail) => {
    const child = spawn(program, args, {
      stdio: ['ignore', read ? 'pipe' : 'inherit', read && errors ? 'pipe' : 'inherit'],
      ...options,
      detached: true,
    })
    running.add(child)
    for (const stream of [child.stdout, child.stderr]) stream?.on('data', read)
    let late = false
    const timers = [
      setTimeout(() => {
        late = true
        stop(child, 'SIGTERM')
      }, limit),
      setTimeout(() => {
        stop(child, 'SIGKILL')
        // One that left the group may still hold them open.
        for (const stream of [child.stdout, child.stderr]) stream?.destroy()
      }, limit + grace),
    ]
    const ended = (error) => {
      running.delete(child)
      // What ignored the milder signal outlasts the program that started it.
      if (late) stop(child, 'SIGKILL')
      timers.forEach(clearTimeout)
      if (error) fail(error)
      else done()
    }
    child.once('error', (error) =>
      ended(new Error(error.code === 'ENOENT' ? `${program} is missing` : error.message))
    )
    // When all it wrote was read, where that is asked for; a process it left behind may hold its output open.
    child.once(read ? 'close' : 'exit', (code) => {
      if (late) ended(new Error(`${name} did not end within ${limit / 60_000} minutes`))
      else ended(code === 0 ? null : new Error(`${name} failed`))
    })
  })
}
