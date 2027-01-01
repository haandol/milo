// The code of the functions the connection test adds to its copy of the templates. AWS Emulator runs Node.js and
// Python functions only, and gives them no network but its own services.

/** The prefix of the queues between the functions and the relay (see ./relay.mjs). */
export const QUEUES = 'milo-connections'

/**
 * A stand-in for one of Milo's functions: it sends its event and its environment, the role's credentials included,
 * to the relay, which runs the function's executable with them, and answers what that answered. `streaming` is the
 * API's: it answers in the HTTP integration response stream format, whose bytes pass through as they are.
 */
export function forwarding(streaming) {
  return `const { randomUUID } = require('node:crypto')
const { SQSClient, GetQueueUrlCommand, SendMessageCommand, ReceiveMessageCommand, DeleteMessageCommand,
  ChangeMessageVisibilityCommand } = require('@aws-sdk/client-sqs')
const sqs = new SQSClient()
const queue = async (kind) => (await sqs.send(new GetQueueUrlCommand({
  QueueName: '${QUEUES}-' + process.env.AWS_LAMBDA_FUNCTION_NAME + '-' + kind }))).QueueUrl
async function forward(event) {
  const id = randomUUID()
  const [requests, replies] = await Promise.all([queue('requests'), queue('replies')])
  await sqs.send(new SendMessageCommand({ QueueUrl: requests,
    MessageBody: JSON.stringify({ id, event, environment: process.env }) }))
  for (;;) {
    const found = await sqs.send(new ReceiveMessageCommand({ QueueUrl: replies, WaitTimeSeconds: 1 }))
    for (const message of found.Messages ?? []) {
      const at = { QueueUrl: replies, ReceiptHandle: message.ReceiptHandle }
      const reply = JSON.parse(message.Body)
      if (reply.id === id) {
        await sqs.send(new DeleteMessageCommand(at))
        return { failed: reply.failed, body: Buffer.from(reply.body, 'base64') }
      }
      // Another invocation's reply: leave it to its owner for a moment, or the two take it from each other.
      await sqs.send(new ChangeMessageVisibilityCommand({ ...at, VisibilityTimeout: 0 }))
      await new Promise((done) => setTimeout(done, 100 + Math.random() * 300))
    }
  }
}
${
  streaming
    ? `exports.handler = awslambda.streamifyResponse(async (event, stream) => {
  const { body } = await forward(event)
  stream.setContentType('application/vnd.awslambda.http-integration-response')
  stream.write(body)
  stream.end()
})`
    : `exports.handler = async (event) => {
  const { failed, body } = await forward(event)
  const answer = JSON.parse(body.toString() || 'null')
  if (!failed) return answer
  throw Object.assign(new Error(answer.errorMessage), { name: answer.errorType })
}`
}
`
}

/**
 * The code of a custom resource the test adds for what the emulator's CloudFormation does not do but the service's
 * own API does: `run`, with `properties` the resource's and `data` what it answers, runs for a create and an update.
 */
const customResource = (run) => `const https = require('node:https')
exports.handler = async (event) => {
  const data = {}
  const answer = { Status: 'SUCCESS', Data: data, PhysicalResourceId: event.PhysicalResourceId ?? event.LogicalResourceId,
    StackId: event.StackId, RequestId: event.RequestId, LogicalResourceId: event.LogicalResourceId }
  try {
    const properties = event.ResourceProperties
    if (event.RequestType !== 'Delete') {
${run}
    }
  } catch (error) {
    Object.assign(answer, { Status: 'FAILED', Reason: String(error) })
  }
  const body = JSON.stringify(answer)
  await new Promise((done, fail) => {
    const request = https.request(event.ResponseURL,
      { method: 'PUT', headers: { 'content-type': '', 'content-length': Buffer.byteLength(body) } },
      (response) => response.resume().on('end', done))
    request.on('error', fail)
    request.end(body)
  })
}
`

/**
 * Creates the Function URL the emulator's CloudFormation accepts without creating, or updates the one it created before.
 * It answers the URL in AWS's form, by which the emulator's CloudFront finds the function.
 */
export const FUNCTION_URL =
  customResource(`      const { LambdaClient, CreateFunctionUrlConfigCommand, UpdateFunctionUrlConfigCommand } = require('@aws-sdk/client-lambda')
      const { TargetFunctionArn: FunctionName, Qualifier, AuthType, InvokeMode } = properties
      const lambda = new LambdaClient()
      const url = { FunctionName, Qualifier, AuthType, InvokeMode }
      const { FunctionUrl } = await lambda.send(new CreateFunctionUrlConfigCommand(url))
        .catch((error) => {
          if (error.name !== 'ResourceConflictException') throw error
          return lambda.send(new UpdateFunctionUrlConfigCommand(url))
        })
      const id = new URL(FunctionUrl).pathname.split('/').filter(Boolean).at(-1)
      data.FunctionUrl = 'https://' + id + '.lambda-url.' + process.env.AWS_REGION + '.on.aws/'`)

/** Sets a user pool's MFA, which the emulator's CloudFormation refuses without SMS and its Cognito accepts. */
export const USER_POOL_MFA =
  customResource(`      const { CognitoIdentityProviderClient, SetUserPoolMfaConfigCommand } = require('@aws-sdk/client-cognito-identity-provider')
      await new CognitoIdentityProviderClient().send(new SetUserPoolMfaConfigCommand({ UserPoolId: properties.UserPoolId,
        MfaConfiguration: properties.MfaConfiguration, SoftwareTokenMfaConfiguration: { Enabled: true } }))`)
