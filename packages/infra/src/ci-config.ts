// Milo's own development CI (ci-stack.ts), apart from any installation. These values import nothing, so the
// deployment command (scripts/cloud/ci-deploy.mjs) reads them directly.

/** The CI's stack: one per account and Region, never part of an installation. */
export const CI_STACK_NAME = 'MiloCi'
/** Where `synth:ci` writes the CI's assembly, in this package; the installation's is `cdk.out`. */
export const CI_ASSEMBLY = 'cdk.out.ci'
/** A CodeCommit repository name; the deployment command also refuses a name that ends in `.git`. */
export const REPOSITORY_NAME_PATTERN = '^[\\w.-]{1,100}$'
