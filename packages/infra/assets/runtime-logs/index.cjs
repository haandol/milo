// CloudFormation custom resource: the retention of the installation's Code Runtime logs. AgentCore writes them to
// `/aws/bedrock-agentcore/runtimes/<runtime id>-<endpoint>`, creating the group on the first line with no
// retention. The groups are the installation's own (named after its runtime, never shared), so this step creates
// the default endpoint's group when it is missing and keeps every group of the runtime for the retention the
// installation's other logs use. Deleting the installation leaves them, as it leaves the Lambda logs.
const https = require('node:https')
const {
  CloudWatchLogsClient,
  CreateLogGroupCommand,
  DescribeLogGroupsCommand,
  PutRetentionPolicyCommand,
  ResourceAlreadyExistsException,
} = require('@aws-sdk/client-cloudwatch-logs')

async function keep(logs, { prefix, defaultGroup, retentionInDays }) {
  const retention = Number(retentionInDays)
  if (!prefix.startsWith('/aws/bedrock-agentcore/runtimes/') || !defaultGroup.startsWith(prefix))
    throw new Error('not a Code Runtime log group')
  try {
    await logs.send(new CreateLogGroupCommand({ logGroupName: defaultGroup }))
  } catch (error) {
    // The runtime already logged: its group is kept below like any other of the runtime's groups.
    if (!(error instanceof ResourceAlreadyExistsException)) throw error
  }
  let kept = 0
  let nextToken
  do {
    const page = await logs.send(new DescribeLogGroupsCommand({ logGroupNamePrefix: prefix, nextToken }))
    for (const group of page.logGroups ?? []) {
      if (group.retentionInDays !== retention)
        await logs.send(
          new PutRetentionPolicyCommand({ logGroupName: group.logGroupName, retentionInDays: retention })
        )
      kept++
    }
    nextToken = page.nextToken
  } while (nextToken)
  return { LogGroups: String(kept), RetentionInDays: String(retention) }
}

function respond(event, status, data, reason) {
  const body = JSON.stringify({
    Status: status,
    Reason: reason ?? 'See the function log',
    PhysicalResourceId: event.PhysicalResourceId ?? `runtime-logs-${event.LogicalResourceId}`,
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

exports.handler = async (event) => {
  // Deleting the installation, or replacing the runtime, leaves the logs kept for their retention.
  if (event.RequestType === 'Delete') return respond(event, 'SUCCESS', {})
  try {
    const logs = new CloudWatchLogsClient({ region: process.env.AWS_REGION })
    return await respond(event, 'SUCCESS', await keep(logs, event.ResourceProperties))
  } catch (error) {
    // Only the error name leaves the function; provider messages stay out of the stack events.
    return respond(event, 'FAILED', {}, `Code Runtime log retention failed: ${error?.name ?? 'Error'}`)
  }
}
