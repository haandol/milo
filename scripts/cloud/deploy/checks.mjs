// The checks of a deployment: the Code Runtime's readiness and the operating Region.
// A local Bedrock-backed installation (`bun run local:bedrock`) makes the same inference profile check.
import { readFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { requireValue } from '../common.mjs'
import { command } from './shell.mjs'

/**
 * The account's CDK environment in a Region, shared with its other applications: created only when CloudFormation
 * answers that there is none or that its creation never completed, and otherwise used as it is. A read that fails for any other reason stops the
 * command, since bootstrapping then could change an environment that exists. `app` is the synthesized assembly (the
 * CDK package's `cdk.out` by default): given the app itself, the CDK CLI would synthesize it again, which fails while
 * the CLI of another Region does the same.
 */
export async function ensureCdkEnvironment({ find, cdk, account, region, app = 'cdk.out' }) {
  const existing = await find(
    'cloudformation',
    'describe-stacks',
    '--stack-name',
    'CDKToolkit',
    '--region',
    region
  )
  if (!stackCreated(existing?.Stacks?.[0])) await cdk('bootstrap', `aws://${account}/${region}`, '--app', app)
}

/** Probe the Code Runtime at the expected revision; anything but a ready answer fails the release. */
export async function probeRuntime({ env, platform, region, revision, expectedRevision, run = command }) {
  const answer = join(tmpdir(), `milo-probe-${revision}.json`)
  await run(
    'aws',
    [
      'bedrock-agentcore',
      'invoke-agent-runtime',
      '--region',
      region,
      '--agent-runtime-arn',
      platform.CodeRuntimeArn,
      '--qualifier',
      platform.CodeRuntimeQualifier ?? 'DEFAULT',
      '--runtime-session-id',
      `milo-probe-release-${revision}`,
      '--content-type',
      'application/json',
      '--accept',
      'application/json',
      '--cli-binary-format',
      'raw-in-base64-out',
      '--payload',
      JSON.stringify({ version: 1, operation: 'probe', expectedRevision }),
      answer,
    ],
    { env }
  )
  const result = JSON.parse(readFileSync(answer, 'utf8'))
  requireValue(
    result.error === null && result.readiness?.runtime,
    `Code Runtime is not ready: ${JSON.stringify(result.failure ?? result.error)}`
  )
}

/**
 * Whether `model` is an active inference profile in `region`, read with `aws`: undefined when it is, else what
 * is missing. A read that fails names a profile these credentials cannot confirm.
 */
export async function inferenceProfileProblem({ aws, region, model }) {
  const name = `the inference profile ${model}`
  const profile = await aws(
    'bedrock',
    'get-inference-profile',
    '--inference-profile-identifier',
    model,
    '--region',
    region
  ).catch(() => undefined)
  if (!profile) return name
  return profile.status === 'ACTIVE' ? undefined : `${name} (${profile.status})`
}

/**
 * Whether the account's Lambda concurrency in the Region leaves room for the dispatcher's reservation of one:
 * undefined when it does, else what is missing. Lambda refuses a reservation that leaves fewer unreserved
 * executions than its minimum, 100 or the account's whole limit when that is lower, so a new account whose limit
 * is 10 cannot create the dispatcher. A read that fails names settings these credentials cannot confirm.
 */
function lambdaConcurrencyProblem(settings) {
  const limit = settings?.AccountLimit?.ConcurrentExecutions
  const unreserved = settings?.AccountLimit?.UnreservedConcurrentExecutions
  if (!Number.isInteger(limit) || !Number.isInteger(unreserved)) return 'the Lambda account settings'
  const minimum = Math.min(DISPATCHER_UNRESERVED_MINIMUM, limit)
  if (unreserved - DISPATCHER_RESERVATION >= minimum) return undefined
  return (
    `Lambda concurrency for the dispatcher's reservation of ${DISPATCHER_RESERVATION} ` +
    `(${unreserved} of ${limit} unreserved, Lambda keeps ${minimum}; request a higher Concurrent executions quota)`
  )
}
/** The statuses of a stack whose first creation never completed: it holds nothing that can be used. */
const NEVER_CREATED = new Set(['REVIEW_IN_PROGRESS', 'CREATE_FAILED', 'ROLLBACK_COMPLETE', 'ROLLBACK_FAILED'])
/** Whether `stack`, as `describe-stacks` answers it, or null, was created, so holds its resources. */
export const stackCreated = (stack) => Boolean(stack) && !NEVER_CREATED.has(stack.StackStatus)
/** The dispatcher's reserved concurrency (`packages/infra/src/compute.ts`). */
const DISPATCHER_RESERVATION = 1
/** The unreserved concurrency Lambda keeps in an account whose limit is at least this. */
const DISPATCHER_UNRESERVED_MINIMUM = 100

/**
 * Before anything is created, confirm that the operating Region serves what the installation needs: Amazon
 * DynamoDB, AgentCore Runtime and the work model's inference profile, and for a new installation (`installed`
 * false) Lambda concurrency for the dispatcher's reservation, which an installed Platform already holds. An
 * installation stopped here leaves nothing behind; one stopped later in an unsupported Region would leave
 * retained resources.
 */
export async function preflightRegion({ aws, region, model, installed = false }) {
  const needs = [
    ['Amazon DynamoDB', ['dynamodb', 'list-tables', '--max-items', '1']],
    ['AgentCore Runtime', ['bedrock-agentcore-control', 'list-agent-runtimes', '--max-items', '1']],
  ]
  const [answers, profile, concurrency] = await Promise.all([
    Promise.all(needs.map(([, parts]) => aws(...parts, '--region', region).catch(() => undefined))),
    inferenceProfileProblem({ aws, region, model }),
    installed
      ? undefined
      : aws('lambda', 'get-account-settings', '--region', region)
          .catch(() => undefined)
          .then(lambdaConcurrencyProblem),
  ])
  const missing = needs.filter((_, index) => answers[index] === undefined).map(([name]) => name)
  if (profile) missing.push(profile)
  if (concurrency) missing.push(concurrency)
  requireValue(
    missing.length === 0,
    `${region} cannot run this installation, or these credentials cannot confirm it: ${missing.join(', ')}. ` +
      'Choose another MILO_REGION or MILO_MODEL, or fix what is named; nothing was created.'
  )
}
