import assert from 'node:assert/strict'
import { spawnSync } from 'node:child_process'
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, symlinkSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { afterEach, test } from 'vitest'
import { takeTarget } from './checks-target.mjs'

const ROOT = fileURLToPath(new URL('..', import.meta.url))
const directories = []
afterEach(() => {
  for (const directory of directories.splice(0)) rmSync(directory, { recursive: true, force: true })
})
function temporary() {
  const directory = mkdtempSync(join(tmpdir(), 'milo-target-test-'))
  directories.push(directory)
  return directory
}

test('what cargo compiled is kept until a library, a profile or the compiler changes', () => {
  const server = temporary()
  const kept = join(temporary(), 'target')
  const names = ['Cargo.lock', 'Cargo.toml', 'rust-toolchain.toml']
  for (const name of names) writeFileSync(join(server, name), name)
  const compiled = join(kept, 'debug/build/serde')
  const compile = () => mkdirSync(compiled, { recursive: true })
  takeTarget(server, kept)
  compile()
  takeTarget(server, kept)
  assert.ok(existsSync(compiled))
  for (const name of names) {
    writeFileSync(join(server, name), `another ${name}`)
    takeTarget(server, kept)
    assert.equal(existsSync(compiled), false, name)
    compile()
    takeTarget(server, kept)
    assert.ok(existsSync(compiled), name)
  }
})

test('a run that does not hold the kept directory changes nothing in its own', () => {
  const own = temporary()
  writeFileSync(join(own, 'compiled'), '')
  const step = (name, target) =>
    spawnSync('bun', [join(ROOT, 'scripts/checks-target.mjs'), name], {
      encoding: 'utf8',
      env: { PATH: process.env.PATH, CARGO_TARGET_DIR: target },
    })
  const [taken, left] = ['take', 'leave'].map((name) => step(name, own))
  assert.deepEqual([taken.status, left.status], [0, 0])
  // Which it says once: the kept directory may be held by a container that was left behind.
  assert.match(taken.stdout, /Another check container holds/)
  assert.equal(left.stdout, '')
  assert.ok(existsSync(join(own, 'compiled')))
  assert.equal(existsSync(join(own, 'key')), false)
  // The one that holds it has a link to it.
  const link = join(temporary(), 'target')
  symlinkSync(own, link)
  assert.equal(step('take', link).stdout, '')
  assert.equal(existsSync(join(own, 'compiled')), false)
  assert.match(readFileSync(join(own, 'key'), 'utf8'), /^[0-9a-f]{64}$/)
  assert.equal(step('other', own).status, 1)
})
