export interface PlatformConfig {
  namespace: string
  region: string
  /** The Bedrock inference profile of an OpenAI model that Codex calls through the Responses API. */
  model: string
  /** The built console (`packages/web/dist`) the installation command publishes; absent when only synthesizing. */
  web?: string
  /** A local AWS emulator: steps that need services it lacks (CloudWatch Omni) are left out and reported. */
  emulator?: boolean
}

export const DEFAULT_NAMESPACE = 'milo'
/**
 * An installation's name: 2–30 lowercase letters, digits and single hyphens, starting with a letter and not
 * ending with a hyphen. Its stack names and every fixed resource name derive from it, so two namespaces never
 * share a name in one account and Region.
 */
export const NAMESPACE_PATTERN = /^(?=.{2,30}$)[a-z][a-z0-9]*(?:-[a-z0-9]+)*$/
/** Tokyo. Another operating region must support AgentCore V2. */
export const DEFAULT_REGION = 'ap-northeast-1'
export const DEFAULT_MODEL = 'global.openai.gpt-6.1-sol'
/** Bedrock serves the Responses API Codex uses for OpenAI models; a profile is a scope prefix and the model id. */
export const OPENAI_PROFILE = /^[a-z]+(?:-[a-z]+)?\.openai\.[a-z0-9][a-z0-9.-]{0,99}$/

/**
 * Platform parameters the installation command also takes as options: the template's constraints and the
 * command's validation are these same values.
 */
export const SOURCE_ROLE_ARNS_PATTERN =
  '^(?:arn:aws[a-z-]*:iam::\\d{12}:role/[\\w+=.@/-]+(?:,arn:aws[a-z-]*:iam::\\d{12}:role/[\\w+=.@/-]+)*)?$'
export const PROVIDER_ORIGINS_PATTERN = '^https://[^,\\s]+(?:,https://[^,\\s]+)*$'
export const CONCURRENCY_RANGE = { min: 1, max: 50 } as const
/**
 * The installation's rolling 24-hour token cap (`DailyTokenLimit`, option `--daily-token-limit`): while its runs
 * recorded this many total tokens within the last 24 hours, the dispatcher assigns no new work.
 */
export const DAILY_TOKEN_LIMIT_RANGE = { default: 400_000_000, min: 1, max: 1_000_000_000_000 } as const
/** The factory canary's Milo project (`CanaryProject`, option `--canary-project`); empty turns the canary off. */
export const CANARY_PROJECT_PATTERN = '^[A-Za-z0-9-]{0,64}$'
/**
 * The prices a run's cost is estimated at when it ends, by parameter, with the option that sets it and the
 * environment variable the components that end runs read: input, cached input and output tokens in USD per
 * million tokens, and Code Runtime active time in USD per hour. Each is empty by default (unset); while any one
 * is empty no amount is estimated. There is no default price.
 */
export const PRICE_PARAMETERS = {
  InputTokenPrice: {
    option: 'inputTokenPrice',
    environment: 'MILO_INPUT_TOKEN_PRICE',
    unit: 'USD per million input tokens',
  },
  CachedInputTokenPrice: {
    option: 'cachedInputTokenPrice',
    environment: 'MILO_CACHED_INPUT_TOKEN_PRICE',
    unit: 'USD per million cached input tokens',
  },
  OutputTokenPrice: {
    option: 'outputTokenPrice',
    environment: 'MILO_OUTPUT_TOKEN_PRICE',
    unit: 'USD per million output tokens',
  },
  RuntimeHourPrice: {
    option: 'runtimeHourPrice',
    environment: 'MILO_RUNTIME_HOUR_PRICE',
    unit: 'USD per hour of Code Runtime active time',
  },
} as const
/** A price: empty (unset) or a non-negative decimal of up to nine digits, and up to nine after a point. */
export const PRICE_PATTERN = '^(?:[0-9]{1,9}(?:\\.[0-9]{1,9})?)?$'
/**
 * The canonical cluster's daily backups (Foundation parameter `BackupRetentionDays`, option
 * `--backup-retention-days`): each recovery point is kept this many days, at least one; 35 unless the operator
 * chose otherwise.
 */
export const BACKUP_RETENTION = { parameter: 'BackupRetentionDays', defaultDays: 35, minDays: 1 } as const
/**
 * The Aurora DSQL cluster an operator restored a backup into and adopts as the installation's canonical store
 * (Foundation parameter `CanonicalCluster`, option `--canonical-cluster`), with the endpoint the installation
 * command reads for it (`CanonicalClusterEndpoint`); empty keeps the cluster the installation created. Foundation's
 * output `CanonicalEndpoint` is the endpoint in use, which Platform's `CanonicalEndpoint` parameter carries.
 */
export const CANONICAL_CLUSTER = {
  parameter: 'CanonicalCluster',
  endpointParameter: 'CanonicalClusterEndpoint',
  output: 'CanonicalEndpoint',
  platformParameter: 'CanonicalEndpoint',
  pattern: '^([a-z0-9]{26})?$',
  endpointPattern: '^([a-zA-Z0-9.-]+)?$',
} as const
export const SESSION_STORAGE_VALUES = ['enabled', 'disabled'] as const
/** Whether the installation has its installation agent (`InstallationAgent`, option `--agent`). */
export const AGENT_VALUES = ['enabled', 'disabled'] as const
/**
 * The installation agent's password secret. It holds a credential the installation recreates, not data: disabling
 * the agent removes it on purpose, so the installation command does not count that removal as lost data.
 */
export const AGENT_PASSWORD_RESOURCE = 'InstallationAgentPassword'

/**
 * The alarms whose ALARM state rolls a Platform update back, as CloudFormation rollback triggers (at most 5): the
 * Go API's, the dispatcher's and the conductor step's errors and the conductor's failed executions, which a faulty
 * release raises first. By their key in `ALARMS`; the Platform template declares each as `<key>Alarm`. The
 * installation command attaches the ones that exist to the Platform change set.
 */
export const ROLLBACK_ALARMS = [
  'GoApiErrors',
  'DispatcherErrors',
  'ConductorStepErrors',
  'ConductorExecutionsFailed',
] as const
/**
 * How long CloudFormation keeps watching the rollback alarms once a Platform update has deployed its last
 * resource. Each alarms when two of its last three five-minute periods breach, so a fault the release brings from
 * its start alarms within two periods: 10 minutes, the user's choice over the alarms' whole 15-minute window.
 */
export const ROLLBACK_MONITORING_MINUTES = 10

/**
 * AWS manages workload placement; a namespace, an explicit region and the work model are the installation's
 * choices.
 */
export function platformConfig(context: (key: string) => unknown): PlatformConfig {
  const namespace = context('milo:namespace') ?? DEFAULT_NAMESPACE
  const region = context('milo:region') ?? DEFAULT_REGION
  const model = context('milo:model') ?? DEFAULT_MODEL
  if (typeof namespace !== 'string' || !NAMESPACE_PATTERN.test(namespace)) {
    throw new Error(
      'milo:namespace must be 2–30 lowercase letters, digits or single hyphens, starting with a letter and not ending with a hyphen'
    )
  }
  if (typeof region !== 'string' || !/^[a-z]{2}(?:-[a-z]+)+-\d$/.test(region)) {
    throw new Error('milo:region must be an explicit AWS region')
  }
  if (typeof model !== 'string' || !OPENAI_PROFILE.test(model)) {
    throw new Error(
      'milo:model must be a Bedrock inference profile of an OpenAI model, such as global.openai.gpt-6.1-sol'
    )
  }
  const web = context('milo:web')
  if (web !== undefined && (typeof web !== 'string' || !web.startsWith('/'))) {
    throw new Error('milo:web must be the absolute path of the built console')
  }
  const emulator = context('milo:emulator') === true || context('milo:emulator') === 'true'
  return {
    namespace,
    region,
    model,
    ...(web ? { web } : {}),
    ...(emulator ? { emulator } : {}),
  }
}

/**
 * The installation's stack names: the namespace in PascalCase before each stack's role, so the default
 * namespace keeps `MiloEdge`, `MiloFoundation` and `MiloPlatform` (`team-a` gives `TeamAFoundation`). A part
 * that starts with a digit keeps its hyphen (`prod-2` gives `Prod-2Foundation`), so no two namespaces share a
 * stack name.
 */
export function stackNames(namespace: string) {
  if (!NAMESPACE_PATTERN.test(namespace)) throw new Error(`Invalid namespace ${namespace}`)
  const prefix = namespace
    .split('-')
    .map((part, index) =>
      /^[a-z]/.test(part) ? part[0]!.toUpperCase() + part.slice(1) : (index ? '-' : '') + part
    )
    .join('')
  return { edge: `${prefix}Edge`, foundation: `${prefix}Foundation`, platform: `${prefix}Platform` }
}

/**
 * The cost allocation tag every stack of an installation carries, valued with its namespace. CloudFormation
 * passes a stack's tags on to each resource that takes tags, so once the tag is activated in Billing, Cost
 * Explorer divides the bills of installations that share an account.
 */
export const INSTALLATION_TAG = 'milo:installation'

/**
 * The construct of the role CloudWatch Omni reads telemetry with. The Omni space keeps using it after the
 * installation is gone and is never deleted by it, so the removal command keeps this role even with its data.
 */
export const OMNI_DATA_ACCESS_ID = 'OmniDataAccess'
/** Whether a template's logical ID is that role's: CDK adds an eight-digit hash to the construct's ID. */
export const isOmniDataAccess = (logicalId: string) =>
  new RegExp(`^${OMNI_DATA_ACCESS_ID}[0-9A-F]{8}$`).test(logicalId)

/**
 * A fixed name each of an installation's stacks declares, the namespace's own: the removal command deletes a
 * stack only when its template holds it, so it never deletes a stack of the same name that Milo did not make.
 */
export function installationMarkers(namespace: string) {
  return {
    edge: { type: 'AWS::WAFv2::WebACL', property: 'Name', value: `${namespace}-cloudfront` },
    foundation: { type: 'AWS::CodeBuild::Project', property: 'Name', value: `${namespace}-image-builder` },
    platform: { type: 'AWS::Lambda::Function', property: 'FunctionName', value: `${namespace}-go-api` },
  } as const
}
