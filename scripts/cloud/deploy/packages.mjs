// The Lambda zips a release pins by digest: the builder writes each commit's zip once with its SHA-256, and the
// Platform publishes a version only with that digest.
import { requireValue } from '../common.mjs'
import {
  CODE_SHA256,
  LAMBDA_PACKAGES,
  lambdaPackageKey,
} from '../../../packages/infra/src/lambda-packages.ts'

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
