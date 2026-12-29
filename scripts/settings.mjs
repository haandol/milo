// The repository's local settings, as every script that needs one of them reads it.
import { existsSync, readFileSync } from 'node:fs'
import { join } from 'node:path'
import { parseEnv } from 'node:util'

/**
 * The settings of the `.env` of `root`, by name; none without the file.
 * @param {string} root
 * @returns {Record<string, string | undefined>}
 */
export function settings(root) {
  const path = join(root, '.env')
  return existsSync(path) ? parseEnv(readFileSync(path, 'utf8')) : {}
}

/**
 * A setting of the environment, or else of the repository's `.env`.
 * @param {string} root
 * @param {string} name
 * @param {NodeJS.ProcessEnv} [environment]
 * @returns {string | undefined}
 */
export function setting(root, name, environment = process.env) {
  return environment[name] ?? settings(root)[name]
}
