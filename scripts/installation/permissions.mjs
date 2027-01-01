// What each of an installation's roles may and may not do, asked of IAM for the installed role and the installed
// resources. The connection checks use some of these permissions; this is all of what Milo's code calls with each role,
// so that a call no test makes is not refused first on AWS, and what the contract keeps from a role
// (docs/adr/platform/runtime/0001-managed-platform.md). When code calls another action, add it here.
import { requireValue } from '../cloud/common.mjs'

/**
 * The actions the table under `heading` of the installation guide gives an operator's principal. An action without a
 * service is one of the service before it in its row; a command's option between them is none.
 */
export function documentedActions(guide, heading) {
  const start = guide.indexOf(`\n${heading}\n`)
  requireValue(start >= 0, `The installation guide has no "${heading}"`)
  const [section] = guide.slice(start + heading.length + 2).split(/\n#{1,6} /)
  const rows = section.split('\n').filter((line) => /^\| (?!-)/.test(line))
  const actions = rows.slice(1).flatMap((row) => {
    let service = ''
    const names = [...row.split('|')[2].matchAll(/`([^`]+)`/g)].map(([, name]) => name)
    return names
      .filter((name) => !name.startsWith('--'))
      .map((name) => {
        if (name.includes(':')) service = name.split(':')[0]
        return name.includes(':') ? name : `${service}:${name}`
      })
  })
  requireValue(
    actions.length > 0 && actions.every((action) => /^[a-z0-9-]+:[A-Z][A-Za-z]+$/.test(action)),
    `"${heading}" has no table of actions: ${actions.join(', ')}`
  )
  return [...new Set(actions)]
}

const READ_WRITE = ['GetItem', 'Query', 'PutItem', 'UpdateItem', 'DeleteItem', 'ConditionCheckItem'].map(
  (action) => `dynamodb:${action}`
)
const INVOKE_MODEL = ['bedrock:InvokeModel', 'bedrock:InvokeModelWithResponseStream']
const RUNTIME = ['bedrock-agentcore:InvokeAgentRuntime', 'bedrock-agentcore:StopRuntimeSession']
const WRITE_LOGS = ['logs:CreateLogStream', 'logs:PutLogEvents']
const PUSH_IMAGE = [
  'BatchCheckLayerAvailability',
  'InitiateLayerUpload',
  'UploadLayerPart',
  'CompleteLayerUpload',
  'PutImage',
  'BatchGetImage',
  'GetDownloadUrlForLayer',
].map((action) => `ecr:${action}`)
const MILO_EVENT = { 'events:source': 'milo.control' }

/** The roles that read and write the canonical table `used`, and no longer the table it took the place of. */
export const canonicalRoles = ({ ApiRoleArn, WorkerRoleArn, CanonicalTableArn: used }, replaced) =>
  [
    ['API', ApiRoleArn],
    ['control steps', WorkerRoleArn],
  ].map(([name, role]) => ({ name, role, may: [[READ_WRITE, used]], mayNot: [[READ_WRITE, replaced]] }))

/**
 * The roles of an installation, each with what it `may` and `mayNot` do: the actions, the resource and the condition
 * values the call comes with. `sourceRoles` are the roles of repositories the installation was given.
 */
export async function installationRoles({ account, tree, accountId, sourceRoles }) {
  const names = tree.stackNames(tree.DEFAULT_NAMESPACE)
  const namespace = tree.DEFAULT_NAMESPACE
  const [foundation, platform, held, used] = await Promise.all([
    account.outputs(names.foundation),
    account.outputs(names.platform),
    account.resources(names.foundation),
    account.resources(names.platform),
  ])
  const arn = (service, resource, { region = account.region, owner = accountId } = {}) =>
    `arn:aws:${service}:${region}:${owner}:${resource}`
  const role = (resources, pattern) => {
    const [, name] = Object.entries(resources).find(([id]) => pattern.test(id)) ?? []
    requireValue(name, `The installation has no role ${pattern}`)
    return `arn:aws:iam::${accountId}:role/${name}`
  }
  const artifacts = `arn:aws:s3:::${foundation.ArtifactBucket}`
  const builds = `arn:aws:s3:::${foundation.BuildSourceBucket}`
  const table = foundation.CanonicalTableArn
  const runtime = platform.CodeRuntimeArn
  const machine = platform.ConductorStateMachineArn
  const bus = arn('events', 'event-bus/default')
  const password = used.InstallationAgentPassword
  const model = tree.DEFAULT_MODEL
  const foundationModel = `foundation-model/${model.replace(/^[a-z-]+\./, '')}`
  const logs = (name) => arn('logs', `log-group:${name}:log-stream:one`)
  const lambdaLogs = (name) => logs(`/aws/lambda/${namespace}-${name}`)
  const parameter = (name) => arn('ssm', `parameter/${namespace}/${name}`)
  const telemetry = ['cloudwatch:PutMetricData', 'xray:PutTraceSegments']

  // The API and the control steps keep the canonical state, hand work to the Code Runtime and announce changes.
  const control = {
    may: [
      [READ_WRITE, table],
      [['s3:GetObject', 's3:GetObjectVersion', 's3:PutObject'], `${artifacts}/canonical/one.json`],
      // Signed for the Code Runtime, which reads its input and leaves its output with these URLs only.
      [['s3:GetObjectVersion', 's3:PutObject'], `${artifacts}/jobs/one/input.json`],
      [['s3:GetObject', 's3:PutObject'], `${artifacts}/jobs/one/output.json`],
      [['s3:ListBucket'], artifacts, { 's3:prefix': 'jobs/one/output.json' }],
      [['secretsmanager:GetSecretValue'], foundation.DataSecretArn],
      [['ssm:GetParameter'], parameter('runtime/code-arn')],
      [RUNTIME, runtime],
      [RUNTIME, `${runtime}/runtime-endpoint/${platform.CodeRuntimeQualifier}`],
      [['events:PutEvents'], bus, MILO_EVENT],
      [telemetry, '*'],
      ...sourceRoles.map((one) => [['sts:AssumeRole'], one]),
    ],
    mayNot: [
      [INVOKE_MODEL, arn('bedrock', `inference-profile/${model}`)],
      [['sts:AssumeRole'], 'arn:aws:iam::111111111111:role/not-given'],
      [['dynamodb:DeleteTable', 'dynamodb:UpdateTable', 'dynamodb:UpdateContinuousBackups'], table],
      [READ_WRITE, arn('dynamodb', 'table/another')],
      [['s3:DeleteObject', 's3:DeleteObjectVersion'], `${artifacts}/canonical/one.json`],
      [['secretsmanager:PutSecretValue', 'secretsmanager:DeleteSecret'], foundation.DataSecretArn],
      [['secretsmanager:GetSecretValue'], password],
      [RUNTIME, arn('bedrock-agentcore', 'runtime/another-0123456789')],
      [['events:PutEvents'], bus, { 'events:source': 'aws.states' }],
    ],
  }
  return [
    {
      name: 'API',
      role: foundation.ApiRoleArn,
      may: [
        ...control.may,
        [['ssm:GetParameter'], parameter('console/public-url')],
        [['ssm:GetParameter'], parameter('console/client-id')],
        [['cloudwatch:GetMetricData', 'cloudwatch:ListMetrics'], '*'],
        [WRITE_LOGS, lambdaLogs('management-api')],
      ],
      mayNot: [...control.mayNot, [['states:StartExecution', 'states:StopExecution'], machine]],
    },
    {
      name: 'control steps',
      role: foundation.WorkerRoleArn,
      may: [
        ...control.may,
        [['states:StartExecution', 'states:ListExecutions'], machine],
        [WRITE_LOGS, lambdaLogs('dispatcher')],
        [WRITE_LOGS, lambdaLogs('conductor-step')],
      ],
      mayNot: [...control.mayNot, [['cloudwatch:GetMetricData'], '*']],
    },
    {
      name: 'Code Runtime',
      role: role(held, /^CodeRuntimeRole/),
      may: [
        [INVOKE_MODEL, arn('bedrock', `inference-profile/${model}`)],
        [INVOKE_MODEL, arn('bedrock', foundationModel, { owner: '' })],
        [INVOKE_MODEL, arn('bedrock', foundationModel, { owner: '', region: '' })],
        [INVOKE_MODEL, arn('bedrock', 'project/default')],
        [['bedrock:GetInferenceProfile'], arn('bedrock', `inference-profile/${model}`)],
        [['ecr:GetAuthorizationToken'], '*'],
        [['ecr:BatchGetImage', 'ecr:GetDownloadUrlForLayer'], arn('ecr', `repository/${namespace}/runtime`)],
        [
          ['logs:CreateLogGroup', 'logs:DescribeLogStreams'],
          arn('logs', `log-group:/aws/bedrock-agentcore/runtimes/${runtime.split('/').at(-1)}-DEFAULT`),
        ],
        [WRITE_LOGS, logs(`/aws/bedrock-agentcore/runtimes/${runtime.split('/').at(-1)}-DEFAULT`)],
      ],
      // It runs untrusted repositories: a session has no identity in the canonical state or the orchestration.
      mayNot: [
        [READ_WRITE, table],
        [['states:StartExecution', 'states:StopExecution', 'states:SendTaskSuccess'], machine],
        [
          ['scheduler:CreateSchedule', 'scheduler:UpdateSchedule'],
          arn('scheduler', `schedule/${namespace}/one`),
        ],
        [['events:PutEvents'], bus, MILO_EVENT],
        ...sourceRoles.map((one) => [['sts:AssumeRole'], one]),
        [['secretsmanager:GetSecretValue'], foundation.DataSecretArn],
        [['secretsmanager:GetSecretValue'], password],
        [['s3:GetObject', 's3:PutObject'], `${artifacts}/jobs/one/output.json`],
        [INVOKE_MODEL, arn('bedrock', 'foundation-model/another.model', { owner: '' })],
        [['xray:PutTraceSegments'], '*'],
      ],
    },
    {
      name: 'image builder',
      role: role(held, /^ImageBuilderRole/),
      may: [
        [['ecr:GetAuthorizationToken'], '*'],
        [PUSH_IMAGE, arn('ecr', `repository/${namespace}/runtime`)],
        [PUSH_IMAGE, arn('ecr', `repository/${namespace}/worker`)],
        [['s3:GetObject', 's3:GetObjectVersion'], `${builds}/releases/one/context/server/Cargo.toml`],
        [['s3:GetObject', 's3:PutObject'], `${builds}/lambda/api/one.zip`],
        [['s3:GetObject', 's3:PutObject'], `${builds}/cache/one`],
        [['s3:PutObject'], `${builds}/proofs/one/two.json`],
        // Without it, a zip not built yet is refused (403) instead of missing (404).
        [['s3:ListBucket'], builds],
      ],
      mayNot: [
        [READ_WRITE, table],
        [['secretsmanager:GetSecretValue'], foundation.DataSecretArn],
        [['secretsmanager:GetSecretValue'], password],
        [['s3:PutObject'], `${artifacts}/canonical/one.json`],
        ...sourceRoles.map((one) => [['sts:AssumeRole'], one]),
      ],
    },
  ]
}

/** Ask IAM about every role and fail with each answer that is not the expected one. */
export async function checkRoles({ aws }, roles) {
  const questions = roles.flatMap(({ name, role, may, mayNot }) =>
    [...may.map((one) => [true, ...one]), ...mayNot.map((one) => [false, ...one])].map(
      ([allowed, actions, resource, context = {}]) => ({
        name,
        role,
        allowed,
        actions,
        resource,
        context,
      })
    )
  )
  const wrong = []
  const ask = async ({ name, role, allowed, actions, resource, context }) => {
    const entries = Object.entries(context).map(
      ([key, value]) => `ContextKeyName=${key},ContextKeyType=string,ContextKeyValues=${value}`
    )
    const { EvaluationResults } = await aws(
      'iam',
      'simulate-principal-policy',
      '--policy-source-arn',
      role,
      '--action-names',
      ...actions,
      '--resource-arns',
      resource,
      ...(entries.length ? ['--context-entries', ...entries] : [])
    )
    requireValue(EvaluationResults.length === actions.length, `IAM did not answer for ${actions.join(', ')}`)
    for (const { EvalActionName: action, EvalDecision: decision } of EvaluationResults)
      if ((decision === 'allowed') !== allowed)
        wrong.push(`${name} ${allowed ? 'may not' : 'may'} ${action} on ${resource} (${decision})`)
  }
  // Each question is an AWS CLI of its own.
  await Promise.all(
    Array.from({ length: 4 }, async () => {
      for (let one = questions.shift(); one; one = questions.shift()) await ask(one)
    })
  )
  requireValue(wrong.length === 0, wrong.toSorted().join('\n'))
}
