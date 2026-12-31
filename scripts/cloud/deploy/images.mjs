// The changed images and Lambda zips of a release, built in the account's ARM64 builder from one commit's
// verified inputs.
import { join } from 'node:path'
import { requireValue } from '../common.mjs'
import { toolsCheckout } from '../../tools-lock.mjs'
import { command, pause } from './shell.mjs'

/** Prepare the build and tools contexts in `work`; they depend only on the commit. */
export async function prepareImageInputs({ work, revision, images }) {
  await command('bun', ['scripts/cloud/context.mjs', '--out', join(work, 'context'), '--revision', revision])
  if (!images.includes('runtime')) return
  await command('bun', ['run', 'tools:prepare'])
  const checkout = process.env.MILO_TOOLS_CHECKOUT ?? toolsCheckout()
  await command('bun', [
    'scripts/cloud/tools-context.mjs',
    '--checkout',
    checkout,
    '--out',
    join(work, 'tools'),
    '--lock',
    'tools.lock.json',
  ])
}

/** The builder's variables for one build: the commit, and the images and the zips it builds, when there are any. */
export function builderVariables({ revision, images, zips }) {
  return [
    `name=MILO_REVISION,value=${revision},type=PLAINTEXT`,
    ...(images.length ? [`name=MILO_COMPONENTS,value=${images.join(' ')},type=PLAINTEXT`] : []),
    ...(zips.length ? [`name=MILO_ZIPS,value=${zips.join(' ')},type=PLAINTEXT`] : []),
  ]
}

/**
 * The images a release still has to build. An image already published under the release's commit was built from
 * that commit's verified inputs by the builder, and its tag is immutable, so a release retried after a later step
 * failed keeps it instead of building one the registry would refuse.
 */
export async function unpublishedImages({ find, foundation, region, revision, images }) {
  const missing = []
  for (const component of images) {
    const uri = foundation[`${component}RepositoryUri`]
    requireValue(typeof uri === 'string' && uri.includes('/'), `Foundation names no ${component} repository`)
    const published = await find(
      'ecr',
      'describe-images',
      '--region',
      region,
      '--repository-name',
      uri.slice(uri.indexOf('/') + 1),
      '--image-ids',
      `imageTag=${revision}`
    )
    if (!published?.imageDetails?.length) missing.push(component)
  }
  return missing
}

/**
 * Upload the prepared inputs, run the builder for the images and the zips and wait for it; Foundation's outputs
 * name both.
 */
export async function buildImages({
  aws,
  foundation,
  region,
  work,
  revision,
  images,
  zips,
  elapsed,
  write,
  wait = pause,
}) {
  const prefix = `releases/${revision}/`
  await aws(
    's3',
    'sync',
    work,
    `s3://${foundation.BuildSourceBucket}/${prefix}`,
    '--only-show-errors',
    '--delete'
  )
  const id = (
    await aws(
      'codebuild',
      'start-build',
      '--region',
      region,
      '--project-name',
      foundation.ImageBuilderProject,
      '--source-type-override',
      'S3',
      '--source-location-override',
      `${foundation.BuildSourceBucket}/${prefix}`,
      '--environment-variables-override',
      ...builderVariables({ revision, images, zips })
    )
  ).build.id
  let phase = ''
  for (;;) {
    await wait(5_000)
    const build = (await aws('codebuild', 'batch-get-builds', '--ids', id, '--region', region)).builds[0]
    if (build.currentPhase !== phase) write(`  image build ${(phase = build.currentPhase)}\n`)
    if (build.buildStatus === 'IN_PROGRESS') continue
    requireValue(build.buildStatus === 'SUCCEEDED', `Image build ${id} ended ${build.buildStatus}`)
    write(`images and zips built (${elapsed()})\n`)
    return
  }
}
