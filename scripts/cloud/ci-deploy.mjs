// Deploys Milo's own development CI (packages/infra/src/ci-stack.ts) into the current AWS account and Region:
//   bun run ci:deploy --repository <CodeCommit repository name>
// The stack runs `bun run verify` on every commit pushed to a branch of that repository and on every pull request
// created or updated in it. A repository of that name that exists is used as it is: the stack creates one only
// when none exists, and keeps the one it created. It is no installation and `bun run cloud:deploy` never deploys it;
// like that command, it deploys through a change set that is refused when it would lose data.
import { REGION_NAME, main, requireValue } from './common.mjs'
import { CI_ASSEMBLY, CI_STACK_NAME, REPOSITORY_NAME_PATTERN } from '../../packages/infra/src/ci-config.ts'
import { ensureCdkEnvironment } from './deploy/checks.mjs'
import { stackParameters } from './deploy/rules.mjs'
import { clients, command } from './deploy/shell.mjs'
import { stacks } from './deploy/stacks.mjs'

export function parseCiArguments(argv) {
  requireValue(
    argv.length === 2 && argv[0] === '--repository' && argv[1],
    'Use --repository <CodeCommit repository name>'
  )
  const repository = argv[1]
  requireValue(
    new RegExp(REPOSITORY_NAME_PATTERN).test(repository) && !repository.endsWith('.git'),
    'Invalid --repository: 1–100 letters, digits, periods, underscores or hyphens, not ending in .git'
  )
  return { repository }
}

/**
 * The stack's `CreateRepository`: 'true' only for a repository the stack creates or created itself. A repository
 * of the name that exists and the stack did not create is used as it is ('false'), so the stack never owns it.
 * `deployed` is the stack's deployed parameters, or null before its first deployment. A stack that created its
 * repository keeps it: CloudFormation would rename it or let it go, so moving to another repository is refused.
 */
export function repositoryCreation({ repository, deployed, exists }) {
  if (deployed?.CreateRepository === 'true') {
    requireValue(
      deployed.RepositoryName === repository,
      `${CI_STACK_NAME} created and holds repository ${deployed.RepositoryName}; delete the stack first (the repository stays) to use ${repository}`
    )
    return 'true'
  }
  return exists ? 'false' : 'true'
}

/** The current Region of the AWS CLI: AWS_REGION, AWS_DEFAULT_REGION or the profile's. */
export async function currentRegion(run = command, env = process.env) {
  const region =
    env.AWS_REGION ||
    env.AWS_DEFAULT_REGION ||
    (await run('aws', ['configure', 'get', 'region']).catch(() => ''))
  requireValue(REGION_NAME.test(region.trim()), 'Set an AWS Region (AWS_REGION or the profile)')
  return region.trim()
}

export async function ciDeploy(
  argv,
  {
    run = command,
    clients: makeClients = clients,
    write = (text) => process.stdout.write(text),
    wait,
    env,
  } = {}
) {
  const { repository } = parseCiArguments(argv)
  const region = await currentRegion(run, env)
  const { aws, find } = makeClients()
  const cdk = (...parts) =>
    run('bun', ['--bun', 'run', '--cwd', 'packages/infra', 'cdk', ...parts], {
      env: { AWS_REGION: region, AWS_PAGER: '' },
      capture: false,
    })
  const started = Date.now()
  const elapsed = () => `+${Math.round((Date.now() - started) / 1000)}s`
  const account = (await aws('sts', 'get-caller-identity')).Account
  const revision = (await run('git', ['rev-parse', 'HEAD'])).trim()
  write(`account ${account}, region ${region}, repository ${repository}\n`)

  const stack = stacks({ aws, cdk, revision, elapsed, app: CI_ASSEMBLY, write, ...(wait ? { wait } : {}) })
  // A read that fails stops here: taken for "never deployed", it would let the stack give up its repository.
  const described = await find(
    'cloudformation',
    'describe-stacks',
    '--stack-name',
    CI_STACK_NAME,
    '--region',
    region
  )
  const deployed = stackParameters(described?.Stacks?.[0])
  // A read-only check; the stack's condition creates the repository only when it is missing.
  const existing = await find(
    'codecommit',
    'get-repository',
    '--repository-name',
    repository,
    '--region',
    region
  )
  const create = repositoryCreation({ repository, deployed, exists: existing !== null })
  write(
    create === 'true'
      ? `repository ${repository}: ${deployed?.CreateRepository === 'true' ? 'held by the stack' : 'created by the stack'}\n`
      : `repository ${repository}: exists, used as it is\n`
  )
  await run('bun', ['--bun', 'run', '--cwd', 'packages/infra', 'synth:ci'], { capture: false })
  // The account's CDK environment in the Region, created only when it is missing, as the installation does.
  await ensureCdkEnvironment({ find, cdk, account, region, app: CI_ASSEMBLY })
  await stack.deploy(CI_STACK_NAME, region, { RepositoryName: repository, CreateRepository: create })
  const outputs = await stack.outputs(CI_STACK_NAME, region)
  write(
    [
      `project: ${outputs.ProjectName} (builds: https://${region}.console.aws.amazon.com/codesuite/codebuild/projects/${outputs.ProjectName}/history?region=${region})`,
      `logs: ${outputs.LogGroupName}`,
      `push URL: ${outputs.RepositoryCloneUrlGrc} (git-remote-codecommit; or the HTTPS URL with the AWS CLI credential helper, docs/development.md)`,
      '',
    ].join('\n')
  )
  return { create, outputs }
}

main(import.meta.url, (argv) => ciDeploy(argv))
