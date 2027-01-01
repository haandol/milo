// The synthesized assembly the tests on AWS Emulator deploy from: the CDK CLI that writes it and the change of the
// templates in it.
import { createHash } from 'node:crypto'
import { readFileSync, renameSync, writeFileSync } from 'node:fs'
import { join } from 'node:path'
import { json } from '../cloud/common.mjs'
import { command } from '../cloud/deploy/shell.mjs'

/** Rewrite a stack's template in the assembly, named by its new digest so that the CDK publishes that one. */
export function rewriteTemplate(assembly, stack, change) {
  const path = join(assembly, `${stack}.template.json`)
  const template = change(json(path))
  const text = JSON.stringify(template)
  writeFileSync(path, text)
  const digest = createHash('sha256').update(text).digest('hex')
  const assetsPath = join(assembly, `${stack}.assets.json`)
  const assets = json(assetsPath)
  const [before] = Object.entries(assets.files).find(
    ([, { source }]) => source.path === `${stack}.template.json`
  )
  for (const file of [assetsPath, join(assembly, 'manifest.json')]) {
    const next = `${file}.next`
    writeFileSync(next, readFileSync(file, 'utf8').replaceAll(before, digest))
    renameSync(next, file)
  }
  return template
}

/** The CDK CLI, whose progress is shown only when it fails. `run` is the `command` of the checkout it runs in. */
export const quietCdk =
  (env, run = command) =>
  (...parts) =>
    run('bun', ['--bun', 'run', '--cwd', 'packages/infra', 'cdk', ...parts], { env, errors: true }).catch(
      (error) => {
        throw new Error(`${error.message}\n${error.errors ?? ''}`)
      }
    )
