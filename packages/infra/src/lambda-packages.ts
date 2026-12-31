/**
 * The Lambda zip packages a release builds, by release component, with the Platform parameters that pin each:
 * the commit the zip was built from and the zip's SHA-256. The builder writes each zip once under
 * `lambdaPackageKey`; the published version must hold exactly that digest.
 */
export const LAMBDA_PACKAGES = {
  'go-api': { commit: 'GoApiSourceCommit', codeSha256: 'GoApiCodeSha256' },
  'deploy-steps': { commit: 'DeployStepsSourceCommit', codeSha256: 'DeployStepsCodeSha256' },
} as const
export type LambdaPackage = keyof typeof LAMBDA_PACKAGES

/**
 * The control-step functions, which run from the control image, each with the command of the image it runs as its
 * image command.
 */
export const CONTROL_COMMANDS = {
  dispatcher: '/opt/milo/bin/dispatcher',
  conductorStep: '/opt/milo/bin/conductor-step',
} as const

/** Lambda's `CodeSha256` and S3's `ChecksumSHA256`: the base64 SHA-256 of the whole zip. */
export const CODE_SHA256_PATTERN = '^[A-Za-z0-9+/]{43}=$'
export const CODE_SHA256 = new RegExp(CODE_SHA256_PATTERN)

/** Where the builder keeps the zips in its bucket. They do not expire: a rollback may need an older one. */
export const LAMBDA_PACKAGE_PREFIX = 'lambda/'
export const lambdaPackageKey = (component: string, commit: string) =>
  `${LAMBDA_PACKAGE_PREFIX}${component}/${commit}.zip`
