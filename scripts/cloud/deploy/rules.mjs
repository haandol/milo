// Pure rules of the installation command: its arguments, what a change set may not do, when a stack deployment
// has ended, and the Platform parameters it derives.
import { createHash } from 'node:crypto'
import { requireValue } from '../common.mjs'
import {
  AGENT_PASSWORD_RESOURCE,
  AGENT_VALUES,
  BACKUP_RETENTION,
  CANARY_PROJECT_PATTERN,
  CANONICAL_TABLE,
  CONCURRENCY_RANGE,
  DAILY_TOKEN_LIMIT_RANGE,
  DEFAULT_NAMESPACE,
  NAMESPACE_PATTERN,
  PRICE_PARAMETERS,
  PRICE_PATTERN,
  PROVIDER_ORIGINS_PATTERN,
  ROLLBACK_ALARMS,
  ROLLBACK_MONITORING_MINUTES,
  SESSION_STORAGE_VALUES,
  SOURCE_ROLE_ARNS_PATTERN,
} from '../../../packages/infra/src/config.ts'
import { LAMBDA_PACKAGES } from '../../../packages/infra/src/lambda-packages.ts'

/**
 * Resources that hold an installation's data, or the source repository of Milo's CI: replacing one would leave it
 * on an empty copy.
 */
export const DATA_TYPES = new Set([
  'AWS::DynamoDB::Table',
  'AWS::S3::Bucket',
  'AWS::SecretsManager::Secret',
  'AWS::ECR::Repository',
  'AWS::Cognito::UserPool',
  'AWS::CodeCommit::Repository',
])
export const COMMIT_PARAMETERS = {
  worker: 'WorkerSourceCommit',
  runtime: 'RuntimeSourceCommit',
  ...Object.fromEntries(
    Object.entries(LAMBDA_PACKAGES).map(([component, names]) => [component, names.commit])
  ),
  configuration: 'ConfigurationSourceCommit',
}
/**
 * The names the synthesized Platform template gives the rollback alarms; one it does not declare, or declares only
 * under a condition, is left out.
 */
export function rollbackAlarmNames(template) {
  return ROLLBACK_ALARMS.map((key) => template?.Resources?.[`${key}Alarm`])
    .filter(
      (resource) =>
        resource?.Type === 'AWS::CloudWatch::Alarm' &&
        !resource.Condition &&
        typeof resource.Properties?.AlarmName === 'string'
    )
    .map((resource) => resource.Properties.AlarmName)
}

/**
 * The rollback triggers of a Platform update: each of the named alarms CloudWatch describes (`described`, its
 * `MetricAlarms`). An alarm that does not exist yet, as before the installation's first Platform deployment
 * creates them, is not a trigger. An alarm already in ALARM stops the release: CloudFormation would roll the
 * update back as soon as it started, so the operator decides first.
 */
export function rollbackTriggers(names, described) {
  const found = new Map((described ?? []).map((alarm) => [alarm.AlarmName, alarm]))
  const alarms = names.map((name) => found.get(name)).filter(Boolean)
  const alarming = alarms.filter((alarm) => alarm.StateValue === 'ALARM').map((alarm) => alarm.AlarmName)
  requireValue(
    alarming.length === 0,
    `Platform's rollback trigger ${alarming.join(', ')} is already in ALARM, so CloudFormation would roll the ` +
      'Platform update back at once; Platform was not changed. Find out why it alarms, then run the command ' +
      'again once it is back to OK.'
  )
  return alarms.map((alarm) => ({ name: alarm.AlarmName, arn: alarm.AlarmArn }))
}

/**
 * The CDK CLI options that set a change set's rollback triggers and monitoring time. Without triggers they clear
 * the stack's earlier ones, which CloudFormation would otherwise keep, and fail on once such an alarm is gone.
 */
export function rollbackOptions(triggers) {
  if (!triggers.length) return ['--rollback-trigger-alarm-arns', 'none']
  return [
    ...triggers.flatMap((trigger) => ['--rollback-trigger-alarm-arns', trigger.arn]),
    '--monitoring-time-minutes',
    String(ROLLBACK_MONITORING_MINUTES),
  ]
}

/**
 * What the command reports of a Platform deployment the operator ran with `--no-rollback-triggers`: that it has no
 * rollback triggers, and which of the rollback alarms were in ALARM, which would otherwise have stopped it.
 */
export function noRollbackReport(names, described) {
  const found = new Map((described ?? []).map((alarm) => [alarm.AlarmName, alarm]))
  const alarming = names.filter((name) => found.get(name)?.StateValue === 'ALARM')
  return [
    'rollback triggers: none (--no-rollback-triggers); this Platform deployment does not roll back on an alarm',
    `rollback alarms in ALARM before it: ${alarming.join(', ') || 'none'}`,
  ]
}

/** What the command reports of the rollback triggers before Platform deploys. */
export function rollbackReport(triggers, names) {
  const missing = names.filter((name) => !triggers.some((trigger) => trigger.name === name))
  const lines = triggers.length
    ? [
        `rollback triggers: ${triggers.map((trigger) => trigger.name).join(', ')}; CloudFormation rolls Platform ` +
          `back if one alarms during the update or the ${ROLLBACK_MONITORING_MINUTES} minutes after it`,
      ]
    : ['rollback triggers: none; this Platform deployment does not roll back on an alarm']
  if (missing.length)
    lines.push(
      `rollback triggers not yet created: ${missing.join(', ')}; this deployment creates them for the next one`
    )
  return lines
}

const EMAIL = /^[^@\s]+@[^@\s]+\.[^@\s]+$/

/**
 * The options that set a Platform parameter, and that parameter. A given value replaces the deployed one, a list
 * included; an omitted option keeps it. An option of `CLEARABLE` may also be given empty, which clears it.
 */
export const PARAMETER_OPTIONS = {
  sourceRoles: 'SourceRoleArns',
  providerOrigins: 'ProviderOrigins',
  concurrency: 'Concurrency',
  dailyTokenLimit: 'DailyTokenLimit',
  sessionStorage: 'WorkspaceSessionStorage',
  agent: 'InstallationAgent',
  canaryProject: 'CanaryProject',
  dispatch: 'DispatchEnabled',
  // `--input-token-price`, `--cached-input-token-price`, `--output-token-price` and `--runtime-hour-price`.
  ...Object.fromEntries(
    Object.entries(PRICE_PARAMETERS).map(([parameter, price]) => [price.option, parameter])
  ),
}

/**
 * The options whose value is not the parameter's own: `--dispatch enabled|disabled` sets `DispatchEnabled` to
 * `true` or `false`. Disabled, the installation-wide stop, turns off the dispatcher's schedule, the change
 * notifications and the conductor-end rule, so no pass claims, dispatches or polls; conductors already running
 * keep stepping their runs to their end, so it is no drain.
 */
export const OPTION_VALUES = { dispatch: { enabled: 'true', disabled: 'false' } }

/** The price options, which take a non-negative decimal or an empty value that unsets the price. */
const PRICE_OPTIONS = Object.values(PRICE_PARAMETERS).map((price) => price.option)

/**
 * The options an empty value clears: `--canary-project ""` or `--canary-project=` turns the canary off, and an
 * empty price unsets it. Until given, such an option is `undefined`, so an omitted one keeps the deployed value.
 */
const CLEARABLE = new Set(['canaryProject', ...PRICE_OPTIONS])

/** The command's flags, which take no value: `--no-rollback-triggers` is read as `noRollbackTriggers`. */
const FLAGS = new Set(['noRollbackTriggers'])

/** Whether an option's value is a whole number from `range.min` to `range.max`. */
const integerIn = (value, range) =>
  /^\d+$/.test(value) && Number(value) >= range.min && Number(value) <= range.max

/**
 * The command's options; `--alarm-email` is read as `alarmEmail`, and `--alarm-email=<value>` is the same as
 * `--alarm-email <value>`. The namespace defaults to `milo`. A flag (`FLAGS`) takes no value and is `true` when
 * given.
 */
export function parseArguments(argv) {
  const values = {
    namespace: DEFAULT_NAMESPACE,
    operator: '',
    space: '',
    alarmEmail: '',
    backupRetentionDays: '',
    canonicalTable: '',
    ...Object.fromEntries(
      Object.keys(PARAMETER_OPTIONS).map((option) => [option, CLEARABLE.has(option) ? undefined : ''])
    ),
    noRollbackTriggers: false,
  }
  for (let index = 0; index < argv.length; index += 1) {
    const argument = argv[index] ?? ''
    const joined = argument.startsWith('--') ? argument.indexOf('=') : -1
    const name = joined >= 0 ? argument.slice(0, joined) : argument
    const key = name.replace(/^--/, '').replace(/-([a-z])/g, (_, letter) => letter.toUpperCase())
    if (FLAGS.has(key) && joined < 0 && argument.startsWith('--')) {
      values[key] = true
      continue
    }
    const value = joined >= 0 ? argument.slice(joined + 1) : argv[index + 1]
    // A clearable option takes an empty value, but never the next option as its value.
    const given = CLEARABLE.has(key) ? value !== undefined && !value.startsWith('--') : Boolean(value)
    requireValue(
      Object.hasOwn(values, key) && !FLAGS.has(key) && given,
      `Unknown or empty option ${argument}`
    )
    values[key] = value
    if (joined < 0) index += 1
  }
  requireValue(
    NAMESPACE_PATTERN.test(values.namespace),
    'Invalid --namespace: 2–30 lowercase letters, digits or single hyphens, starting with a letter'
  )
  requireValue(!values.operator || EMAIL.test(values.operator), 'Invalid --operator email')
  requireValue(!values.alarmEmail || EMAIL.test(values.alarmEmail), 'Invalid --alarm-email email')
  requireValue(!values.space || /^[a-z0-9]+(-[a-z0-9]+)*$/.test(values.space), 'Invalid --space name')
  requireValue(
    !values.backupRetentionDays ||
      integerIn(values.backupRetentionDays, { min: BACKUP_RETENTION.minDays, max: BACKUP_RETENTION.maxDays }),
    `Invalid --backup-retention-days: a whole number of days from ${BACKUP_RETENTION.minDays} to ${BACKUP_RETENTION.maxDays}`
  )
  requireValue(
    !values.canonicalTable || new RegExp(CANONICAL_TABLE.pattern).test(values.canonicalTable),
    'Invalid --canonical-table: a DynamoDB table name, 3–255 letters, digits, dots, hyphens and underscores'
  )
  requireValue(
    !values.sourceRoles || new RegExp(SOURCE_ROLE_ARNS_PATTERN).test(values.sourceRoles),
    'Invalid --source-roles: comma-separated IAM role ARNs'
  )
  requireValue(
    !values.providerOrigins || new RegExp(PROVIDER_ORIGINS_PATTERN).test(values.providerOrigins),
    'Invalid --provider-origins: comma-separated https:// origins'
  )
  requireValue(
    !values.concurrency || integerIn(values.concurrency, CONCURRENCY_RANGE),
    `Invalid --concurrency: an integer from ${CONCURRENCY_RANGE.min} to ${CONCURRENCY_RANGE.max}`
  )
  requireValue(
    !values.dailyTokenLimit || integerIn(values.dailyTokenLimit, DAILY_TOKEN_LIMIT_RANGE),
    `Invalid --daily-token-limit: an integer from ${DAILY_TOKEN_LIMIT_RANGE.min} to ${DAILY_TOKEN_LIMIT_RANGE.max}`
  )
  requireValue(
    !values.sessionStorage || SESSION_STORAGE_VALUES.includes(values.sessionStorage),
    `Invalid --session-storage: ${SESSION_STORAGE_VALUES.join(' or ')}`
  )
  requireValue(
    !values.agent || AGENT_VALUES.includes(values.agent),
    `Invalid --agent: ${AGENT_VALUES.join(' or ')}`
  )
  requireValue(
    !values.dispatch || Object.hasOwn(OPTION_VALUES.dispatch, values.dispatch),
    `Invalid --dispatch: ${Object.keys(OPTION_VALUES.dispatch).join(' or ')}`
  )
  requireValue(
    values.canaryProject === undefined || new RegExp(CANARY_PROJECT_PATTERN).test(values.canaryProject),
    'Invalid --canary-project: a Milo project id of letters, digits and hyphens, or empty to turn the canary off'
  )
  for (const option of PRICE_OPTIONS)
    requireValue(
      values[option] === undefined || new RegExp(PRICE_PATTERN).test(values[option]),
      `Invalid --${option.replace(/[A-Z]/g, (letter) => `-${letter.toLowerCase()}`)}: a non-negative decimal, or empty to unset the price`
    )
  return values
}

/**
 * The Platform parameters the given options set, in the parameter's own values (`OPTION_VALUES`); a clearable
 * option given empty sets its parameter empty.
 */
export function optionParameters(args) {
  return Object.fromEntries(
    Object.entries(PARAMETER_OPTIONS)
      .filter(([option]) => (CLEARABLE.has(option) ? args[option] !== undefined : args[option]))
      .map(([option, parameter]) => [parameter, OPTION_VALUES[option]?.[args[option]] ?? args[option]])
  )
}

/**
 * The table `--canonical-table` adopts, from what DynamoDB describes of it (`described`, its `describe-table`, null
 * when it does not exist) and of its backups (`backups`, its `describe-continuous-backups`): its name. It must be in
 * the installation's account and operating Region, active, have the canonical keys, and have deletion protection and
 * point-in-time recovery on, neither of which a restored table inherits, since the installation keeps it as retained
 * data it never deletes; otherwise the command stops before any stack changes.
 */
export function adoptedTable({ described, backups }, { name, account, region }) {
  const option = `--canonical-table ${name}`
  const table = described?.Table
  requireValue(table, `${option}: no DynamoDB table of that name in ${region}; nothing was changed`)
  const arn = /^arn:aws(?:-[a-z-]+)?:dynamodb:([a-z0-9-]+):(\d{12}):table\/(.+)$/.exec(table.TableArn ?? '')
  requireValue(
    table.TableName === name && arn?.[1] === region && arn[2] === account && arn[3] === name,
    `${option}: the table DynamoDB described is not ${name} of account ${account} in ${region}; nothing was changed`
  )
  requireValue(
    table.TableStatus === 'ACTIVE',
    `${option} is ${table.TableStatus}, not ACTIVE; wait for its restore to finish, then run the command again. ` +
      'Nothing was changed'
  )
  const { partition, sort } = CANONICAL_TABLE.keys
  const key = (type) => {
    const attribute = table.KeySchema?.find((element) => element.KeyType === type)?.AttributeName
    const definition = table.AttributeDefinitions?.find((element) => element.AttributeName === attribute)
    return definition && `${attribute} ${definition.AttributeType}`
  }
  requireValue(
    key('HASH') === `${partition} S` && key('RANGE') === `${sort} S`,
    `${option}: its keys are not the canonical table's (${partition} and ${sort}, both strings), so it is not a ` +
      'restored canonical table; nothing was changed'
  )
  requireValue(
    table.DeletionProtectionEnabled === true,
    `${option} has deletion protection off, as every restored table has; turn it on (aws dynamodb update-table ` +
      `--table-name ${name} --deletion-protection-enabled --region ${region}) before the installation adopts it. ` +
      'Nothing was changed'
  )
  requireValue(
    backups?.ContinuousBackupsDescription?.PointInTimeRecoveryDescription?.PointInTimeRecoveryStatus ===
      'ENABLED',
    `${option} has point-in-time recovery off, as every restored table has; turn it on (aws dynamodb ` +
      `update-continuous-backups --table-name ${name} --point-in-time-recovery-specification ` +
      `PointInTimeRecoveryEnabled=true --region ${region}) before the installation adopts it. Nothing was changed`
  )
  return name
}

/**
 * The Foundation parameters the command sets: the Omni space (`--space`), the recovery period of the canonical
 * table the installation created (`--backup-retention-days`) and an adopted table's name (`adopted`, from
 * `adoptedTable`). An omitted one keeps its deployed value, and a first installation its default.
 */
export function foundationParameters(args, adopted) {
  return {
    ...(args.space ? { ObservabilitySpace: args.space } : {}),
    ...(args.backupRetentionDays ? { [BACKUP_RETENTION.parameter]: args.backupRetentionDays } : {}),
    ...(adopted ? { [CANONICAL_TABLE.parameter]: adopted } : {}),
  }
}

/** What the command reports of the canonical table in use from Foundation's outputs and parameters. */
export function canonicalReport(outputs, parameters) {
  const adopted = parameters?.[CANONICAL_TABLE.parameter]
  if (adopted)
    return [
      `canonical table: ${adopted} (adopted; the table the installation created is kept, not used)`,
      'canonical recovery: the adopted table keeps its own point-in-time recovery setting',
    ]
  const days = parameters?.[BACKUP_RETENTION.parameter] ?? BACKUP_RETENTION.defaultDays
  return [
    `canonical table: ${outputs?.[CANONICAL_TABLE.output]}, the one the installation created`,
    `canonical recovery: to any point in time of the last ${days} days`,
  ]
}

/** What the command reports of a Platform whose dispatch is stopped (`DispatchEnabled=false`); nothing otherwise. */
export function dispatchReport(parameters) {
  if (parameters?.DispatchEnabled !== 'false') return []
  return [
    'dispatch: DISABLED (--dispatch disabled): no dispatcher pass, change notification or conductor end claims, ' +
      'dispatches or polls work; running conductors keep stepping their runs to their end. Resume with ' +
      '--dispatch enabled',
  ]
}

/**
 * The changes of a change set that would lose data: replacing a data resource, which leaves the installation on
 * an empty copy, or removing one the deployed template does not retain. Removing a retained resource only
 * detaches it, and replacing a retained non-data resource (a Lambda version) keeps the old one. The installation
 * agent's password secret holds a credential the installation recreates, not data, so disabling the agent may
 * remove it.
 */
export function dataLosses(changes, { deployedRetained }) {
  return changes
    .map((change) => change.ResourceChange ?? change)
    .filter((change) => {
      if (!DATA_TYPES.has(change.ResourceType)) return false
      if (change.LogicalResourceId === AGENT_PASSWORD_RESOURCE) return false
      if (change.Action === 'Remove') return !deployedRetained.has(change.LogicalResourceId)
      return change.Replacement === 'True' || change.Replacement === 'Conditional'
    })
    .map((change) => `${change.Action} ${change.LogicalResourceId} (${change.ResourceType})`)
}

/** Logical IDs a template retains on deletion or replacement. */
export function retainedIds(template) {
  return new Set(
    Object.entries(template?.Resources ?? {})
      .filter(
        ([, resource]) => resource.DeletionPolicy === 'Retain' || resource.UpdateReplacePolicy === 'Retain'
      )
      .map(([id]) => id)
  )
}

/**
 * Whether a stack status ends a deployment, and how. An update CloudFormation rolls back ends once it is back on
 * its previous deployment (`rolled back`); a failed creation, or a rollback that failed itself, ends at once.
 */
export function stackOutcome(status) {
  if (/_FAILED$/.test(status)) return 'failed'
  if (status === 'UPDATE_ROLLBACK_COMPLETE') return 'rolled back'
  if (/^UPDATE_ROLLBACK_/.test(status)) return 'rolling back'
  if (/ROLLBACK/.test(status)) return 'failed'
  if (/^(CREATE|UPDATE|IMPORT)_COMPLETE$/.test(status)) return 'succeeded'
  return 'running'
}

/**
 * How CloudFormation answers a change set with nothing to apply: it fails it with one of these reasons, the ones
 * the CDK CLI itself takes for no changes (a regular template, and one with a Transform).
 */
export const NO_CHANGES_REASONS = [
  "The submitted information didn't contain changes.",
  'No updates are to be performed.',
]

/**
 * What a described change set means for the deployment: `changes` to execute once it is ready
 * (`CREATE_COMPLETE`), `none` for CloudFormation's no-changes answer, and `failed` for any other state, which
 * stops the deployment with its reason rather than pass for no changes.
 */
export function changeSetOutcome(changeSet) {
  if (changeSet?.Status === 'CREATE_COMPLETE') return 'changes'
  if (
    changeSet?.Status === 'FAILED' &&
    NO_CHANGES_REASONS.some((reason) => (changeSet.StatusReason ?? '').startsWith(reason))
  )
    return 'none'
  return 'failed'
}

/** A short digest of the parameters, so a parameter-only change still publishes new Lambda versions. */
export function deploymentDigest(parameters) {
  const stable = Object.keys(parameters)
    .filter((key) => key !== 'DeploymentDigest')
    .sort()
    .map((key) => [key, parameters[key]])
  return createHash('sha256').update(JSON.stringify(stable)).digest('hex').slice(0, 16)
}

/**
 * Platform parameters: commits from the release plan, the digests of the Lambda zips (`code`), the name of
 * the canonical table in use (`canonicalTable`, Foundation's output), the Edge stack's CloudFront web ACL
 * (`webAcl`), the operator, the alarm email and the parameters the command's options set (`optionParameters`), over the values
 * set on an earlier deployment, over the template defaults. A value an earlier deployment set for a parameter the
 * template no longer declares (`declared`, when given) is left out, since CloudFormation refuses a parameter its
 * template does not have. The digest covers that whole effective set, so it changes exactly when a value in effect
 * changes.
 */
export function platformParameters({
  plan,
  code = {},
  canonicalTable,
  webAcl,
  operator,
  alarmEmail,
  options = {},
  deployed,
  defaults = {},
  declared,
}) {
  const parameters = { ...defaults }
  for (const [key, value] of Object.entries(deployed ?? {}))
    if (!declared || declared.has(key)) parameters[key] = value
  Object.assign(parameters, options, plan.parameters, code, {
    ...(canonicalTable ? { [CANONICAL_TABLE.platformParameter]: canonicalTable } : {}),
    EdgeWebAclArn: webAcl,
    ...(operator ? { OperatorEmail: operator } : {}),
    ...(alarmEmail ? { AlarmEmail: alarmEmail } : {}),
  })
  delete parameters.BootstrapVersion
  delete parameters.DeploymentDigest
  return { ...parameters, DeploymentDigest: deploymentDigest(parameters) }
}

/**
 * What the command reports of the installation agent from the Platform outputs: its client, its user name and
 * where its password is, never the password itself, which no output holds. Nothing without the agent.
 */
export function agentReport(outputs, region) {
  if (!outputs?.InstallationAgentClientId) return []
  return [
    `installation agent client: ${outputs.InstallationAgentClientId}`,
    `installation agent user: ${outputs.InstallationAgentUsername}`,
    `installation agent password and TOTP secret: in Secrets Manager ${outputs.InstallationAgentSecretArn} (${region}), readable with this account's IAM permissions`,
  ]
}

/** A described stack's parameters by key, or null for a stack that does not exist. */
export function stackParameters(stack) {
  if (!stack) return null
  return Object.fromEntries(
    (stack.Parameters ?? []).map((parameter) => [parameter.ParameterKey, parameter.ParameterValue])
  )
}

/** The work model a deployed Platform template gives its Code Runtime (`MILO_MODEL`); undefined when none does. */
export function deployedModel(template) {
  for (const resource of Object.values(template?.Resources ?? {})) {
    const model = resource?.Properties?.EnvironmentVariables?.MILO_MODEL
    if (resource?.Type === 'AWS::BedrockAgentCore::Runtime' && typeof model === 'string') return model
  }
  return undefined
}

/**
 * The work model a deployment uses, and what the command reports of it. `MILO_MODEL` (`requested`) chooses it;
 * unset, an update keeps the model the deployed Code Runtime runs (`deployed`) and a first installation takes the
 * CDK app's default (`fallback`), so an update never falls back to the default unnoticed. An installed Platform
 * (`installed`) whose model cannot be read stops the command until `MILO_MODEL` names it.
 */
export function workModel({ requested, deployed, installed, fallback }) {
  if (requested) {
    if (deployed && deployed !== requested)
      return {
        model: requested,
        report: [
          `work model: CHANGES from ${deployed} to ${requested} (MILO_MODEL); the Code Runtime runs work on ${requested} once Platform is deployed`,
        ],
      }
    return { model: requested, report: [`work model: ${requested} (MILO_MODEL)`] }
  }
  if (deployed)
    return {
      model: deployed,
      report: [`work model: ${deployed}, kept from the deployed installation (set MILO_MODEL to change it)`],
    }
  requireValue(
    !installed,
    "The deployed Platform's work model could not be read from its template; set MILO_MODEL to the model the " +
      'installation should run. Nothing was changed.'
  )
  return {
    model: fallback,
    report: [`work model: ${fallback}, the default (set MILO_MODEL to choose another)`],
  }
}

/**
 * Refuses to go on while CloudFormation is still changing one of the namespace's stacks: `stacks` are
 * `{ name, region, stack }`, `stack` the described stack or null when it does not exist. CloudFormation refuses to
 * update a stack while an operation on it runs (`UPDATE_IN_PROGRESS ... can not be updated`), so a deployment
 * started beside another deployment or a removal would build for minutes and then fail at that stack. Every
 * `*_IN_PROGRESS` status counts but `REVIEW_IN_PROGRESS`: a new stack whose first change set was never executed,
 * which the next deployment continues. `done` says what this run has already done.
 */
export function requireSettledStacks(stacks, done = 'Nothing was built or changed.') {
  const busy = stacks.filter(
    ({ stack }) =>
      /_IN_PROGRESS$/.test(stack?.StackStatus ?? '') && stack.StackStatus !== 'REVIEW_IN_PROGRESS'
  )
  requireValue(
    busy.length === 0,
    `Another operation is still changing ${busy
      .map(({ name, region, stack }) => `${name} (${region}): ${stack.StackStatus}`)
      .join(', ')}, most likely another bun run cloud:deploy or cloud:destroy of this namespace, and ` +
      'CloudFormation does not update a stack until it ends. Wait until ' +
      busy
        .map(
          ({ name, region }) => `aws cloudformation describe-stacks --stack-name ${name} --region ${region}`
        )
        .join(' and ') +
      ` reports a status that does not end in _IN_PROGRESS, then use bun run cloud:deploy again. ${done}`
  )
}

/**
 * Whether the deployment updates the namespace's installation in the operating Region or creates a new one, and
 * what the command reports of it. `installed` is whether the Region holds the namespace's Foundation or Platform
 * stack, `edge` whether its Edge stack exists in us-east-1, which every installation of the namespace has whatever
 * its Region. A namespace with an Edge stack but no stack in the Region it fell back to (`explicit`: whether
 * MILO_REGION chose it) is most likely installed in another Region, so the command stops rather than create a
 * second installation; with MILO_REGION set it warns and creates one, as an operator may after a removal that
 * left the Edge stack for a rerun. Another Region takes its own namespace. A new installation says so loudly, since
 * every later update must name the same namespace and Region.
 */
export function installationReport({ namespace, region, explicit, installed, edge }) {
  const chosen = explicit ? 'MILO_REGION' : 'MILO_REGION unset, the default Region'
  if (installed) return [`installation: updating namespace ${namespace} in ${region} (${chosen})`]
  requireValue(
    explicit || !edge,
    `Namespace ${namespace} has no Foundation or Platform stack in ${region}, the default Region, but its Edge ` +
      'stack exists in us-east-1: it is most likely installed in another Region. Set MILO_REGION to that ' +
      `Region to update it, or set MILO_REGION=${region} to install it here. Nothing was created.`
  )
  return [
    `NEW INSTALLATION: namespace ${namespace} has no stacks in ${region} (${chosen}); this creates a new installation there.`,
    ...(edge
      ? [
          `WARNING: namespace ${namespace} already has its Edge stack in us-east-1, so it may be installed in another Region; this one shares that Edge stack. An installation in another Region takes its own --namespace.`,
        ]
      : []),
    `Every later update must give --namespace ${namespace} and MILO_REGION=${region}.`,
  ]
}

/** The parameters a synthesized template declares. */
export function templateParameters(template) {
  return new Set(Object.keys(template?.Parameters ?? {}).filter((key) => key !== 'BootstrapVersion'))
}

/** The defaults a synthesized template declares for its parameters. */
export function templateDefaults(template) {
  return Object.fromEntries(
    Object.entries(template?.Parameters ?? {})
      .filter(([key, parameter]) => key !== 'BootstrapVersion' && 'Default' in parameter)
      .map(([key, parameter]) => [key, String(parameter.Default)])
  )
}
