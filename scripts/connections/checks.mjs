// The connections between the installed services, each used the way Milo uses it: what the browser, a schedule, an
// event or a role reaches, and what must stay closed. They check the wiring, not Milo's features.
import { randomUUID } from 'node:crypto'
import { readFileSync, writeFileSync } from 'node:fs'
import { request } from 'node:https'
import { join } from 'node:path'
import { requireValue } from '../cloud/common.mjs'
import { clients, pause } from '../cloud/deploy/shell.mjs'

/** The page the test puts in the place of the user's screen. */
export const PAGE = '<!doctype html><title>Milo connection test</title>'
/**
 * An event reaches its function within this many seconds, or the connection is broken. The schedule's comes once a
 * minute, so the wait is longer than that.
 */
const ARRIVES = 120

/**
 * One HTTPS request to the emulator, trusting its certificate only; redirects are not followed. It names a user
 * agent, as a browser does: the web ACL blocks a request without one.
 */
function get(url, ca, headers = {}) {
  return new Promise((done, fail) => {
    const sent = { 'user-agent': 'milo-connection-test', ...headers }
    const call = request(url, { ca, headers: sent, timeout: 60_000 }, (response) => {
      const chunks = []
      response.on('data', (chunk) => chunks.push(chunk))
      response.on('error', fail)
      response.on('end', () =>
        done({
          status: response.statusCode,
          headers: response.headers,
          body: Buffer.concat(chunks).toString('utf8'),
        })
      )
    })
    call.on('timeout', () => call.destroy(new Error(`${url} did not answer`)))
    call.on('error', fail)
    call.end()
  })
}

const expectStatus = (answer, status, what) =>
  requireValue(
    answer.status === status,
    `${what} answered ${answer.status} instead of ${status}: ${answer.body.slice(0, 300)}`
  )

/** The environment of a function and the calls of its role, with the credentials the function runs with. */
async function roleOf({ emulator, relay }, { name }) {
  const environment = await relay.environment(name, ARRIVES)
  requireValue(environment, `${name} was not invoked within ${ARRIVES} seconds, so its role is not known`)
  const { aws } = clients({
    ...emulator.environment,
    AWS_ACCESS_KEY_ID: environment.AWS_ACCESS_KEY_ID,
    AWS_SECRET_ACCESS_KEY: environment.AWS_SECRET_ACCESS_KEY,
    AWS_SESSION_TOKEN: environment.AWS_SESSION_TOKEN,
  })
  return { environment, aws }
}

/** The first answer of `read` that is not null, waiting for it up to `seconds`. */
async function eventually(read, seconds, message) {
  const deadline = Date.now() + seconds * 1000
  for (;;) {
    const found = await read()
    if (found) return found
    requireValue(Date.now() < deadline, message)
    await pause(500)
  }
}

/** The exchange an event had with Milo's executable, which must have answered without a failure. */
async function served(relay, name, match, what) {
  const exchange = await relay.exchange(name, match, ARRIVES)
  requireValue(exchange, `${name} received no ${what} within ${ARRIVES} seconds`)
  requireValue(
    !exchange.failed,
    `${name} failed on ${what}: ${JSON.stringify(exchange.answer)}\n${relay.logs(name).slice(-2000)}`
  )
  return exchange.answer
}

/**
 * Every check by the connection it names. `run` receives the installation (see scripts/connections.mjs): the
 * emulator, its `aws` client, both stacks' outputs, the functions' names and the relay.
 */
export const CHECKS = [
  {
    connection: "CloudFront → bucket of the user's screen",
    async run({ platform, ca }) {
      for (const path of ['/', '/requests/1']) {
        const answer = await get(platform.PublicUrl + path, ca)
        expectStatus(answer, 200, path)
        requireValue(answer.body === PAGE, `${path} did not answer the page put there`)
      }
    },
  },
  {
    connection: "the screen's bucket is closed to everyone else",
    async run({ emulator, platform, ca }) {
      expectStatus(
        await get(`${emulator.endpoint}/${platform.WebBucket}/index.html`, ca),
        403,
        'An anonymous read of the bucket'
      )
    },
  },
  {
    connection: 'web ACL → CloudFront',
    async run({ platform, ca }) {
      expectStatus(
        await get(`${platform.PublicUrl}/?file=../../etc/passwd`, ca),
        403,
        'A request for a local file'
      )
    },
  },
  {
    connection: 'CloudFront → Function URL → API',
    async run({ aws, functions, platform, ca }) {
      // The emulator lets CloudFront invoke the function without the permissions AWS asks for, so they are read.
      const { Policy } = await aws(
        'lambda',
        'get-policy',
        '--function-name',
        functions.ApiFunction.name,
        '--qualifier',
        'live'
      )
      const allowed = JSON.parse(Policy)
        .Statement.filter(
          (one) =>
            one.Effect === 'Allow' &&
            one.Principal?.Service === 'cloudfront.amazonaws.com' &&
            JSON.stringify(one.Condition ?? {}).includes(`distribution/${platform.DistributionId}"`)
        )
        .map((one) => one.Action)
      for (const action of ['lambda:InvokeFunctionUrl', 'lambda:InvokeFunction'])
        requireValue(allowed.includes(action), `The distribution has no permission for ${action}`)
      const answer = await get(`${platform.PublicUrl}/api/auth/config`, ca)
      expectStatus(answer, 200, '/api/auth/config')
      requireValue(
        JSON.parse(answer.body).mode === 'cognito',
        `The API does not sign in with Cognito: ${answer.body.slice(0, 300)}`
      )
    },
  },
  {
    connection: 'API Function URL is closed to everyone else',
    async run({ aws, functions, ca }) {
      const { FunctionUrl } = await aws(
        'lambda',
        'get-function-url-config',
        '--function-name',
        functions.ApiFunction.name,
        '--qualifier',
        'live'
      )
      expectStatus(await get(`${FunctionUrl}api/auth/config`, ca), 403, 'An unsigned request')
    },
  },
  {
    connection: 'API → parameters → Cognito sign-in',
    async run({ platform, ca }) {
      const answer = await get(`${platform.PublicUrl}/api/auth/login`, ca)
      expectStatus(answer, 302, '/api/auth/login')
      const login = new URL(answer.headers.location)
      const expected = {
        address: platform.CognitoDomain,
        client: platform.CognitoClientId,
        callback: platform.PublicUrl,
      }
      const found = {
        address: login.origin,
        client: login.searchParams.get('client_id'),
        callback: new URL(login.searchParams.get('redirect_uri')).origin,
      }
      requireValue(
        JSON.stringify(found) === JSON.stringify(expected),
        `The sign-in goes to ${JSON.stringify(found)} instead of ${JSON.stringify(expected)}`
      )
    },
  },
  {
    connection: 'API → canonical table',
    async run({ platform, ca }) {
      expectStatus(
        await get(`${platform.PublicUrl}/api/session`, ca, { cookie: `milo_session=${randomUUID()}` }),
        401,
        'A session that does not exist'
      )
    },
  },
  {
    connection: 'Scheduler → dispatcher → canonical table',
    async run({ aws, relay, functions, foundation }) {
      const { name } = functions.DispatcherFunction
      const answer = await served(relay, name, (event) => event.scheduledAt, 'scheduled event')
      requireValue(answer?.status === 'dispatched', `The dispatcher answered ${JSON.stringify(answer)}`)
      const { Count } = await aws(
        'dynamodb',
        'scan',
        '--table-name',
        foundation.CanonicalTableName,
        '--select',
        'COUNT'
      )
      requireValue(Count > 0, 'The dispatcher left nothing in the canonical table')
    },
  },
  {
    connection: 'API role → EventBridge → conductor step',
    async run(installation) {
      const { relay, functions, namespace } = installation
      const role = await roleOf(installation, functions.ApiFunction)
      const sent = await role.aws(
        'events',
        'put-events',
        '--entries',
        JSON.stringify([
          {
            Source: 'milo.control',
            DetailType: 'Milo state changed',
            Detail: JSON.stringify({ version: 1, namespace }),
          },
        ])
      )
      requireValue(sent.FailedEntryCount === 0, `EventBridge refused the event: ${JSON.stringify(sent)}`)
      await served(
        relay,
        functions.ConductorStepFunction.name,
        (event) => event.source === 'milo.control',
        'change announcement'
      )
    },
  },
  {
    connection: 'dispatcher role → Step Functions → conductor step → EventBridge → conductor step',
    async run(installation) {
      const { aws, relay, functions, platform } = installation
      const { name } = functions.ConductorStepFunction
      const role = await roleOf(installation, functions.DispatcherFunction)
      const conductor = `connections-${randomUUID()}`
      const { executionArn } = await role.aws(
        'stepfunctions',
        'start-execution',
        '--state-machine-arn',
        platform.ConductorStateMachineArn,
        '--name',
        conductor,
        '--input',
        JSON.stringify({ runId: randomUUID(), conductor, loop: 0 })
      )
      const answer = await served(relay, name, (event) => event.conductor === conductor, 'step')
      requireValue(answer?.next === 'end', `A run that does not exist answered ${JSON.stringify(answer)}`)
      await eventually(
        async () => {
          const { status, cause } = await aws(
            'stepfunctions',
            'describe-execution',
            '--execution-arn',
            executionArn
          )
          requireValue(['RUNNING', 'SUCCEEDED'].includes(status), `The execution ended ${status}: ${cause}`)
          return status === 'SUCCEEDED'
        },
        ARRIVES,
        'The execution did not end'
      )
      await served(
        relay,
        name,
        (event) => event.source === 'aws.states' && event.detail?.executionArn === executionArn,
        'end of the execution'
      )
    },
  },
  {
    connection: 'API and dispatcher roles → secret and artifact bucket',
    async run(installation) {
      const { functions, foundation, work } = installation
      const body = join(work, 'artifact')
      writeFileSync(body, 'connection test')
      for (const one of [functions.ApiFunction, functions.DispatcherFunction]) {
        const { name } = one
        const { environment, aws: role } = await roleOf(installation, one)
        const { ARN } = await role(
          'secretsmanager',
          'get-secret-value',
          '--secret-id',
          environment.MILO_DATA_SECRET_ARN,
          '--query',
          '{ARN:ARN}'
        )
        requireValue(ARN === foundation.DataSecretArn, `${name} reads another secret`)
        const object = [
          '--bucket',
          environment.MILO_ARTIFACT_BUCKET,
          '--key',
          `canonical/connections/${name}`,
        ]
        await role('s3api', 'put-object', ...object, '--body', body)
        await role('s3api', 'get-object', ...object, `${body}.${name}`)
        requireValue(
          readFileSync(`${body}.${name}`, 'utf8') === 'connection test',
          `${name} did not read back the artifact it wrote`
        )
      }
    },
  },
  {
    connection: 'dispatcher role → parameter → Code Runtime',
    async run(installation) {
      const { aws, functions, platform } = installation
      const { environment, aws: role } = await roleOf(installation, functions.DispatcherFunction)
      const { Parameter } = await role(
        'ssm',
        'get-parameter',
        '--name',
        environment.MILO_RUNTIME_ARN_PARAMETER
      )
      requireValue(
        Parameter.Value === platform.CodeRuntimeArn,
        `The parameter names ${Parameter.Value} instead of ${platform.CodeRuntimeArn}`
      )
      const { status } = await aws(
        'bedrock-agentcore-control',
        'get-agent-runtime',
        '--agent-runtime-id',
        platform.CodeRuntimeArn.split('/').at(-1)
      )
      requireValue(status === 'READY', `The Code Runtime is ${status}`)
    },
  },
  {
    connection: 'alarms → notification topic',
    async run({ aws, stacks, platform }) {
      const { StackResourceSummaries } = await aws(
        'cloudformation',
        'list-stack-resources',
        '--stack-name',
        stacks.platform
      )
      const alarms = StackResourceSummaries.filter(
        (resource) => resource.ResourceType === 'AWS::CloudWatch::Alarm'
      ).map((resource) => resource.PhysicalResourceId)
      requireValue(alarms.length > 0, 'Platform installed no alarm')
      const { MetricAlarms } = await aws('cloudwatch', 'describe-alarms')
      const installed = new Map(MetricAlarms.map((alarm) => [alarm.AlarmName, alarm]))
      for (const name of alarms)
        requireValue(
          installed.get(name)?.AlarmActions.includes(platform.AlarmTopicArn),
          `The alarm ${name} does not notify the topic`
        )
      // One of them really alarms, and a subscriber of the topic receives it: one of this run, whose queue holds no
      // message of an earlier one.
      const queue = `${platform.AlarmTopicArn.split(':').at(-1)}-connection-${randomUUID().slice(0, 8)}`
      const { QueueUrl } = await aws(
        'sqs',
        'create-queue',
        '--queue-name',
        queue,
        '--attributes',
        JSON.stringify({
          Policy: JSON.stringify({
            Version: '2012-10-17',
            Statement: [
              {
                Effect: 'Allow',
                Principal: { Service: 'sns.amazonaws.com' },
                Action: 'sqs:SendMessage',
                Resource: '*',
                Condition: { ArnEquals: { 'aws:SourceArn': platform.AlarmTopicArn } },
              },
            ],
          }),
        })
      )
      const { Attributes } = await aws(
        'sqs',
        'get-queue-attributes',
        '--queue-url',
        QueueUrl,
        '--attribute-names',
        'QueueArn'
      )
      await aws(
        'sns',
        'subscribe',
        '--topic-arn',
        platform.AlarmTopicArn,
        '--protocol',
        'sqs',
        '--notification-endpoint',
        Attributes.QueueArn
      )
      const set = (state) => {
        const why = ['--state-value', state, '--state-reason', 'connection test']
        return aws('cloudwatch', 'set-alarm-state', '--alarm-name', alarms[0], ...why)
      }
      await set('ALARM')
      await eventually(
        async () =>
          (
            await aws('sqs', 'receive-message', '--queue-url', QueueUrl, '--wait-time-seconds', '2')
          )?.Messages?.some((message) => message.Body.includes(alarms[0])),
        30,
        `The topic did not deliver the alarm ${alarms[0]}`
      )
      // An installation with an alarm in ALARM takes no update.
      await set('OK')
    },
  },
]

/** Why a check failed, or null: what it threw, what the AWS CLI said included. */
export const outcome = (check) =>
  check.then(
    (failure) => failure ?? null,
    (error) => `${error.message}${error.errors ? `\n${error.errors.trim()}` : ''}`
  )

/** Run the checks side by side, report each as it ends, and answer the broken connections with their failure. */
export async function brokenConnections(checks, installation, report) {
  const results = await Promise.all(
    checks.map(async ({ connection, run }) => {
      const failure = await outcome(run(installation))
      report(connection, failure)
      return { connection, failure }
    })
  )
  return results.filter((one) => one.failure)
}

/** The command fails, naming them, when any connection is broken. */
export const requireConnections = (broken) =>
  requireValue(
    broken.length === 0,
    `${broken.length} broken: ${broken.map((one) => one.connection).join('; ')}`
  )

/**
 * The operations IAM refused, from the emulator's log, which does not name the caller: an installation whose
 * connections work has none, and code that hides a refusal shows here. Not every service of it logs them.
 */
export function refusals(log) {
  const refused = log
    .split('\n')
    .filter((line) => line.includes('iam does not allow this caller'))
    .map((line) => {
      const { fields, target } = JSON.parse(line)
      return `${fields.operation} (${target.split('::')[0]})`
    })
  return [...new Set(refused)]
}
