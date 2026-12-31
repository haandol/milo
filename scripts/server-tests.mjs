// The test programs of the server's workspace, some side by side: `cargo test` starts one only after the other has ended,
// although much of their time is a wait for a test service or a clock.
import { availableParallelism } from 'node:os'
import { basename, dirname } from 'node:path'
import { runToEnd } from './run-to-end.mjs'

/**
 * The test programs among the messages cargo writes with `--message-format json`: each one's executable, the directory
 * of its crate, where cargo would run it, and how `cargo test` selects it.
 */
export function testPrograms(messages) {
  return messages
    .split('\n')
    .filter((line) => line.startsWith('{'))
    .map((line) => JSON.parse(line))
    .filter(({ reason, executable, profile }) => reason === 'compiler-artifact' && executable && profile.test)
    .map(({ executable, manifest_path, package_id, target }) => {
      const directory = dirname(manifest_path)
      const [kind] = target.kind
      const chosen = ['bin', 'test'].includes(kind) ? `--${kind} ${target.name}` : '--lib'
      return { executable, directory, selection: `-p ${packageName(package_id, directory)} ${chosen}` }
    })
}
/** The name in cargo's id of a package, which leaves it out where it is that of the directory: `…/runs#milo-runs@0.1.0`. */
const packageName = (id, directory) => /#([^@]+)@/.exec(id)?.[1] ?? basename(directory)

/**
 * How many programs run at a time, and how many tests of each: together a few more than the processors, since a test
 * waits for the services more than half of its time.
 */
const LANES = 4
const THREADS = Math.max(2, Math.ceil(availableParallelism() / 3))

/**
 * Runs every program, whatever another found, and answers how those that failed are selected. The output of a failed
 * one is written as a whole when it has ended, a line for each of the others.
 */
export async function runTestPrograms(
  programs,
  { env, lanes = LANES, threads = THREADS, log = console.log }
) {
  const waiting = [...programs]
  const failed = []
  const lane = async () => {
    for (let program = waiting.shift(); program; program = waiting.shift()) {
      const { executable, directory, selection } = program
      const written = []
      const started = performance.now()
      const error = await runToEnd(executable, ['--quiet', '--test-threads', String(threads)], {
        cwd: directory,
        env: { ...env, CARGO_MANIFEST_DIR: directory },
        read: (part) => written.push(part),
        errors: true,
      }).then(
        () => undefined,
        (reason) => reason
      )
      const seconds = Math.round((performance.now() - started) / 1000)
      const output = Buffer.concat(written).toString()
      if (error) {
        failed.push(selection)
        log(`${output}\n${selection}: ${error.message}, after ${seconds} s`)
      } else log(`${selection}: ${/(\d+) passed/.exec(output)?.[1] ?? 'no'} tests passed in ${seconds} s`)
    }
  }
  await Promise.all(Array.from({ length: lanes }, lane))
  return failed.sort()
}
