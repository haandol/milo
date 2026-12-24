// The Lambda zips a release pins by digest: the builder writes each commit's zip once with its SHA-256, and the
// Platform publishes a version only with that digest.
import { join } from 'node:path'
import { json, requireValue } from '../common.mjs'
import {
  CODE_SHA256,
  LAMBDA_PACKAGES,
  lambdaPackageKey,
} from '../../../packages/infra/src/lambda-packages.ts'
import { command } from './shell.mjs'

/**
 * The digest parameters of every zip the release deploys: S3's SHA-256 of the planned commit's zip, which S3
 * checked when the builder stored it. A zip that is missing or was stored without that checksum stops the release.
 */
export async function packageDigests({ aws, bucket, region, plan }) {
  const digests = await Promise.all(
    Object.entries(LAMBDA_PACKAGES).map(async ([component, names]) => {
      const key = lambdaPackageKey(component, plan.parameters[names.commit])
      const head = await aws(
        's3api',
        'head-object',
        '--bucket',
        bucket,
        '--key',
        key,
        '--checksum-mode',
        'ENABLED',
        '--region',
        region
      ).catch(() => null)
      requireValue(
        CODE_SHA256.test(head?.ChecksumSHA256 ?? ''),
        `s3://${bucket}/${key} is missing or has no SHA-256 checksum; nothing was deployed`
      )
      return [names.codeSha256, head.ChecksumSHA256]
    })
  )
  return Object.fromEntries(digests)
}

/**
 * For a local emulator, which runs no builder: build each changed zip on this machine with the same scripts from
 * a context of the commit, upload it and answer its digest. An unchanged zip keeps its deployed digest.
 */
export async function buildLocalPackages({ aws, bucket, work, revision, zips }) {
  if (!zips.length) return {}
  const context = join(work, 'zip-context')
  const executables = join(work, 'zip-executables')
  await command('node', ['scripts/cloud/context.mjs', '--out', context, '--revision', revision])
  await command('node', [
    'scripts/cloud/build-go.mjs',
    '--context',
    context,
    '--revision',
    revision,
    '--components',
    zips.join(' '),
    '--out',
    executables,
  ])
  const digests = {}
  for (const component of zips) {
    const zip = join(work, `${component}.zip`)
    const proof = join(work, `${component}.json`)
    await command('node', [
      'scripts/cloud/build-zip.mjs',
      '--context',
      context,
      '--executables',
      executables,
      '--component',
      component,
      '--revision',
      revision,
      '--out',
      zip,
      '--proof',
      proof,
    ])
    await aws(
      's3api',
      'put-object',
      '--bucket',
      bucket,
      '--key',
      lambdaPackageKey(component, revision),
      '--body',
      zip
    )
    digests[LAMBDA_PACKAGES[component].codeSha256] = json(proof).codeSha256
  }
  return digests
}
