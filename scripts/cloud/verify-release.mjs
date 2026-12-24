import { COMMIT, DIGEST, IMAGES, RETAINED_ON_DELETE, json, main, options, requireValue } from './common.mjs'
import { OPENAI_PROFILE } from '../../packages/infra/src/config.ts'
import { CODE_SHA256, CONTROL_COMMANDS } from '../../packages/infra/src/lambda-packages.ts'

const array = (value) => (Array.isArray(value) ? value : [value])
/** The API's announcement of a committed change; the same values as the infrastructure's control contract. */
const CONTROL_EVENT_SOURCE = 'milo.control'
const CONTROL_EVENT_TYPE = 'Milo state changed'
/** The conductor executions' status changes that start a dispatcher pass; the infrastructure's rule matches them. */
const CONDUCTOR_ENDED = {
  source: 'aws.states',
  type: 'Step Functions Execution Status Change',
  statuses: ['ABORTED', 'FAILED', 'SUCCEEDED', 'TIMED_OUT'],
}
/** What the dispatcher schedule passes each pass: the instant it was scheduled for, filled in by the Scheduler. */
const SCHEDULED_INPUT = { scheduledAt: '<aws.scheduler.scheduled-time>' }
/** The retry of each notification rule's target, the conductor step. */
const NOTIFIED_RETRY = { MaximumRetryAttempts: 2, MaximumEventAgeInSeconds: 60 }
const same = (left, right) => JSON.stringify(left) === JSON.stringify(right)
const document = (value) => (typeof value === 'string' ? JSON.parse(value) : value)
/** A JSON document, or null when `value` is none. */
const parsed = (value) => {
  try {
    return document(value ?? 'null')
  } catch {
    return null
  }
}

/** Check supplied read-only observations. This neither calls AWS nor authenticates the origin/freshness of a JSON file. */
export function verifyRelease(expected, evidence) {
  requireValue(
    expected.version === 1 && COMMIT.test(expected.configurationRevision ?? ''),
    'Invalid release expectation'
  )
  verifyImages(expected, evidence)
  verifyZips(expected, evidence)
  verifyRuntimes(expected, evidence)
  verifyControlSteps(expected, evidence)
  verifyIngress(expected, evidence)
  verifyExecutionRoles(expected, evidence)
  verifyObservability(expected, evidence)
  verifyRetainedData(expected, evidence)
  return {
    verification: 'supplied-read-only-evidence-matches',
    retainedIdentitiesChecked: expected.retainedData.length,
    awsCallsPerformed: false,
    trafficAcceptance: 'not-established-by-this-check',
  }
}

function verifyImages(expected, evidence) {
  for (const component of IMAGES) {
    const image = expected.images?.[component]
    requireValue(
      image &&
        COMMIT.test(image.sourceCommit ?? '') &&
        DIGEST.test(image.manifestDigest ?? '') &&
        DIGEST.test(image.imageId ?? ''),
      `Immutable image evidence missing: ${component}`
    )
    requireValue(image.platform === 'linux/arm64', `ARM64 evidence missing: ${component}`)
    const repository = evidence.repositories?.[component]?.repositories?.[0]
    requireValue(
      repository?.repositoryUri === image.repositoryUri && repository.imageTagMutability === 'IMMUTABLE',
      `Repository is not immutable: ${component}`
    )
    const published = evidence.images?.[component]?.images?.[0]
    const manifest = document(published?.imageManifest)
    requireValue(
      published?.imageId?.imageDigest === image.manifestDigest &&
        manifest?.schemaVersion === 2 &&
        (manifest.config?.digest === image.imageId || published.imageId.imageDigest === image.imageId),
      `Published image differs from the inspected local image: ${component}`
    )
    const tag = evidence.imageTags?.[component]?.imageDetails?.[0]
    requireValue(
      tag?.imageDigest === image.manifestDigest && tag.imageTags?.includes(image.sourceCommit),
      `Source tag does not resolve to the verified digest: ${component}`
    )
  }
}

/**
 * The Lambda functions released as zips, by their expectation and evidence key: the Go API, which serves every
 * API path, and the schema initialization.
 */
const ZIP_FUNCTIONS = { goApi: 'Go API', schema: 'Schema' }

/**
 * Each zip function runs the zip its commit built: the version live names is an arm64 zip on the OS-only runtime
 * whose code digest is that zip's.
 */
function verifyZips(expected, evidence) {
  for (const [key, name] of Object.entries(ZIP_FUNCTIONS)) {
    const target = expected[key]
    requireValue(
      COMMIT.test(target?.sourceCommit ?? '') && CODE_SHA256.test(target.codeSha256 ?? ''),
      `${name} zip evidence missing`
    )
    const alias = evidence[`${key}Alias`]
    const configuration = evidence[`${key}Function`]?.Configuration
    requireValue(
      alias?.AliasArn === target.aliasArn &&
        alias.FunctionVersion === target.version &&
        /^[1-9][0-9]*$/.test(alias.FunctionVersion),
      `${name} alias/version mismatch`
    )
    requireValue(
      configuration?.Version === alias.FunctionVersion &&
        configuration.State === 'Active' &&
        configuration.LastUpdateStatus === 'Successful',
      `${name} Lambda is not ready`
    )
    requireValue(
      configuration.PackageType === 'Zip' &&
        configuration.Runtime === 'provided.al2023' &&
        same(configuration.Architectures, ['arm64']),
      `${name} Lambda must be an arm64 zip on the OS-only runtime`
    )
    requireValue(
      configuration.CodeSha256 === target.codeSha256,
      `${name} alias code differs from the built zip`
    )
    requireValue(
      configuration.Environment?.Variables?.MILO_REVISION === target.sourceCommit &&
        configuration.Environment?.Variables?.MILO_CONFIGURATION_REVISION === expected.configurationRevision,
      `${name} configuration revision mismatch`
    )
  }
}

function verifyRuntimes(expected, evidence) {
  // The Code Runtime is the only AgentCore runtime; the `worker` image runs the control steps on Lambda.
  {
    const component = 'runtime'
    const target = expected[component]
    const endpoint = evidence[`${component}Endpoint`]
    const runtime = evidence[`${component}Runtime`]
    requireValue(
      target?.qualifier === 'DEFAULT' && /^[1-9][0-9]*$/.test(target.version ?? ''),
      `Invalid ${component} target`
    )
    requireValue(
      endpoint?.status === 'READY' &&
        endpoint.agentRuntimeArn === target.arn &&
        endpoint.name === target.qualifier &&
        endpoint.liveVersion === target.version &&
        (!endpoint.targetVersion || endpoint.targetVersion === target.version),
      `${component} endpoint is not READY at the expected version`
    )
    requireValue(
      runtime?.status === 'READY' &&
        runtime.agentRuntimeArn === target.arn &&
        runtime.agentRuntimeVersion === target.version,
      `${component} Runtime is not READY`
    )
    requireValue(runtime.platformVersion === 'V2', `${component} Runtime platform must be V2`)
    requireValue(
      runtime.agentRuntimeArtifact?.containerConfiguration?.containerUri ===
        `${expected.images[component].repositoryUri}:${expected.images[component].sourceCommit}`,
      `${component} image reference mismatch`
    )
    requireValue(
      runtime.environmentVariables?.MILO_REVISION === expected.images[component].sourceCommit &&
        runtime.environmentVariables?.MILO_CONFIGURATION_REVISION === undefined,
      `${component} configuration mismatch`
    )
  }
}

/**
 * The control plane without a resident process: the dispatcher pass and the conductor step run the control
 * image's exact digest at the expected versions, each its own Go command of that image, one pass at a time, and
 * the conductor state machine and the dispatcher schedule invoke exactly those aliases.
 */
function verifyControlSteps(expected, evidence) {
  const image = expected.images.worker
  for (const [step, command] of Object.entries(CONTROL_COMMANDS)) {
    const target = expected[step]
    const alias = evidence[`${step}Alias`]
    const fn = evidence[`${step}Function`]
    requireValue(
      alias?.AliasArn === target?.aliasArn &&
        alias.FunctionVersion === target.version &&
        /^[1-9][0-9]*$/.test(alias.FunctionVersion),
      `${step} alias/version mismatch`
    )
    requireValue(
      fn?.Configuration?.Version === alias.FunctionVersion &&
        fn.Configuration.State === 'Active' &&
        fn.Configuration.LastUpdateStatus === 'Successful' &&
        same(fn.Configuration.Architectures, ['arm64']),
      `${step} Lambda is not ready`
    )
    requireValue(
      fn.Configuration.PackageType === 'Image' &&
        fn.Code?.ResolvedImageUri === `${image.repositoryUri}@${image.manifestDigest}`,
      `${step} image digest mismatch`
    )
    // Its entry is its own Go command of the image, with nothing in front of it.
    const config = fn.Configuration.ImageConfigResponse?.ImageConfig
    requireValue(
      same(config?.Command, [command]) && !config.EntryPoint?.length,
      `${step} does not run its Go command`
    )
    const variables = fn.Configuration.Environment?.Variables
    requireValue(
      variables?.MILO_REVISION === image.sourceCommit &&
        variables.MILO_CONFIGURATION_REVISION === expected.configurationRevision &&
        variables.MILO_CONDUCTOR_STATE_MACHINE_ARN === expected.stateMachine?.arn,
      `${step} configuration mismatch`
    )
  }
  requireValue(
    evidence.dispatcherFunction.Concurrency?.ReservedConcurrentExecutions === 1,
    'The dispatcher must run one pass at a time'
  )
  const machine = evidence.stateMachine
  requireValue(
    machine?.stateMachineArn === expected.stateMachine.arn &&
      machine.type === 'STANDARD' &&
      machine.status === 'ACTIVE' &&
      machine.roleArn === expected.stateMachine.roleArn,
    'Conductor state machine mismatch'
  )
  requireValue(
    document(machine.definition)?.States?.Step?.Parameters?.FunctionName === expected.conductorStep.aliasArn,
    'Conductor state machine does not invoke the conductor step alias'
  )
  const schedule = evidence.schedule
  requireValue(
    schedule?.Name === expected.schedule?.name &&
      schedule.GroupName === expected.schedule.group &&
      schedule.State === 'ENABLED' &&
      schedule.ScheduleExpression === 'rate(1 minute)' &&
      schedule.Target?.Arn === expected.dispatcher.aliasArn &&
      schedule.Target.RoleArn === expected.schedule.roleArn,
    'Dispatcher schedule mismatch'
  )
  // Each pass is told the instant it was scheduled for, so it hands over before the next scheduled one.
  requireValue(
    same(parsed(schedule.Target.Input), SCHEDULED_INPUT),
    'The dispatcher schedule must pass each pass the instant it was scheduled for'
  )
  // A committed change runs a pass of one tick through the conductor step, by one enabled rule on the default bus
  // that matches only this installation's announcements: another installation in the account and Region puts
  // the same source and type on the same bus, naming its own namespace.
  const rule = evidence.announcementRule
  const pattern = document(rule?.EventPattern ?? 'null')
  const namespace = expected.announcementRule?.namespace
  requireValue(typeof namespace === 'string' && namespace !== '', 'Invalid release expectation')
  requireValue(
    rule?.Name === expected.announcementRule?.name &&
      rule.State === 'ENABLED' &&
      (rule.EventBusName ?? 'default') === 'default' &&
      same(pattern?.source, [CONTROL_EVENT_SOURCE]) &&
      same(pattern?.['detail-type'], [CONTROL_EVENT_TYPE]) &&
      same(pattern?.detail, { namespace: [namespace] }) &&
      Object.keys(pattern ?? {}).length === 3,
    "The change announcement rule does not match only this installation's control announcement"
  )
  requireValue(
    notifies(expected, evidence.announcementTargets?.Targets),
    'The change announcement must run its tick through the conductor step alias only'
  )
  // Only the schedule starts the dispatcher, which runs one scheduled pass at a time.
  requireValue(
    same(evidence.dispatcherRuleNames?.RuleNames, []),
    'No event rule may start the dispatcher: only its schedule does'
  )
  verifyConductorEnd(expected, evidence)
}

/**
 * Whether `targets` are exactly the conductor step alias, retried twice within a minute, as each notification
 * rule's must be: serving a notification again changes nothing, and serving it later than that no longer helps.
 */
function notifies(expected, targets) {
  return (
    Array.isArray(targets) &&
    targets.length === 1 &&
    targets[0].Arn === expected.conductorStep.aliasArn &&
    same(
      {
        MaximumRetryAttempts: targets[0].RetryPolicy?.MaximumRetryAttempts,
        MaximumEventAgeInSeconds: targets[0].RetryPolicy?.MaximumEventAgeInSeconds,
      },
      NOTIFIED_RETRY
    )
  )
}

/**
 * The conductor-end rule's name, as the rules that name the conductor step alias as their target answer it: the
 * one of them that is not the change announcement rule. Null unless exactly one such other rule is listed.
 */
function conductorEndRuleName(expected, observed) {
  const names = observed?.conductorStepRuleNames?.RuleNames
  if (!Array.isArray(names)) return null
  const others = names.filter((name) => name !== expected.announcementRule?.name)
  return others.length === 1 && typeof others[0] === 'string' ? others[0] : null
}

/**
 * The end of a conductor execution is recorded, and judged and dispatched with, through the conductor step: of
 * the rules on the default bus that name the conductor step alias as their target, one is the change
 * announcement and exactly one other is the conductor-end rule, enabled and matching only the conductor state
 * machine's executions ending (succeeded, failed, timed out or aborted). Its targets, read by the name that list
 * gives it, are exactly the conductor step alias, retried twice within a minute. No rule name is expected.
 */
function verifyConductorEnd(expected, evidence) {
  const names = evidence.conductorStepRuleNames?.RuleNames
  const rules = evidence.defaultBusRules?.Rules
  requireValue(
    Array.isArray(names) && Array.isArray(rules),
    'The rules that invoke the conductor step alias are not observed'
  )
  const others = names.filter((name) => name !== expected.announcementRule?.name)
  requireValue(
    others.length === names.length - 1 && others.length > 0,
    'The conductor-end rule and the change announcement must be the rules that invoke the conductor step'
  )
  requireValue(
    others.length === 1,
    'Only the conductor-end rule and the change announcement may invoke the conductor step'
  )
  const rule = rules.find((item) => item.Name === others[0])
  requireValue(rule, 'The conductor-end rule is not observed on the default bus')
  const pattern = document(rule.EventPattern ?? 'null')
  const detail = pattern?.detail
  requireValue(
    rule.State === 'ENABLED' &&
      (rule.EventBusName ?? 'default') === 'default' &&
      same(pattern?.source, [CONDUCTOR_ENDED.source]) &&
      same(pattern?.['detail-type'], [CONDUCTOR_ENDED.type]) &&
      Object.keys(pattern ?? {}).length === 3 &&
      same(detail?.stateMachineArn, [expected.stateMachine.arn]) &&
      Array.isArray(detail?.status) &&
      same([...detail.status].sort(), CONDUCTOR_ENDED.statuses) &&
      Object.keys(detail ?? {}).length === 2,
    'The conductor-end rule must match the conductor state machine’s execution ends only'
  )
  requireValue(
    notifies(expected, evidence.conductorEndTargets?.Targets),
    'The conductor-end rule must record the end through the conductor step alias only'
  )
}

/** The Function URL origin of the distribution's API paths: the origin whose domain is the alias URL's host. */
function apiOrigin(distribution, functionUrl) {
  let host = null
  try {
    host = new URL(functionUrl).host
  } catch {
    return null
  }
  return (
    distribution?.DistributionConfig?.Origins?.Items?.find((origin) => origin.DomainName === host) ?? null
  )
}

/**
 * The public entry: the distribution carries the Edge stack's CloudFront web ACL, its `/api` paths reach the API
 * alias's IAM-authenticated, streaming Function URL through an Origin Access Control that always signs, with no
 * edge function, and only that distribution may invoke the alias, through the URL.
 */
function verifyIngress(expected, evidence) {
  const { distributionId, webAclArn } = expected.ingress ?? {}
  requireValue(
    /^[A-Z0-9]+$/.test(distributionId ?? '') &&
      /^arn:aws[a-z-]*:wafv2:us-east-1:\d{12}:global\/webacl\/[^/]+\/[^/]+$/.test(webAclArn ?? ''),
    'Invalid ingress expectation'
  )
  const url = evidence.goApiUrl
  requireValue(
    url?.FunctionArn === expected.goApi.aliasArn &&
      url.AuthType === 'AWS_IAM' &&
      url.InvokeMode === 'RESPONSE_STREAM' &&
      /^https:\/\/[a-z0-9]+\.lambda-url\.[a-z0-9-]+\.on\.aws\/$/.test(url.FunctionUrl ?? ''),
    'The API alias Function URL must authenticate with IAM and stream'
  )
  const config = evidence.distribution?.DistributionConfig
  requireValue(config?.WebACLId === webAclArn, 'The distribution must carry the Edge web ACL')
  const origin = apiOrigin(evidence.distribution, url.FunctionUrl)
  requireValue(
    origin?.OriginAccessControlId &&
      !origin.OriginPath &&
      origin.CustomOriginConfig?.OriginProtocolPolicy === 'https-only',
    'The Function URL origin must be signed through Origin Access Control over HTTPS'
  )
  const behaviors = config.CacheBehaviors?.Items ?? []
  requireValue(
    ['/api', '/api/*'].every((path) =>
      behaviors.some(
        (behavior) =>
          behavior.PathPattern === path &&
          behavior.TargetOriginId === origin.Id &&
          !behavior.LambdaFunctionAssociations?.Quantity
      )
    ),
    'The API paths must reach the Function URL origin with no edge function'
  )
  const access = evidence.apiOriginAccess?.OriginAccessControl
  requireValue(
    access?.Id === origin.OriginAccessControlId &&
      access.OriginAccessControlConfig?.OriginAccessControlOriginType === 'lambda' &&
      access.OriginAccessControlConfig.SigningBehavior === 'always' &&
      access.OriginAccessControlConfig.SigningProtocol === 'sigv4',
    'The API origin access control must always sign Lambda requests with SigV4'
  )
  const distributionArn = `arn:aws:cloudfront::${expected.account}:distribution/${distributionId}`
  const grants =
    document(evidence.goApiLambdaPolicy?.Policy)?.Statement?.filter(
      (statement) => statement.Effect === 'Allow'
    ) ?? []
  const granted = (action, condition) =>
    grants.some(
      (statement) =>
        statement.Action === action &&
        statement.Principal?.Service === 'cloudfront.amazonaws.com' &&
        statement.Resource === expected.goApi.aliasArn &&
        statement.Condition?.ArnLike?.['AWS:SourceArn'] === distributionArn &&
        condition(statement.Condition)
    )
  requireValue(
    grants.length === 2 &&
      granted(
        'lambda:InvokeFunctionUrl',
        (c) => c.StringEquals?.['lambda:FunctionUrlAuthType'] === 'AWS_IAM'
      ) &&
      granted('lambda:InvokeFunction', (c) => String(c.Bool?.['lambda:InvokedViaFunctionUrl']) === 'true'),
    'Distribution-scoped alias invocation permission missing or broadened'
  )
  requireValue(evidence.waf?.WebACL?.ARN === webAclArn, 'CloudFront web ACL mismatch')
  requireValue(
    evidence.waf.WebACL.Rules?.some(
      (rule) => rule.OverrideAction?.None && rule.Statement?.ManagedRuleGroupStatement?.VendorName === 'AWS'
    ),
    'No blocking managed WAF rules observed'
  )
}

function verifyExecutionRoles(expected, evidence) {
  const allowedCode = new Set([
    'ecr:GetAuthorizationToken',
    'ecr:BatchGetImage',
    'ecr:GetDownloadUrlForLayer',
    'ecr:BatchCheckLayerAvailability',
    'logs:CreateLogGroup',
    'logs:CreateLogStream',
    'logs:DescribeLogStreams',
    'logs:PutLogEvents',
    'bedrock:InvokeModel',
    'bedrock:InvokeModelWithResponseStream',
    'bedrock:GetInferenceProfile',
  ])
  const model = expected.model
  requireValue(
    OPENAI_PROFILE.test(model?.id ?? '') &&
      evidence.runtimeRuntime.environmentVariables?.MILO_MODEL === model.id &&
      evidence.runtimeRuntime.environmentVariables?.MILO_MODEL_PROVIDER === 'bedrock-runtime',
    'Bedrock model identity mismatch'
  )
  const modelResources = bedrockResources(model)
  // The state machine and the schedule may each invoke exactly one alias and nothing else.
  const invokers = {
    conductorMachine: { roleArn: evidence.stateMachine.roleArn, alias: expected.conductorStep.aliasArn },
    dispatchSchedule: { roleArn: evidence.schedule.Target.RoleArn, alias: expected.dispatcher.aliasArn },
  }
  verifyControlRole(expected, evidence)
  for (const role of ['conductorMachine', 'dispatchSchedule', 'codeRuntime']) {
    const proof = evidence.roles?.[role]
    requireValue(
      proof && proof.attachedManagedPolicies?.length === 0 && proof.inlinePolicies?.length > 0,
      `Complete inline-only role evidence required: ${role}`
    )
    const executionRole = role === 'codeRuntime' ? evidence.runtimeRuntime.roleArn : invokers[role].roleArn
    requireValue(proof.roleArn === executionRole, `Policy evidence is not for the execution role: ${role}`)
    for (const policy of proof.inlinePolicies)
      for (const statement of document(policy).Statement ?? []) {
        if (statement.Effect !== 'Allow') continue
        for (const action of array(statement.Action)) {
          if (role !== 'codeRuntime') {
            requireValue(action === 'lambda:InvokeFunction', `${role} may only invoke its control step`)
            requireValue(
              array(statement.Resource).every((resource) => resource === invokers[role].alias),
              `${role} invocation is not scoped to its alias`
            )
          } else {
            requireValue(allowedCode.has(action), 'Code Runtime has general data or invocation authority')
            if (action.startsWith('bedrock:'))
              requireValue(
                array(statement.Resource).every((resource) =>
                  action === 'bedrock:GetInferenceProfile'
                    ? resource === model.inferenceProfileArn
                    : modelResources.has(resource)
                ),
                'Code Runtime Bedrock access is not scoped to the selected model'
              )
            if (action !== 'ecr:GetAuthorizationToken')
              requireValue(
                array(statement.Resource).every((resource) => resource !== '*'),
                'Code Runtime has an unscoped grant'
              )
          }
        }
      }
  }
}

/**
 * The exact Bedrock resources a model's grant may name: its inference profile, the foundation models behind it
 * and the default project.
 */
function bedrockResources(model) {
  requireValue(
    typeof model.inferenceProfileArn === 'string' &&
      model.inferenceProfileArn.endsWith('/' + model.id) &&
      Array.isArray(model.foundationModelArns) &&
      model.foundationModelArns.length > 0 &&
      model.foundationModelArns.every(
        (arn) => arn.split(':foundation-model/')[1] === model.id.slice(model.id.indexOf('.') + 1)
      ) &&
      typeof model.projectArn === 'string' &&
      model.projectArn.endsWith(':project/default'),
    'Exact Bedrock resource evidence required'
  )
  return new Set([model.inferenceProfileArn, ...model.foundationModelArns, model.projectArn])
}
/**
 * The control steps' role. It holds the canonical store's authority by design, so only its reach outside
 * Milo's own data is checked: it may call and stop exactly the Code Runtime and read exactly its record, and it
 * calls no model — a ticket's review is its analysis in a runtime session.
 */
function verifyControlRole(expected, evidence) {
  const proof = evidence.roles?.controlSteps
  requireValue(
    proof && proof.attachedManagedPolicies?.length === 0 && proof.inlinePolicies?.length > 0,
    'Complete inline-only role evidence required: controlSteps'
  )
  for (const step of ['dispatcher', 'conductorStep'])
    requireValue(
      evidence[`${step}Function`]?.Configuration?.Role === proof.roleArn,
      `Policy evidence is not for the execution role: ${step}`
    )
  const runtime = [expected.runtime.arn, `${expected.runtime.arn}/runtime-endpoint/DEFAULT`]
  const record = /^arn:aws:ssm:[a-z0-9-]+:\d{12}:parameter\/[A-Za-z0-9_.-]+\/runtime\/code-arn$/
  for (const policy of proof.inlinePolicies)
    for (const statement of document(policy).Statement ?? []) {
      if (statement.Effect !== 'Allow') continue
      for (const action of array(statement.Action)) {
        requireValue(!action.includes('*'), 'Control steps have a wildcard action')
        if (action.startsWith('bedrock-agentcore:'))
          requireValue(
            ['bedrock-agentcore:InvokeAgentRuntime', 'bedrock-agentcore:StopRuntimeSession'].includes(
              action
            ) && array(statement.Resource).every((resource) => runtime.includes(resource)),
            'Control steps Runtime access is not scoped to the Code Runtime'
          )
        if (action.startsWith('ssm:'))
          requireValue(
            action === 'ssm:GetParameter' &&
              array(statement.Resource).every((resource) => record.test(resource)),
            'Control steps may only read the Code Runtime record'
          )
        requireValue(!action.startsWith('bedrock:'), 'Control steps may not call a Bedrock model')
      }
    }
}

/** The first list a list response holds, whatever its key: the CLI's response shape is not pinned here. */
const listed = (value) => Object.values(value ?? {}).find(Array.isArray) ?? []
const field = (entry, names) => names.map((name) => entry?.[name]).find((item) => typeof item === 'string')

/**
 * Traces reach CloudWatch through Transaction Search, and the spans log group deletes them within 90 days: the
 * installation creates the group with 90 days, and an existing shared group must keep 1 to 90 days. The
 * operating Region holds the installation's active CloudWatch Omni space. Supplied evidence only.
 */
function verifyObservability(expected, evidence) {
  const space = expected.observability?.spaceName
  requireValue(
    typeof space === 'string' && /^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$/.test(space),
    'The installation Omni space name is required'
  )
  const destination = evidence.traceSegmentDestination
  requireValue(
    destination?.Destination === 'CloudWatchLogs' && destination.Status === 'ACTIVE',
    'Transaction Search is not active: trace segments must go to CloudWatch Logs'
  )
  const spans = (evidence.spansLogGroup?.logGroups ?? []).filter(
    (group) => group.logGroupName === 'aws/spans'
  )
  requireValue(
    spans.length === 1 &&
      Number.isInteger(spans[0].retentionInDays) &&
      spans[0].retentionInDays >= 1 &&
      spans[0].retentionInDays <= 90,
    'The spans log group must exist and delete spans within 1 to 90 days'
  )
  const scope = `:${expected.region}:${expected.account}:`
  const found = listed(evidence.omniSpaces).filter(
    (entry) => field(entry, ['name', 'spaceName', 'Name']) === space
  )
  requireValue(found.length === 1, 'The installation Omni space is missing in the operating Region')
  const arn = field(found[0], ['arn', 'spaceArn', 'Arn'])
  const status = field(found[0], ['status', 'state', 'Status', 'State'])
  requireValue(
    typeof arn === 'string' && arn.includes(scope),
    'The Omni space is not in the operating Region and account'
  )
  requireValue(
    status === undefined || /^(ACTIVE|AVAILABLE|READY)$/i.test(status),
    'The Omni space is not active'
  )
}

function verifyRetainedData(expected, evidence) {
  requireValue(Array.isArray(expected.retainedData), 'Explicit retained-data inventory is required')
  for (const target of expected.retainedData) {
    requireValue(
      ['existing-retained', 'new'].includes(target.disposition),
      'Data disposition must be explicit'
    )
    const observed = evidence.data?.find(
      (item) => item.stack === target.stack && item.logicalId === target.logicalId
    )
    requireValue(
      observed?.after?.physicalId && RETAINED_ON_DELETE.has(observed.after.retention),
      'Missing retained data observation'
    )
    if (target.disposition === 'existing-retained')
      requireValue(
        observed.before?.physicalId === observed.after.physicalId &&
          observed.before.physicalId === target.physicalId,
        'Existing retained data was replaced or not observed'
      )
    else
      requireValue(!observed.before?.physicalId, 'A new resource must not hide an existing resource identity')
  }
}

/**
 * The explicit read-only commands whose answers make up the evidence, each with the file it is saved to. No
 * generated command is evaluated or executed. The conductor-end rule's targets are read by the name that the
 * rules invoking the conductor step answer, so that command is listed once `observed` holds their answer
 * (`conductorStepRuleNames`), and the API origin's access control by the ID the distribution and the alias URL
 * answer (`distribution`, `goApiUrl`): run the listed commands, then list again with what they answered.
 */
export function operatorCommands(expected, observed = {}) {
  const commands = []
  const add = (file, service, operation, args) =>
    commands.push({
      file,
      argv: ['aws', '--region', expected.region, service, operation, ...args, '--output', 'json'],
    })
  for (const key of Object.keys(ZIP_FUNCTIONS)) {
    const target = expected[key]
    const name = target.aliasArn.slice(0, target.aliasArn.lastIndexOf(':'))
    add(`${key}Alias.json`, 'lambda', 'get-alias', ['--function-name', name, '--name', 'live'])
    add(`${key}Function.json`, 'lambda', 'get-function', [
      '--function-name',
      name,
      '--qualifier',
      target.version,
    ])
  }
  const goFunctionArn = expected.goApi.aliasArn.slice(0, expected.goApi.aliasArn.lastIndexOf(':'))
  add('goApiLambdaPolicy.json', 'lambda', 'get-policy', [
    '--function-name',
    goFunctionArn,
    '--qualifier',
    'live',
  ])
  {
    const component = 'runtime'
    const target = expected[component]
    const id = target.arn.split('/')[1]
    add(`${component}Endpoint.json`, 'bedrock-agentcore-control', 'get-agent-runtime-endpoint', [
      '--agent-runtime-id',
      id,
      '--endpoint-name',
      'DEFAULT',
    ])
    add(`${component}Runtime.json`, 'bedrock-agentcore-control', 'get-agent-runtime', [
      '--agent-runtime-id',
      id,
      '--agent-runtime-version',
      target.version,
    ])
  }
  for (const component of IMAGES) {
    const image = expected.images[component]
    const repository = image.repositoryUri.slice(image.repositoryUri.indexOf('/') + 1)
    add(`${component}Repository.json`, 'ecr', 'describe-repositories', ['--repository-names', repository])
    add(`${component}Image.json`, 'ecr', 'batch-get-image', [
      '--repository-name',
      repository,
      '--image-ids',
      `imageDigest=${image.manifestDigest}`,
    ])
    add(`${component}ImageTag.json`, 'ecr', 'describe-images', [
      '--repository-name',
      repository,
      '--image-ids',
      `imageTag=${image.sourceCommit}`,
    ])
  }
  add('goApiUrl.json', 'lambda', 'get-function-url-config', [
    '--function-name',
    goFunctionArn,
    '--qualifier',
    'live',
  ])
  // CloudFront and its web ACLs are global; their API is in us-east-1.
  const global = (file, service, operation, args) =>
    commands.push({
      file,
      argv: ['aws', '--region', 'us-east-1', service, operation, ...args, '--output', 'json'],
    })
  global('distribution.json', 'cloudfront', 'get-distribution-config', [
    '--id',
    expected.ingress.distributionId,
  ])
  const access = apiOrigin(observed?.distribution, observed?.goApiUrl?.FunctionUrl)?.OriginAccessControlId
  if (access) global('apiOriginAccess.json', 'cloudfront', 'get-origin-access-control', ['--id', access])
  const [webAclName, webAclId] = expected.ingress.webAclArn.split('/').slice(-2)
  global('waf.json', 'wafv2', 'get-web-acl', [
    '--scope',
    'CLOUDFRONT',
    '--name',
    webAclName,
    '--id',
    webAclId,
  ])
  for (const step of Object.keys(CONTROL_COMMANDS)) {
    const target = expected[step]
    const name = target.aliasArn.slice(0, target.aliasArn.lastIndexOf(':'))
    add(`${step}Alias.json`, 'lambda', 'get-alias', ['--function-name', name, '--name', 'live'])
    add(`${step}Function.json`, 'lambda', 'get-function', [
      '--function-name',
      name,
      '--qualifier',
      target.version,
    ])
  }
  add('stateMachine.json', 'stepfunctions', 'describe-state-machine', [
    '--state-machine-arn',
    expected.stateMachine.arn,
  ])
  add('schedule.json', 'scheduler', 'get-schedule', [
    '--name',
    expected.schedule.name,
    '--group-name',
    expected.schedule.group,
  ])
  add('announcementRule.json', 'events', 'describe-rule', ['--name', expected.announcementRule.name])
  add('announcementTargets.json', 'events', 'list-targets-by-rule', [
    '--rule',
    expected.announcementRule.name,
  ])
  // No rule names the dispatcher alias; the conductor-end rule is found among those naming the conductor step.
  add('dispatcherRuleNames.json', 'events', 'list-rule-names-by-target', [
    '--target-arn',
    expected.dispatcher.aliasArn,
  ])
  add('defaultBusRules.json', 'events', 'list-rules', ['--event-bus-name', 'default'])
  const conductorEnd = conductorEndRuleName(expected, observed)
  if (conductorEnd)
    add('conductorEndTargets.json', 'events', 'list-targets-by-rule', ['--rule', conductorEnd])
  add('conductorStepRuleNames.json', 'events', 'list-rule-names-by-target', [
    '--target-arn',
    expected.conductorStep.aliasArn,
  ])
  for (const [role, arn] of Object.entries(expected.roleArns ?? {})) {
    const name = arn.slice(arn.lastIndexOf('/') + 1)
    add(`${role}InlinePolicyNames.json`, 'iam', 'list-role-policies', ['--role-name', name])
    add(`${role}ManagedPolicies.json`, 'iam', 'list-attached-role-policies', ['--role-name', name])
    for (const policy of expected.inlinePolicyNames?.[role] ?? [])
      add(`${role}-${policy}.json`, 'iam', 'get-role-policy', ['--role-name', name, '--policy-name', policy])
  }
  // Observability: Transaction Search's destination, the spans log group and the Region's Omni spaces.
  add('traceSegmentDestination.json', 'xray', 'get-trace-segment-destination', [])
  add('spansLogGroup.json', 'logs', 'describe-log-groups', ['--log-group-name-prefix', 'aws/spans'])
  add('omniSpaces.json', 'cloudwatchomni', 'list-spaces', [])
  for (const stack of new Set((expected.retainedData ?? []).map((target) => target.stack))) {
    add(`${stack}-resources.json`, 'cloudformation', 'describe-stack-resources', ['--stack-name', stack])
    add(`${stack}-template.json`, 'cloudformation', 'get-template', [
      '--stack-name',
      stack,
      '--template-stage',
      'Original',
    ])
  }
  return commands
}

main(import.meta.url, (argv) => {
  const args = options(argv, ['expected'])
  const expected = json(args.expected)
  if (args.commands === 'true')
    console.log(JSON.stringify(operatorCommands(expected, args.evidence ? json(args.evidence) : {}), null, 2))
  else {
    requireValue(args.evidence, 'Use --evidence file or --commands true')
    console.log(JSON.stringify(verifyRelease(expected, json(args.evidence)), null, 2))
  }
})
