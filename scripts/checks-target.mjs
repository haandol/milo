// What cargo compiled of the libraries from outside, kept in the check container's cache volume between runs
// (config/checks-hold.sh): `take` before the first check, `leave` after the last. cargo knows such a library by its
// version, its features and the compiler, never by a time, so what is kept is what it would compile again. The crates
// of the workspace compile anew in every run, since the times of a new copy say nothing about them (`renewTimes` in
// scripts/cloud/build-server.mjs), and go when it ends.
//   bun scripts/checks-target.mjs take|leave
import { existsSync, lstatSync, mkdirSync, readFileSync, readdirSync, rmSync, writeFileSync } from 'node:fs'
import { join } from 'node:path'
import { TARGET, cargoEnvironment, targetDirectory } from './cloud/build-server.mjs'
import { ROOT, hash, main, requireValue, run } from './cloud/common.mjs'

/** What decides the libraries' output: with another of these nothing kept is of use, and it only takes space. */
const INPUTS = ['Cargo.lock', 'Cargo.toml', 'rust-toolchain.toml']
/** The profiles and platforms the checks build for; `null` is the container's own. */
const BUILDS = [
  ['dev', null],
  ['dev', TARGET],
  ['release', null],
  ['release', TARGET],
  ['checker', null],
  ['checker', 'wasm32-unknown-unknown'],
]

/** Whether this run holds the kept directory: `config/checks-hold.sh` made CARGO_TARGET_DIR a link to it. */
const holds = (directory) => lstatSync(directory, { throwIfNoEntry: false })?.isSymbolicLink() ?? false

/** Empties the kept `directory` unless it was filled for the workspace `server` as it is. */
export function takeTarget(server, directory) {
  const key = hash(INPUTS.map((name) => hash(readFileSync(join(server, name)))).join('\n'))
  const marker = join(directory, 'key')
  if (existsSync(marker) && readFileSync(marker, 'utf8') === key) return
  mkdirSync(directory, { recursive: true })
  for (const name of readdirSync(directory)) rmSync(join(directory, name), { recursive: true, force: true })
  writeFileSync(marker, key)
}

/** Removes what the workspace's own crates compiled to, which is most of it. */
function leaveTarget(server) {
  for (const [profile, target] of BUILDS)
    run(
      'cargo',
      ['clean', '--quiet', '--workspace', '--profile', profile, ...(target ? ['--target', target] : [])],
      { cwd: server, env: { ...cargoEnvironment(), CARGO_TARGET_DIR: targetDirectory(server) } }
    )
}

main(import.meta.url, ([step]) => {
  requireValue(['take', 'leave'].includes(step), 'Use bun scripts/checks-target.mjs take|leave.')
  const server = join(ROOT, 'server')
  const directory = process.env.CARGO_TARGET_DIR
  if (!directory) return
  if (!holds(directory)) {
    if (step === 'take')
      console.log(
        'Another check container holds what earlier runs compiled, so this run compiles everything and keeps nothing. `docker ps --filter name=milo-checks` names it, if no other run is in progress.'
      )
    return
  }
  if (step === 'take') takeTarget(server, directory)
  else leaveTarget(server)
})
