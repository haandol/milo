// What the operator's AWS identity and an existing Milo installation say: the account and partition, the
// operating region, and the installation's Platform and Foundation stacks' parameters and outputs.
import { SetupError, missing } from './io.mjs'

/** The installation name, as the installation command takes it (packages/infra/src/config.ts). */
export const DEFAULT_NAMESPACE = 'milo'
const NAMESPACE = /^(?=.{2,30}$)[a-z][a-z0-9]*(?:-[a-z0-9]+)*$/

/** The namespace the operator chose with --namespace, or the default one. */
export function installationNamespace(run) {
  const namespace = run.options.namespace || DEFAULT_NAMESPACE
  if (!NAMESPACE.test(namespace))
    throw new SetupError(
      'invalid_input',
      'the namespace is 2–30 lowercase letters, digits or single hyphens, starting with a letter'
    )
  return namespace
}

/**
 * The namespace's stack names, as the installation command derives them: `milo` keeps `MiloFoundation` and
 * `MiloPlatform`, `team-a` gives `TeamAFoundation`, and a part starting with a digit keeps its hyphen.
 */
export function stackNames(namespace) {
  const prefix = namespace
    .split('-')
    .map((part, index) =>
      /^[a-z]/.test(part) ? part[0].toUpperCase() + part.slice(1) : (index ? '-' : '') + part
    )
    .join('')
  return { edge: `${prefix}Edge`, foundation: `${prefix}Foundation`, platform: `${prefix}Platform` }
}

/** The provider origins a first installation allows (the Platform template's ProviderOrigins default). */
export const DEFAULT_PROVIDER_ORIGINS = ['https://api.github.com', 'https://api.linear.app']
export const GITHUB_API = 'https://api.github.com'
export const LINEAR_API = 'https://api.linear.app'
const REGION = /^[a-z]{2}(?:-[a-z]+)+-\d$/

/** The caller's account, partition and ARN. */
export async function callerIdentity(run) {
  const identity = await run.aws('sts', 'get-caller-identity')
  const account = identity?.Account
  const arn = identity?.Arn
  if (!/^\d{12}$/.test(account ?? '') || typeof arn !== 'string')
    throw new SetupError('aws_credentials', 'the AWS caller identity could not be read')
  const partition = /^arn:([^:]+):/.exec(arn)?.[1] ?? 'aws'
  return { account, arn, partition }
}

/** The operating region: the operator's answer, MILO_REGION, or the AWS CLI's configured region. */
export async function operatingRegion(run) {
  const chosen = run.options.region || run.io.env.MILO_REGION
  if (chosen) {
    if (!REGION.test(chosen)) throw new SetupError('invalid_input', 'the region is not an AWS region name')
    return chosen
  }
  const configured = await run.io.exec('aws', ['configure', 'get', 'region'], { env: run.io.env })
  const region = configured.code === 0 ? configured.stdout.trim() : ''
  if (!REGION.test(region))
    throw new SetupError('invalid_input', 'choose the operating region with --region (or MILO_REGION)')
  return region
}

/** A stack's parameters and outputs by key, or null when the stack does not exist. */
export async function stack(run, name, region) {
  let described
  try {
    described = await run.aws('cloudformation', 'describe-stacks', ['--stack-name', name], { region })
  } catch (error) {
    if (missing(error)) return null
    throw error
  }
  const found = described?.Stacks?.[0]
  if (!found || /^DELETE_COMPLETE$/.test(found.StackStatus ?? '')) return null
  const pairs = (list, key, value) => Object.fromEntries((list ?? []).map((item) => [item[key], item[value]]))
  return {
    status: String(found.StackStatus ?? ''),
    parameters: pairs(found.Parameters, 'ParameterKey', 'ParameterValue'),
    outputs: pairs(found.Outputs, 'OutputKey', 'OutputValue'),
  }
}

/** The component commits the Platform stack runs, keyed as the release plan keys them. */
export function deployedCommits(parameters) {
  return {
    worker: parameters.WorkerSourceCommit ?? null,
    runtime: parameters.RuntimeSourceCommit ?? null,
    'go-api': parameters.GoApiSourceCommit ?? null,
    'deploy-steps': parameters.DeployStepsSourceCommit ?? null,
    configuration: parameters.ConfigurationSourceCommit ?? null,
  }
}

/** A comma-separated parameter as a list. */
export const listParameter = (value) =>
  String(value ?? '')
    .split(',')
    .map((item) => item.trim())
    .filter(Boolean)

/** The namespace's installation in the operating region: whether it exists and what it runs and allows. */
export async function installation(run, region) {
  const namespace = installationNamespace(run)
  const names = stackNames(namespace)
  const platform = await stack(run, names.platform, region)
  if (!platform) return { exists: false, region, namespace }
  const foundation = await stack(run, names.foundation, region)
  const { parameters, outputs } = platform
  return {
    exists: true,
    region,
    namespace,
    status: platform.status,
    commits: deployedCommits(parameters),
    parameters,
    agent: parameters.InstallationAgent === 'enabled' && Boolean(outputs.InstallationAgentClientId),
    sourceRoles: listParameter(parameters.SourceRoleArns),
    providerOrigins: parameters.ProviderOrigins
      ? listParameter(parameters.ProviderOrigins)
      : DEFAULT_PROVIDER_ORIGINS,
    address: outputs.PublicUrl ?? null,
    outputs,
    foundation: foundation?.outputs ?? {},
  }
}
