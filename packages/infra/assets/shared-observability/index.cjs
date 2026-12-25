// CloudFormation custom resource: the operating Region's shared observability, created only when missing.
// Transaction Search, its `aws/spans` log group and the Omni domain are one per account and Region and may
// already serve other systems. An existing one is used as it is: never owned, changed or deleted here.
const https = require('node:https')
const {
  CloudWatchLogsClient,
  DescribeLogGroupsCommand,
  PutResourcePolicyCommand,
  PutRetentionPolicyCommand,
} = require('@aws-sdk/client-cloudwatch-logs')
const {
  XRayClient,
  GetTraceSegmentDestinationCommand,
  UpdateIndexingRuleCommand,
  UpdateTraceSegmentDestinationCommand,
} = require('@aws-sdk/client-xray')
const {
  CloudWatchOmniClient,
  CreateDomainCommand,
  CreateSpaceCommand,
  GetDomainCommand,
  GetSpaceCommand,
  ListDomainsCommand,
  ListSpacesCommand,
} = require('@aws-sdk/client-cloudwatchomni')

const SPANS = 'aws/spans'
const SPANS_RETENTION_DAYS = 90
/** How long the step waits for X-Ray to create the spans group once it turned Transaction Search on. */
const SPANS_WAIT_MS = 60_000
const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms))

async function spansGroup(logs) {
  const found = (await logs.send(new DescribeLogGroupsCommand({ logGroupNamePrefix: SPANS }))).logGroups ?? []
  return found.find((group) => group.logGroupName === SPANS)
}

/**
 * The retention of a spans group this installation caused: names under `aws/` are reserved, so X-Ray creates the
 * group when Transaction Search is turned on, without an expiry. One that has not appeared by `deadline` is
 * reported as missing, which release verification refuses.
 */
async function retainSpans(logs, deadline) {
  while (!(await spansGroup(logs))) {
    if (Date.now() >= deadline) return 'missing'
    await sleep(5000)
  }
  await logs.send(
    new PutRetentionPolicyCommand({ logGroupName: SPANS, retentionInDays: SPANS_RETENTION_DAYS })
  )
  return SPANS_RETENTION_DAYS
}

async function transactionSearch(xray, logs, { account, region, partition }) {
  const current = await xray.send(new GetTraceSegmentDestinationCommand({}))
  if (current.Destination === 'CloudWatchLogs' && current.Status !== 'FAILED') return { enabled: false }
  // Only X-Ray of this account may write spans; the policy is added only when this installation turns it on.
  const logGroup = (name) => `arn:${partition}:logs:${region}:${account}:log-group:${name}:*`
  await logs.send(
    new PutResourcePolicyCommand({
      policyName: 'MiloTransactionSearch',
      policyDocument: JSON.stringify({
        Version: '2012-10-17',
        Statement: [
          {
            Sid: 'TransactionSearchXRayAccess',
            Effect: 'Allow',
            Principal: { Service: 'xray.amazonaws.com' },
            Action: 'logs:PutLogEvents',
            Resource: [logGroup(SPANS), logGroup('/aws/application-signals/data')],
            Condition: {
              ArnLike: { 'aws:SourceArn': `arn:${partition}:xray:${region}:${account}:*` },
              StringEquals: { 'aws:SourceAccount': account },
            },
          },
        ],
      }),
    })
  )
  await xray.send(new UpdateTraceSegmentDestinationCommand({ Destination: 'CloudWatchLogs' }))
  await xray.send(
    new UpdateIndexingRuleCommand({
      Name: 'Default',
      Rule: { Probabilistic: { DesiredSamplingPercentage: 1 } },
    })
  )
  return { enabled: true }
}

async function waitActive(read, deadline) {
  for (;;) {
    const status = await read()
    if (status === 'ACTIVE') return
    if (/FAIL|DELET/i.test(status ?? '') || Date.now() > deadline) throw new Error(`Omni status ${status}`)
    await sleep(5000)
  }
}

async function all(list) {
  const items = []
  let nextToken
  do {
    const page = await list(nextToken)
    items.push(...(page.items ?? []))
    nextToken = page.nextToken
  } while (nextToken)
  return items
}

async function omni(client, { spaceName, domainName, dataAccessRoleArn, account, region }, deadline) {
  const domains = await all((nextToken) => client.send(new ListDomainsCommand({ nextToken })))
  let domain = domains.find((item) => item.region === region)
  let domainCreated = false
  if (!domain) {
    domain = (await client.send(new CreateDomainCommand({ name: domainName, identityProviders: ['IAM'] })))
      .domain
    domainCreated = true
  }
  const domainId = domain.domainId
  await waitActive(
    async () => (await client.send(new GetDomainCommand({ domainId }))).domain?.status,
    deadline
  )
  const spaces = await all((nextToken) => client.send(new ListSpacesCommand({ domainId, nextToken })))
  // An account has one space per Region, so its existing one is used whatever its name; the domain of an
  // organization also lists the spaces of other accounts.
  let space = spaces.find((item) => item.region === region && item.ownerAccountId === account)
  let spaceCreated = false
  if (!space) {
    space = (await client.send(new CreateSpaceCommand({ name: spaceName, domainId, dataAccessRoleArn })))
      .space
    spaceCreated = true
  }
  const spaceId = space.spaceId
  await waitActive(async () => (await client.send(new GetSpaceCommand({ spaceId }))).space?.status, deadline)
  return { domainId, domainCreated, spaceId, spaceName: space.name, spaceArn: space.spaceArn, spaceCreated }
}

/** Creates what is missing and reports what it found; changes nothing that existed. */
async function ensure(properties, deadline) {
  const region = process.env.AWS_REGION
  const logs = new CloudWatchLogsClient({ region })
  // Read before Transaction Search is turned on: a group that was there is someone else's.
  const existing = await spansGroup(logs)
  const search = await transactionSearch(new XRayClient({ region }), logs, { ...properties, region })
  const created = !existing && search.enabled
  const retention = created
    ? await retainSpans(logs, Math.min(deadline, Date.now() + SPANS_WAIT_MS))
    : existing?.retentionInDays
  const space = await omni(new CloudWatchOmniClient({ region }), { ...properties, region }, deadline)
  return {
    SpansCreated: String(created),
    SpansRetentionInDays: String(retention ?? (existing ? 'never' : 'missing')),
    TransactionSearchEnabled: String(search.enabled),
    DomainId: space.domainId,
    DomainCreated: String(space.domainCreated),
    SpaceId: space.spaceId,
    SpaceName: space.spaceName,
    SpaceArn: space.spaceArn ?? '',
    SpaceCreated: String(space.spaceCreated),
  }
}

function respond(event, status, data, reason) {
  const body = JSON.stringify({
    Status: status,
    Reason: reason ?? 'See the function log',
    PhysicalResourceId: event.PhysicalResourceId ?? `shared-observability-${event.LogicalResourceId}`,
    StackId: event.StackId,
    RequestId: event.RequestId,
    LogicalResourceId: event.LogicalResourceId,
    Data: data,
  })
  return new Promise((resolve, reject) => {
    const request = https.request(
      event.ResponseURL,
      { method: 'PUT', headers: { 'content-type': '', 'content-length': Buffer.byteLength(body) } },
      (response) => {
        response.resume()
        response.on('end', resolve)
      }
    )
    request.on('error', reject)
    request.end(body)
  })
}

exports.handler = async (event, context) => {
  // Deleting the installation leaves every shared resource in place, whoever created it.
  if (event.RequestType === 'Delete') return respond(event, 'SUCCESS', {})
  try {
    const deadline = Date.now() + context.getRemainingTimeInMillis() - 30_000
    return await respond(event, 'SUCCESS', await ensure(event.ResourceProperties, deadline))
  } catch (error) {
    // Only the error name leaves the function; provider messages stay out of the stack events.
    return respond(event, 'FAILED', {}, `Shared observability failed: ${error?.name ?? 'Error'}`)
  }
}
