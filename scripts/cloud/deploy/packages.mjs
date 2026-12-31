// The Lambda zips a release pins by digest: the builder writes each commit's zip once with its SHA-256, and the
// Platform publishes a version only with that digest.
import { requireValue } from '../common.mjs'
import {
  CODE_SHA256,
  LAMBDA_PACKAGES,
  lambdaPackageKey,
} from '../../../packages/infra/src/lambda-packages.ts'

/** How S3 answers for the zip `key`, its SHA-256 included. */
const stored = (bucket, key, region) => [
  's3api',
  'head-object',
  '--bucket',
  bucket,
  '--key',
  key,
  '--checksum-mode',
  'ENABLED',
  '--region',
  region,
]

/**
 * The zips a release still has to build. One already stored under the release's commit was built from that commit's
 * verified inputs by the builder and is never replaced, so a release retried after a later step failed, or one that
 * deploys an earlier commit again, keeps it, as it keeps a published image: a second build may make other bytes.
 */
export async function unpublishedZips({ find, bucket, region, revision, zips }) {
  const heads = await Promise.all(
    zips.map((component) => find(...stored(bucket, lambdaPackageKey(component, revision), region)))
  )
  return zips.filter((_, index) => !CODE_SHA256.test(heads[index]?.ChecksumSHA256 ?? ''))
}

/**
 * The digest parameters of every zip the release deploys: S3's SHA-256 of the planned commit's zip, which S3
 * checked when the builder stored it. A zip that is missing or was stored without that checksum stops the release
 * before Platform, and so does an answer other than those.
 */
export async function packageDigests({ find, bucket, region, plan }) {
  const digests = await Promise.all(
    Object.entries(LAMBDA_PACKAGES).map(async ([component, names]) => {
      const key = lambdaPackageKey(component, plan.parameters[names.commit])
      const head = await find(...stored(bucket, key, region))
      requireValue(
        CODE_SHA256.test(head?.ChecksumSHA256 ?? ''),
        `s3://${bucket}/${key} is missing or has no SHA-256 checksum. Foundation and Edge are deployed; ` +
          'Platform was not changed.'
      )
      return [names.codeSha256, head.ChecksumSHA256]
    })
  )
  return Object.fromEntries(digests)
}
