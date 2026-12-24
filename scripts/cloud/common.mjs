import { createHash } from 'node:crypto'
import { execFileSync } from 'node:child_process'
import { copyFileSync, existsSync, lstatSync, mkdirSync, readFileSync, readdirSync } from 'node:fs'
import { dirname, join, relative, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'

export const ROOT = fileURLToPath(new URL('../../', import.meta.url))
export const COMMIT = /^[a-f0-9]{40}$/
export const DIGEST = /^sha256:[a-f0-9]{64}$/
/** An AWS Region name, such as ap-northeast-1. */
export const REGION_NAME = /^[a-z]{2}(?:-[a-z]+)+-\d$/
/** Deletion policies that keep a data resource; a fixed-name one may go when the create that made it rolls back. */
export const RETAINED_ON_DELETE = new Set(['Retain', 'RetainExceptOnCreate'])
/**
 * The images a release builds, by component, with the Dockerfile each is built from: `worker` is the control
 * image, the Go dispatcher pass and conductor step with git on the Lambda OS-only runtime; `runtime` is the Code
 * Runtime's.
 */
export const DOCKERFILES = {
  worker: 'server/Control.Dockerfile',
  runtime: 'packages/runner/AgentCore.Dockerfile',
}
export const IMAGES = Object.keys(DOCKERFILES)
export const hash = (value) => createHash('sha256').update(value).digest('hex')
export const json = (path) => JSON.parse(readFileSync(path, 'utf8'))

export function requireValue(condition, message) {
  if (!condition) throw new Error(message)
}

/** Run local tools without a shell. AWS commands are printable evidence instructions, never executable here. */
export function run(program, args, options = {}) {
  requireValue(program !== 'aws', 'AWS execution is intentionally unavailable in cloud build scripts')
  return execFileSync(program, args, { encoding: 'utf8', timeout: 120_000, ...options })
}

export function newDirectory(path) {
  const absolute = resolve(path)
  requireValue(!existsSync(absolute), `Output already exists: ${absolute}`)
  mkdirSync(absolute, { recursive: true })
  return absolute
}

/**
 * Copy the listed regular files of `source` into the new directory `output` and list each file's digest, and
 * its size with `sizes`. A listed path that is not a regular file is rejected with `notFile(path)`.
 */
export function exportInventory(source, output, paths, { sizes = false, notFile }) {
  const destination = newDirectory(output)
  const files = paths.map((path) => {
    const from = join(source, path)
    requireValue(lstatSync(from).isFile(), notFile(path))
    const bytes = readFileSync(from)
    mkdirSync(dirname(join(destination, path)), { recursive: true })
    copyFileSync(from, join(destination, path))
    return sizes ? { path, sha256: hash(bytes), bytes: bytes.length } : { path, sha256: hash(bytes) }
  })
  return { destination, files }
}

/**
 * Verify that `root` holds exactly the listed files, unchanged, besides its `markers`: every path is `safe`
 * and listed once, every entry is a regular file, and nothing else or no symlink is present. `messages` names
 * each rejection.
 */
export function verifyInventory(root, files, { markers, safe, sizes = false, messages }) {
  const listed = new Set(markers)
  for (const file of files) {
    requireValue(safe(file.path), messages.unsafe)
    requireValue(!listed.has(file.path), messages.duplicate)
    listed.add(file.path)
    const path = join(root, file.path)
    requireValue(lstatSync(path).isFile(), messages.notFile(file.path))
    const bytes = readFileSync(path)
    requireValue(
      hash(bytes) === file.sha256 && (!sizes || bytes.length === file.bytes),
      messages.changed(file.path)
    )
  }
  const visit = (directory) => {
    for (const name of readdirSync(directory)) {
      const path = join(directory, name)
      const stat = lstatSync(path)
      requireValue(!stat.isSymbolicLink(), messages.symlink)
      if (stat.isDirectory()) visit(path)
      else requireValue(listed.has(relative(root, path)), messages.unexpected(relative(root, path)))
    }
  }
  visit(root)
}

export function options(argv, required = []) {
  const values = {}
  for (let index = 0; index < argv.length; index += 2) {
    const key = argv[index]
    requireValue(/^--[a-z-]+$/.test(key ?? '') && argv[index + 1], 'Use --name value arguments')
    requireValue(!(key.slice(2) in values), `Duplicate option ${key}`)
    values[key.slice(2)] = argv[index + 1]
  }
  for (const key of required) requireValue(values[key], `Missing --${key}`)
  return values
}

export function main(moduleUrl, operation) {
  if (process.argv[1] && fileURLToPath(moduleUrl) === resolve(process.argv[1])) {
    Promise.resolve()
      .then(() => operation(process.argv.slice(2)))
      .catch((error) => {
        console.error(error.message)
        process.exitCode = 1
      })
  }
}
