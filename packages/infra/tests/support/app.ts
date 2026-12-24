import { mkdirSync, mkdtempSync, rmSync } from 'node:fs'
import { fileURLToPath } from 'node:url'
import * as cdk from 'aws-cdk-lib'
import { afterAll } from 'vitest'

const LOCAL = fileURLToPath(new URL('../../.local/', import.meta.url))
const created: string[] = []

// Each test file imports this module afresh, so each removes the directories it made once it ends.
afterAll(() => {
  for (const directory of created.splice(0)) rmSync(directory, { recursive: true, force: true })
})

/** A new directory of the package's local scratch space, removed after the test file. */
export function scratch(prefix: string): string {
  mkdirSync(LOCAL, { recursive: true })
  const directory = mkdtempSync(`${LOCAL}${prefix}-`)
  created.push(directory)
  return directory
}

/** A CDK app that synthesizes into a scratch directory of its own. */
export function testApp(prefix: string): cdk.App {
  return new cdk.App({ outdir: scratch(prefix), analyticsReporting: false })
}
