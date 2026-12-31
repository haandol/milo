// Formats the server's code (`bun run server:format`), or with `--check` names what is not formatted. `cargo fmt` alone
// follows `mod` items and so passes over the modules that a test program takes from its directory (`testmods::dir!`).
import { existsSync, readdirSync } from 'node:fs'
import { join } from 'node:path'
import { ROOT, main } from './cloud/common.mjs'
import { runToEnd } from './run-to-end.mjs'

const directories = (parent) =>
  existsSync(parent)
    ? readdirSync(parent, { withFileTypes: true })
        .filter((entry) => entry.isDirectory())
        .map((entry) => join(parent, entry.name))
    : []

/** The arguments with which cargo formats every source of the workspace `server`, whoever declares it. */
export function formatArguments(server, options = []) {
  const sources = directories(join(server, 'crates'))
    .flatMap((crate) => directories(join(crate, 'tests')))
    .flatMap((program) => [
      ...readdirSync(program)
        .filter((file) => file.endsWith('.rs') && file !== 'main.rs')
        .map((file) => join(program, file)),
      ...directories(program)
        .map((module) => join(module, 'mod.rs'))
        .filter(existsSync),
    ])
  return ['fmt', '--all', ...options, ...(sources.length ? ['--', ...sources] : [])]
}

main(import.meta.url, async () => {
  const server = join(ROOT, 'server')
  await runToEnd('cargo', formatArguments(server, process.argv.slice(2)), { cwd: server })
})
